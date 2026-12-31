#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every tag becomes an item (BG11 part 13): the move of `category_tag`, and
//! what a reader and a writer of a tag find after it.
//!
//! The move runs on databases of their own, brought to just before it, given
//! tags in the old tables, and then migrated and served. What the release
//! before the move answered (the tag API's JSON and the rows of stored
//! gathers) is in `tests/fixtures/tag_move/`, recorded by this file on the
//! commit before the move with `TROVATO_BLESS_TAG_MOVE=1`, where nothing moves
//! and the old tables answer. Everything else runs on the shared database.

mod common;

use std::collections::{BTreeMap, HashMap};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::gather::{QueryContext, QueryDefinition, QueryDisplay};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateCategory, CreateTag, UpdateTag};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// The first of the three files of the move.
const MOVE: &str = "incompatible_tags_into_items";

/// Set to record the fixtures, on the commit before the move.
const BLESS: &str = "TROVATO_BLESS_TAG_MOVE";

const TOPICS: &str = "bg11p13_topics";
const FLAT: &str = "bg11p13_flat";
const LOOP: &str = "bg11p13_loop";
const MANY: &str = "bg11p13_many";
const POST: &str = "bg11p13_post";

/// More tags than one batch of the move.
const MANY_TAGS: u32 = 10_500;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

// =============================================================================
// The old tables
// =============================================================================

/// Migrate `pool` to just before the tags move. On a release without it,
/// every migration: that release's tables are the old ones.
async fn migrate_to_before_the_move(pool: &PgPool) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == MOVE)
        .map_or(i64::MAX, |m| m.version);
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator
        .run(pool)
        .await
        .expect("migrate to before the move");
}

/// The id a test gives its `n`th row of a kind: they sort by kind, then `n`.
fn id(kind: u8, n: u32) -> Uuid {
    Uuid::from_u128((0x0b11_u128 << 112) | (u128::from(kind) << 96) | u128::from(n))
}

/// The tags and items a seeded database holds.
struct Old {
    site: Uuid,
    alpha: Uuid,
    beta: Uuid,
    gamma: Uuid,
    delta: Uuid,
    epsilon: Uuid,
    site_topic: Uuid,
    flat_linked: Uuid,
    loop_x: Uuid,
    loop_z: Uuid,
    stage: Uuid,
    staged_item: Uuid,
    /// The posts by name.
    posts: BTreeMap<&'static str, Uuid>,
}

async fn exec(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("{e}: {sql}"));
}

/// A category of several parents, before the move.
async fn old_category(pool: &PgPool, category: &str) {
    exec(
        pool,
        &format!(
            "INSERT INTO category (id, label, hierarchy, weight) \
             VALUES ('{category}', '{category}', 2, 0)"
        ),
    )
    .await;
}

/// Insert a tag of `category_tag` as the release before the move did, with its
/// hierarchy rows: one per parent, or one with no parent for a root.
#[allow(clippy::too_many_arguments)]
async fn old_tag(
    pool: &PgPool,
    tag: Uuid,
    category: &str,
    label: &str,
    slug: Option<&str>,
    description: Option<&str>,
    weight: i16,
    tenant: Uuid,
    parents: &[Uuid],
) {
    let n = i64::from(u32::try_from(tag.as_u128() & 0xffff_ffff).unwrap());
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, description, slug, weight, \
         created, changed, tenant_id) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(tag)
    .bind(category)
    .bind(label)
    .bind(description)
    .bind(slug)
    .bind(weight)
    .bind(1_700_000_000 + n)
    .bind(1_700_000_500 + n)
    .bind(tenant)
    .execute(pool)
    .await
    .expect("a tag");
    if parents.is_empty() {
        sqlx::query(
            "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
             VALUES ($1, NULL, $2)",
        )
        .bind(tag)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("a root");
    }
    for parent in parents {
        sqlx::query(
            "INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
             VALUES ($1, $2, $3)",
        )
        .bind(tag)
        .bind(parent)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("a parent");
    }
}

/// Give `site` its own copy of the main site's category `id`.
async fn give_category(pool: &PgPool, id: &str, site: Uuid) {
    sqlx::query(
        "INSERT INTO category (tenant_id, id, label, hierarchy, weight, tag_type) \
         SELECT $2, id, label, hierarchy, weight, tag_type FROM category \
         WHERE id = $1 AND tenant_id = $3",
    )
    .bind(id)
    .bind(site)
    .bind(DEFAULT_TENANT_ID)
    .execute(pool)
    .await
    .expect("the site's own category");
}

/// The tags of a release before the move: a graph in a category of several
/// parents (a tag of two parents among them), a site's own tag in that shared
/// category, a flat category's tag whose parent is in the graph's category, a
/// cycle, and a category of more tags than one batch. A stage, with an item on
/// it, and posts tagged across them all.
async fn seed_old(pool: &PgPool) -> Old {
    let site = id(9, 1);
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, 'BG11p13', 'bg11p13')")
        .bind(site)
        .execute(pool)
        .await
        .expect("a site");
    for (category, label, hierarchy) in [
        (TOPICS, "Topics", 2_i16),
        (FLAT, "Flat", 0),
        (LOOP, "Loop", 2),
        (MANY, "Many", 0),
    ] {
        sqlx::query(
            "INSERT INTO category (id, label, description, hierarchy, weight) \
             VALUES ($1, $2, $2, $3, 0)",
        )
        .bind(category)
        .bind(label)
        .bind(hierarchy)
        .execute(pool)
        .await
        .expect("a category");
    }
    let net = DEFAULT_TENANT_ID;
    let (alpha, beta, gamma, delta, epsilon) = (id(1, 1), id(1, 2), id(1, 3), id(1, 4), id(1, 5));
    let site_topic = id(1, 6);
    old_tag(
        pool,
        alpha,
        TOPICS,
        "Alpha",
        Some("alpha"),
        Some("The root"),
        0,
        net,
        &[],
    )
    .await;
    old_tag(
        pool,
        beta,
        TOPICS,
        "Beta",
        Some("beta"),
        None,
        1,
        net,
        &[alpha],
    )
    .await;
    old_tag(
        pool,
        gamma,
        TOPICS,
        "Gamma",
        Some("gamma"),
        Some("Second"),
        2,
        net,
        &[alpha],
    )
    .await;
    old_tag(
        pool,
        delta,
        TOPICS,
        "Delta",
        Some("delta"),
        None,
        3,
        net,
        &[beta, gamma],
    )
    .await;
    old_tag(
        pool,
        epsilon,
        TOPICS,
        "Epsilon",
        None,
        None,
        -1,
        net,
        &[delta],
    )
    .await;
    old_tag(
        pool,
        site_topic,
        TOPICS,
        "Site topic",
        Some("site-topic"),
        None,
        0,
        site,
        &[],
    )
    .await;
    let flat_linked = id(2, 1);
    old_tag(
        pool,
        flat_linked,
        FLAT,
        "Flat linked",
        Some("flat-linked"),
        None,
        0,
        net,
        &[alpha],
    )
    .await;
    // A cycle: X under Y, Y under Z, Z under X.
    let (loop_x, loop_y, loop_z) = (id(3, 1), id(3, 2), id(3, 3));
    old_tag(pool, loop_x, LOOP, "Loop X", Some("x"), None, 0, net, &[]).await;
    old_tag(pool, loop_y, LOOP, "Loop Y", Some("y"), None, 0, net, &[]).await;
    old_tag(pool, loop_z, LOOP, "Loop Z", Some("z"), None, 0, net, &[]).await;
    exec(
        pool,
        &format!(
            "DELETE FROM category_tag_hierarchy WHERE tag_id IN ('{loop_x}', '{loop_y}', '{loop_z}'); \
             INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) VALUES \
             ('{loop_x}', '{loop_y}', '{net}'), ('{loop_y}', '{loop_z}', '{net}'), \
             ('{loop_z}', '{loop_x}', '{net}');"
        ),
    )
    .await;
    let base = id(4, 0).as_u128();
    exec(
        pool,
        &format!(
            "INSERT INTO category_tag (id, category_id, label, slug, weight, created, changed, tenant_id) \
             SELECT ('0b110004-0000-0000-0000-' || lpad(to_hex(n), 12, '0'))::uuid, '{MANY}', \
                    'Many ' || lpad(n::text, 5, '0'), 'many-' || n, (n % 7)::smallint, \
                    1700000000 + n, 1700000500 + n, '{net}' \
             FROM generate_series(1, {MANY_TAGS}) n; \
             INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) \
             SELECT id, NULL, tenant_id FROM category_tag WHERE category_id = '{MANY}';"
        ),
    )
    .await;

    // A stage, and an item on it.
    let stage = id(5, 1);
    exec(
        pool,
        &format!(
            "INSERT INTO category_tag (id, category_id, label, description, weight, created, changed) \
             VALUES ('{stage}', 'stages', 'BG11p13 review', 'Seeded', 4, 1700000000, 1700000001); \
             INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
             VALUES ('{stage}', 'bg11p13_review', 'internal', false);"
        ),
    )
    .await;

    let author: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE service_kind = 'deleted' LIMIT 1")
            .fetch_one(pool)
            .await
            .expect("an account");
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings) VALUES ($1, 'BG11p13 post', 'core', $2)",
    )
    .bind(POST)
    .bind(json!({ "fields": [
        { "field_name": "field_topics", "field_type": { "CategoryReference": TOPICS },
          "label": "Topics", "required": false, "cardinality": -1, "settings": {} },
        { "field_name": "field_flat", "field_type": { "CategoryReference": FLAT },
          "label": "Flat", "required": false, "cardinality": -1, "settings": {} },
        { "field_name": "field_many", "field_type": { "CategoryReference": MANY },
          "label": "Many", "required": false, "cardinality": -1, "settings": {} }
    ]}))
    .execute(pool)
    .await
    .expect("a type");
    let many_7 = Uuid::from_u128(base | 7);
    let posts: Vec<(&'static str, Value, Uuid)> = vec![
        (
            "p1 epsilon",
            json!({ "field_topics": [epsilon.to_string()] }),
            net,
        ),
        (
            "p2 beta",
            json!({ "field_topics": [beta.to_string()] }),
            net,
        ),
        (
            "p3 delta and flat",
            json!({ "field_topics": [delta.to_string()], "field_flat": [flat_linked.to_string()] }),
            net,
        ),
        (
            "p4 site",
            json!({ "field_topics": [site_topic.to_string()] }),
            site,
        ),
        (
            "p5 many",
            json!({ "field_many": [many_7.to_string()] }),
            net,
        ),
        ("p6 none", json!({}), net),
        (
            "p7 flat",
            json!({ "field_flat": [flat_linked.to_string()] }),
            net,
        ),
    ];
    let mut by_name = BTreeMap::new();
    for (n, (name, fields, tenant)) in posts.into_iter().enumerate() {
        let item = id(6, u32::try_from(n + 1).unwrap());
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
             item_group_id, tenant_id) VALUES ($1, $2, $3, $4, 1, $5, $6, $6, $1, $7)",
        )
        .bind(item)
        .bind(POST)
        .bind(name)
        // A site's post is by the anonymous account, which every site has.
        .bind(if tenant == net { author } else { Uuid::nil() })
        .bind(&fields)
        .bind(1_700_001_000 + i64::try_from(n).unwrap())
        .bind(tenant)
        .execute(pool)
        .await
        .expect("a post");
        by_name.insert(name, item);
    }
    // What the release before kept of them: each published post under each
    // tag of its site it holds, and the count of them.
    exec(
        pool,
        &format!(
            "INSERT INTO item_tag_index (tag_id, item_id, created, tenant_id) \
             SELECT DISTINCT t.id, i.id, i.created, i.tenant_id \
             FROM item i, LATERAL (SELECT jsonb_array_elements_text(v) AS tag \
                                   FROM jsonb_each(i.fields) f(k, v) \
                                   WHERE jsonb_typeof(v) = 'array') held \
             JOIN category_tag t ON t.id::text = held.tag \
             WHERE i.type = '{POST}' AND i.status = 1 AND t.tenant_id = i.tenant_id; \
             INSERT INTO item_aggregate (name, key, scope, value) \
             SELECT 'tagged', tag_id::text, 'published', count(*) FROM item_tag_index \
             WHERE item_id IN (SELECT id FROM item WHERE type = '{POST}') GROUP BY tag_id;"
        ),
    )
    .await;
    let staged_item = id(6, 100);
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
         item_group_id, stage_id) VALUES ($1, $2, 'staged', $3, 1, '{}', 1700002000, 1700002000, $1, $4)",
    )
    .bind(staged_item)
    .bind(POST)
    .bind(author)
    .bind(stage)
    .execute(pool)
    .await
    .expect("an item on the stage");
    Old {
        site,
        alpha,
        beta,
        gamma,
        delta,
        epsilon,
        site_topic,
        flat_linked,
        loop_x,
        loop_z,
        stage,
        staged_item,
        posts: by_name,
    }
}

/// Every tag the old tables hold, but the stages, as text: the columns of
/// `category_tag` and the sorted parents, by id.
async fn old_rows(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat_ws('|', t.id, t.category_id, t.label, COALESCE(t.description, '-'), \
                COALESCE(t.slug, '-'), t.weight, t.created, t.changed, t.tenant_id, \
                COALESCE((SELECT string_agg(h.parent_id::text, ',' ORDER BY h.parent_id) \
                          FROM category_tag_hierarchy h \
                          WHERE h.tag_id = t.id AND h.parent_id IS NOT NULL), '-')) \
         FROM category_tag t WHERE t.category_id <> 'stages' ORDER BY t.id",
    )
    .fetch_all(pool)
    .await
    .expect("read the old tags")
}

/// Every tag item in the same shape as [`old_rows`].
async fn item_rows(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat_ws('|', i.id, i.category_id, i.title, \
                COALESCE(i.fields->>'description', '-'), COALESCE(i.fields->>'slug', '-'), \
                i.fields->>'weight', i.created, i.changed, i.tenant_id, \
                COALESCE((SELECT string_agg(e.parent_id::text, ',' ORDER BY e.parent_id) \
                          FROM item_tag_parent e WHERE e.tag_id = i.id), '-')) \
         FROM item i WHERE i.kind = 2 ORDER BY i.id",
    )
    .fetch_all(pool)
    .await
    .expect("read the tag items")
}

/// The stages as stored, with their configuration, and the stage of every
/// item: what the move must not touch.
async fn stage_rows(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat_ws('|', t.id, t.label, COALESCE(t.description, '-'), t.weight, t.created, \
                t.changed, t.tenant_id, c.machine_name, c.visibility, c.is_default) \
         FROM category_tag t LEFT JOIN stage_config c ON c.tag_id = t.id \
         WHERE t.category_id = 'stages' \
         UNION ALL SELECT concat_ws('|', id, stage_id) FROM item WHERE type = 'bg11p13_post' \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("read the stages")
}

/// The `tagged` counts, by tag: those of a tag something holds. (A rebuild
/// writes a 0 for every other tag, which says the same as no row.)
async fn counts(pool: &PgPool) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT key, scope, value FROM item_aggregate WHERE name = 'tagged' AND value <> 0 \
         ORDER BY key, scope",
    )
    .fetch_all(pool)
    .await
    .expect("read the counts")
}

/// The tag pages' entries: each post under each tag, with its date and site.
async fn indexed(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat_ws('|', tag_id, item_id, created, tenant_id) FROM item_tag_index \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .expect("read the tag index")
}

// =============================================================================
// The app and what it answers
// =============================================================================

/// The app on a scratch database, which goes when the test ends.
async fn app_on(db: ScratchDb) -> TestApp {
    let url = db.url();
    defer_cleanup(move || async move { drop(db) });
    let app = Box::pin(TestApp::with_config(move |config| {
        config.database_url = url;
    }))
    .await;
    app.ensure_plugin_enabled("trovato_categories").await;
    app
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn context() -> QueryContext {
    QueryContext {
        viewer: Some(admin()),
        ..Default::default()
    }
}

/// The ids of the posts a gather on the posts finds with `filter`, by title.
async fn posts_with(app: &TestApp, filter: Value) -> Vec<String> {
    let definition: QueryDefinition = serde_json::from_value(json!({
        "base_table": "item",
        "item_type": POST,
        "filters": [filter],
        "sorts": [{ "field": "title", "direction": "asc" }],
        "stage_aware": true
    }))
    .expect("a definition");
    let result = app
        .state
        .gather()
        .execute_definition(
            &definition,
            &QueryDisplay::default(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &context(),
        )
        .await
        .expect("the gather runs");
    result
        .items
        .iter()
        .filter_map(|v| v.get("title").and_then(Value::as_str).map(String::from))
        .collect()
}

/// The rows a stored gather returns, as JSON.
async fn gather_rows(app: &TestApp, definition: Value) -> Value {
    let definition: QueryDefinition = serde_json::from_value(definition).expect("a definition");
    let display = QueryDisplay {
        items_per_page: Some(50),
        ..Default::default()
    };
    let result = app
        .state
        .gather()
        .execute_definition(
            &definition,
            &display,
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &context(),
        )
        .await
        .expect("the gather runs");
    json!({ "total": result.total, "items": result.items })
}

/// The stored gathers a site may have written over the old tables: the tags of
/// a category with each one's parents' labels, through both tables, and the
/// `category_term` record type, alone and joined to the hierarchy.
/// A recorded answer without the tag of the other site. The release that was
/// recorded listed every site's tags of a category to a reader with no site;
/// since every site has its own categories (S8) that reader gets the main
/// site's. Nothing else of the recording may differ.
fn main_sites(recorded: &str, site_tag: Uuid) -> String {
    let Some(at) = recorded.find(&format!("{{\"id\":\"{site_tag}\"")) else {
        return recorded.to_string();
    };
    let end = at + recorded[at..].find('}').expect("the row ends") + 1;
    let (before, after) = (&recorded[..at], &recorded[end..]);
    let rows = match before.strip_suffix(',') {
        Some(before) => format!("{before}{after}"),
        None => format!("{before}{}", after.strip_prefix(',').unwrap_or(after)),
    };
    let (head, tail) = rows.split_once("\"total\":").expect("a total");
    let digits = tail
        .find(|c: char| !c.is_ascii_digit())
        .expect("more follows");
    let total: i64 = tail[..digits].parse().expect("a number");
    format!("{head}\"total\":{}{}", total - 1, &tail[digits..])
}

/// [`main_sites`] of the rows of a recorded gather.
fn main_sites_rows(mut recorded: Value, site_tag: Uuid) -> Value {
    let site_tag = json!(site_tag);
    let items = recorded["items"].as_array_mut().expect("rows");
    let all = items.len();
    items.retain(|row| row["id"] != site_tag);
    let gone = all - items.len();
    let total = recorded["total"].as_u64().expect("a total") - gone as u64;
    recorded["total"] = json!(total);
    recorded
}

fn stored_gathers() -> Vec<(&'static str, Value)> {
    vec![
        (
            "term_list",
            json!({
                "record_type": "category_term",
                "filters": [{ "field": "category", "operator": "equals", "value": TOPICS }],
                "fields": [
                    { "field_name": "id" }, { "field_name": "title" },
                    { "field_name": "weight" }, { "field_name": "slug" },
                    { "field_name": "description" }
                ],
                "sorts": [{ "field": "weight", "direction": "asc" },
                          { "field": "title", "direction": "asc" }]
            }),
        ),
        (
            "term_parents",
            json!({
                "record_type": "category_term",
                "relationships": [
                    { "name": "h", "target_table": "category_tag_hierarchy", "join_type": "left",
                      "local_field": "id", "foreign_field": "tag_id" },
                    { "name": "p", "target_table": "category_tag", "join_type": "left",
                      "local_table": "h", "local_field": "parent_id", "foreign_field": "id" }
                ],
                "filters": [{ "field": "category", "operator": "equals", "value": TOPICS }],
                "fields": [
                    { "field_name": "id" }, { "field_name": "title" },
                    { "field_name": "parent_id", "table_alias": "h" },
                    { "field_name": "label", "table_alias": "p" },
                    { "field_name": "slug", "table_alias": "p" },
                    { "field_name": "weight", "table_alias": "p" }
                ],
                "sorts": [{ "field": "title", "direction": "asc" },
                          { "field": "label", "table_alias": "p", "direction": "asc" }]
            }),
        ),
        (
            "flat_parents",
            json!({
                "record_type": "category_term",
                "relationships": [
                    { "name": "h", "target_table": "category_tag_hierarchy", "join_type": "inner",
                      "local_field": "id", "foreign_field": "tag_id" },
                    { "name": "p", "target_table": "category_tag", "join_type": "inner",
                      "local_table": "h", "local_field": "parent_id", "foreign_field": "id" }
                ],
                "filters": [{ "field": "category", "operator": "equals", "value": FLAT }],
                "fields": [
                    { "field_name": "id" }, { "field_name": "title" },
                    { "field_name": "label", "table_alias": "p" },
                    { "field_name": "category_id", "table_alias": "p" },
                    { "field_name": "description", "table_alias": "p" }
                ],
                "sorts": [{ "field": "title", "direction": "asc" }]
            }),
        ),
    ]
}

/// The tag API's answers, as served.
async fn api_answers(app: &TestApp, cookies: &str, old: &Old) -> BTreeMap<String, String> {
    let mut paths = vec![
        format!("/api/v1/category/{TOPICS}/tags"),
        format!("/api/v1/category/{TOPICS}/roots"),
        format!("/api/v1/category/{FLAT}/tags"),
        format!("/api/v1/category/{LOOP}/tags"),
        format!("/api/v1/category/{MANY}/tags?per_page=500"),
        format!("/api/v1/category/{MANY}/tags?per_page=500&page=21"),
    ];
    for tag in [
        old.alpha,
        old.beta,
        old.gamma,
        old.delta,
        old.epsilon,
        old.flat_linked,
    ] {
        for what in [
            "",
            "/parents",
            "/children",
            "/ancestors",
            "/descendants",
            "/breadcrumb",
        ] {
            paths.push(format!("/api/v1/tag/{tag}{what}"));
        }
    }
    let mut answers = BTreeMap::new();
    for path in paths {
        let (status, body) = get(app, cookies, &path).await;
        answers.insert(path, format!("{status} {body}"));
    }
    answers
}

/// What the release before the move answered for `name`, or, recording, what
/// this one answers.
fn fixture(name: &str, answer: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tag_move")
        .join(name);
    if std::env::var_os(BLESS).is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, answer).unwrap();
    }
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

// =============================================================================
// The move
// =============================================================================

/// Ids, labels, slugs, parents, weights, dates, sites, categories and counts
/// are the same after the move; the filters, the API and stored gathers answer
/// as they did; the stages are untouched.
#[test]
fn the_move_keeps_every_tag_as_it_was() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_move").await;
        migrate_to_before_the_move(db.pool()).await;
        let old = seed_old(db.pool()).await;
        let mut before = old_rows(db.pool()).await;
        assert_eq!(before.len(), 10 + MANY_TAGS as usize);
        let stages = stage_rows(db.pool()).await;
        let tagged = counts(db.pool()).await;
        let entries = indexed(db.pool()).await;
        assert!(!tagged.is_empty(), "posts are counted under their tags");

        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("the move");

        let app = app_on(db).await;
        let cookies = app
            .create_and_login_admin(
                &common::username("bg11p13admin"),
                "Bg11p13Pass!",
                "bg11p13@example.com",
            )
            .await;

        // The filters find what they found.
        let found = |names: &[&str]| -> Vec<String> {
            let mut names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
            names.sort();
            names
        };
        let filter = |op: &str, value: Value| json!({ "field": "fields.field_topics", "operator": op, "value": value });
        assert_eq!(
            posts_with(&app, filter("has_tag", json!(old.delta))).await,
            found(&["p3 delta and flat"])
        );
        assert_eq!(
            posts_with(&app, filter("has_any_tag", json!([old.beta, old.epsilon]))).await,
            found(&["p1 epsilon", "p2 beta"])
        );
        assert_eq!(
            posts_with(
                &app,
                json!({ "field": "fields.field_flat", "operator": "has_all_tags",
                        "value": [old.flat_linked] })
            )
            .await,
            found(&["p3 delta and flat", "p7 flat"])
        );
        assert_eq!(
            posts_with(&app, filter("has_tag_or_descendants", json!(old.gamma))).await,
            found(&["p1 epsilon", "p3 delta and flat"])
        );
        assert_eq!(
            posts_with(&app, filter("has_tag_or_descendants", json!(old.alpha))).await,
            found(&["p1 epsilon", "p2 beta", "p3 delta and flat"])
        );
        // The flat category's tag is under Alpha through a link to another
        // category, kept as it was.
        assert_eq!(
            posts_with(
                &app,
                json!({ "field": "fields.field_flat", "operator": "has_tag_or_descendants",
                        "value": old.alpha })
            )
            .await,
            found(&["p3 delta and flat", "p7 flat"])
        );
        assert_eq!(
            posts_with(&app, filter("has_tag", json!(old.site_topic))).await,
            found(&["p4 site"])
        );

        // The API answers byte for byte as it did.
        let answers = api_answers(&app, &cookies, &old).await;
        let recorded = fixture("api.json", &serde_json::to_string_pretty(&answers).unwrap());
        let recorded: BTreeMap<String, String> = serde_json::from_str(&recorded).unwrap();
        for (path, answer) in &answers {
            assert!(answer.starts_with("200 "), "{path}: {answer}");
            let recorded = recorded
                .get(path)
                .map(|recorded| main_sites(recorded, old.site_topic));
            assert_eq!(Some(answer), recorded.as_ref(), "{path}");
        }

        // Stored gathers over the old names return the rows they returned.
        for (name, definition) in stored_gathers() {
            let rows = gather_rows(&app, definition).await;
            let recorded = fixture(
                &format!("{name}.json"),
                &serde_json::to_string_pretty(&rows).unwrap(),
            );
            assert_eq!(
                rows,
                main_sites_rows(serde_json::from_str(&recorded).unwrap(), old.site_topic),
                "{name}"
            );
        }
        // The other site has its tag, in its own category of the name.
        let on_site = Scope {
            tenant: id(9, 1),
            network_host: false,
        };
        let own: Vec<Uuid> = tenant_scope::scope(on_site, app.state.categories().list_tags(TOPICS))
            .await
            .expect("the site's tags")
            .iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(own, [old.site_topic]);

        // What the move made: the same tags, as items.
        // The cycle lost the link that closed it, Z under X; nothing else.
        let cut = format!("{}", old.loop_x);
        for row in &mut before {
            if row.starts_with(&old.loop_z.to_string()) {
                *row = row.replace(&cut, "-");
            }
        }
        assert_eq!(item_rows(&app.db).await, before, "every tag is as it was");
        let odd: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item i WHERE i.kind = 2 AND (i.type <> 'tag' OR i.status <> 1 \
             OR i.stage_id <> $1 OR (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) <> 1 \
             OR NOT EXISTS (SELECT 1 FROM item_revision r WHERE r.id = i.current_revision_id \
                            AND r.created = i.changed AND r.tenant_id = i.tenant_id \
                            AND r.fields = i.fields AND r.title = i.title))",
        )
        .bind(LIVE_STAGE_ID)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(odd, 0, "each is a Live tag with one revision of its own");
        let cut_logged: String =
            sqlx::query_scalar("SELECT r.log FROM item_revision r WHERE r.item_id = $1")
                .bind(old.loop_z)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(cut_logged.contains(&cut), "the cut is listed: {cut_logged}");
        let moved: i64 =
            sqlx::query_scalar("SELECT count(*) FROM category_tag WHERE category_id <> 'stages'")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(moved, 0, "what moved is gone from the old table");
        assert_eq!(
            stage_rows(&app.db).await,
            stages,
            "the stages are untouched"
        );
        assert_eq!(counts(&app.db).await, tagged, "the counts are the same");
        assert_eq!(
            indexed(&app.db).await,
            entries,
            "so are the tag pages' entries"
        );
        // And they are what the counts of the tag items are.
        trovato_kernel::aggregate::rebuild(&app.db, Some("tagged"), None)
            .await
            .expect("the counts rebuilt");
        assert_eq!(counts(&app.db).await, tagged, "no count needed a change");
        assert_eq!(indexed(&app.db).await, entries);
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM search_index_queue q JOIN item i ON i.id = q.item_id \
             WHERE i.kind = 2",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(queued, 0, "the move queues no search work");

        // The stage still publishes the item on it.
        let published = app.stage().publish(old.stage).await.expect("publish");
        assert!(published.items_published >= 1, "{published:?}");
        let stage: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(old.staged_item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stage, LIVE_STAGE_ID);

        // The site's tag stays its own, in the shared category.
        let site: Uuid = sqlx::query_scalar("SELECT tenant_id FROM item WHERE id = $1")
            .bind(old.site_topic)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(site, old.site);
        assert!(old.posts.contains_key("p4 site"));
    });
}

/// A tag with the id of an item stops the upgrade before anything changed,
/// and the message names it.
#[test]
fn a_tag_with_the_id_of_an_item_stops_the_move() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_clash").await;
        migrate_to_before_the_move(db.pool()).await;
        let old = seed_old(db.pool()).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
             item_group_id) SELECT $1, type, 'The same id', author_id, 1, '{}', 9, 9, $1 \
             FROM item WHERE id = $2",
        )
        .bind(old.gamma)
        .bind(old.posts["p6 none"])
        .execute(db.pool())
        .await
        .expect("an item with a tag's id");
        let before = old_rows(db.pool()).await;
        let error = trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect_err("the upgrade stops");
        assert!(
            format!("{error:#}").contains(&old.gamma.to_string()),
            "{error:#}"
        );
        assert_eq!(old_rows(db.pool()).await, before, "nothing changed");
        let tags: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 2")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(tags, 0, "nothing moved");
    });
}

/// A tag item written before the move (a plugin's save-item) that holds the
/// slug of a tag of the old table in its category on its site stops the
/// upgrade before anything changed, and the message names the tag.
#[test]
fn a_tag_with_the_slug_of_a_tag_item_stops_the_move() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_slug").await;
        migrate_to_before_the_move(db.pool()).await;
        let old = seed_old(db.pool()).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
             item_group_id, category_id, tenant_id) \
             VALUES ($1, 'tag', 'Alpha again', $2, 1, '{\"slug\": \"alpha\"}', 9, 9, $1, $3, $4)",
        )
        .bind(id(7, 1))
        .bind(Uuid::nil())
        .bind(TOPICS)
        .bind(DEFAULT_TENANT_ID)
        .execute(db.pool())
        .await
        .expect("a tag item with a tag's slug");
        let before = old_rows(db.pool()).await;
        let error = trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect_err("the upgrade stops");
        assert!(
            format!("{error:#}").contains(&old.alpha.to_string()),
            "{error:#}"
        );
        assert_eq!(old_rows(db.pool()).await, before, "nothing changed");
    });
}

/// A move that stopped in its second batch keeps the first, and goes on from
/// there when the upgrade is started again: no tag lost or doubled.
#[test]
fn a_stopped_move_goes_on_where_it_stopped() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_resume").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        let old = seed_old(pool).await;
        let mut before = old_rows(pool).await;
        // Something refuses a tag far into the second batch.
        let late = Uuid::from_u128(id(4, 0).as_u128() | 10_300);
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE FUNCTION bg11p13_stop() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'stopped by the test'; END $$; \
             CREATE TRIGGER bg11p13_stop BEFORE INSERT ON item FOR EACH ROW \
             WHEN (NEW.id = '{late}') EXECUTE FUNCTION bg11p13_stop();"
        )))
        .execute(pool)
        .await
        .unwrap();
        let error = trovato_kernel::db::run_migrations(pool)
            .await
            .expect_err("stopped");
        assert!(
            format!("{error:#}").contains("stopped by the test"),
            "{error:#}"
        );
        let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 2")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(moved, 10_000, "the first batch stays");

        sqlx::raw_sql("DROP TRIGGER bg11p13_stop ON item; DROP FUNCTION bg11p13_stop();")
            .execute(pool)
            .await
            .unwrap();
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("started again");
        let cut = old.loop_x.to_string();
        for row in &mut before {
            if row.starts_with(&old.loop_z.to_string()) {
                *row = row.replace(&cut, "-");
            }
        }
        assert_eq!(item_rows(pool).await, before, "no tag lost or doubled");
        let revisions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.kind = 2",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(revisions, i64::try_from(before.len()).unwrap(), "one each");
    });
}

/// Cycles that share a tag are all cut, each by the link that closes it, and
/// a tag stored as its own parent loses that link: the cut of one link does
/// not let the walk pass over the parent after it. What stays is the same
/// every run.
#[test]
fn every_cycle_is_cut_beside_another() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_cycles").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        exec(
            pool,
            &format!(
                "INSERT INTO category (id, label, description, hierarchy, weight) \
                 VALUES ('{LOOP}', 'Loop', 'Loop', 2, 0)"
            ),
        )
        .await;
        let net = DEFAULT_TENANT_ID;
        // x < t: x under t, t under x and under itself.
        let (x, t) = (id(5, 1), id(5, 2));
        // p < m < q: p under m, m under p and q, q under m.
        let (p, m, q) = (id(5, 3), id(5, 4), id(5, 5));
        for (tag, label) in [(x, "x"), (t, "t"), (p, "p"), (m, "m"), (q, "q")] {
            old_tag(pool, tag, LOOP, label, Some(label), None, 0, net, &[]).await;
        }
        let links = [(x, t), (t, x), (t, t), (p, m), (m, p), (m, q), (q, m)];
        let mut values = Vec::new();
        for (tag, parent) in links {
            values.push(format!("('{tag}', '{parent}', '{net}')"));
        }
        exec(
            pool,
            &format!(
                "DELETE FROM category_tag_hierarchy WHERE tag_id IN ('{x}', '{t}', '{p}', '{m}', '{q}'); \
                 INSERT INTO category_tag_hierarchy (tag_id, parent_id, tenant_id) VALUES {};",
                values.join(", ")
            ),
        )
        .await;
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("the move cuts every cycle");
        let kept: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT tag_id, parent_id FROM item_tag_parent WHERE tag_id = ANY($1) \
             ORDER BY tag_id, parent_id",
        )
        .bind(vec![x, t, p, m, q])
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            kept,
            vec![(x, t), (p, m), (m, q)],
            "the links that close no cycle"
        );
        let logs: Vec<String> =
            sqlx::query_scalar("SELECT r.log FROM item_revision r WHERE r.item_id = $1")
                .bind(t)
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(logs.len(), 1);
        assert!(
            logs[0].contains(&x.to_string()) && logs[0].contains(&format!("parent {t} was")),
            "both of t's cuts are in its log: {}",
            logs[0]
        );
    });
}

/// The lowest id there is, all zeros, is a tag's id like any other: the tag
/// moves, with its revision and its place under another.
#[test]
fn a_tag_with_the_lowest_id_moves() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_nil").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        old_category(pool, TOPICS).await;
        let (nil, root) = (Uuid::nil(), id(1, 1));
        let net = DEFAULT_TENANT_ID;
        old_tag(pool, root, TOPICS, "Root", Some("root"), None, 0, net, &[]).await;
        old_tag(pool, nil, TOPICS, "Nil", Some("nil"), None, 0, net, &[root]).await;
        let before = old_rows(pool).await;
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("the move");
        assert_eq!(item_rows(pool).await, before);
        let revisions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item_revision WHERE item_id = $1")
                .bind(nil)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(revisions, 1);
    });
}

/// A category's tag type is read as each tag's own site reads it. A type of the
/// main site alone stops the upgrade, with nothing changed, while another
/// site has a tag in the category; once that site has a copy, both sites' tags
/// move, each once and on its own site.
#[test]
fn the_tag_type_is_read_on_each_tags_site() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_type").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        old_category(pool, TOPICS).await;
        let (site, main_tag, site_tag) = (id(9, 1), id(1, 1), id(1, 2));
        exec(
            pool,
            &format!(
                "INSERT INTO tenant (id, name, machine_name) \
                 VALUES ('{site}', 'BG11p13', 'bg11p13'); \
                 INSERT INTO item_type (type, label, plugin, settings, kind, template) \
                 VALUES ('bg11p13_own', 'Own', 'core', '{{}}', 'tag', TRUE); \
                 UPDATE category SET tag_type = 'bg11p13_own' WHERE id = '{TOPICS}';"
            ),
        )
        .await;
        for (tag, label, tenant) in [
            (main_tag, "Main", DEFAULT_TENANT_ID),
            (site_tag, "Site", site),
        ] {
            old_tag(pool, tag, TOPICS, label, None, None, 0, tenant, &[]).await;
        }
        let before = old_rows(pool).await;
        let error = trovato_kernel::db::run_migrations(pool)
            .await
            .expect_err("the site has no such type");
        assert!(format!("{error:#}").contains("bg11p13_own"), "{error:#}");
        assert_eq!(old_rows(pool).await, before, "nothing changed");
        let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 2")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(moved, 0, "nothing moved");

        exec(
            pool,
            &format!(
                "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
                 VALUES ('{site}', 'bg11p13_own', 'Own', 'core', '{{}}', 'tag');"
            ),
        )
        .await;
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("both sites have the type");
        let moved: Vec<(Uuid, String, Uuid, i64)> = sqlx::query_as(
            "SELECT i.id, i.type::text, i.tenant_id, \
                    (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) \
             FROM item i WHERE i.kind = 2 ORDER BY i.id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let own = "bg11p13_own".to_string();
        assert_eq!(
            moved,
            vec![
                (main_tag, own.clone(), DEFAULT_TENANT_ID, 1),
                (site_tag, own, site, 1)
            ]
        );
    });
}

/// After the move: the tag whose parent is in another category, and the tag
/// whose link closed a cycle, still save through the category service, and
/// keep the parents they have.
#[test]
fn kept_links_survive_a_save() {
    run_test(async {
        let db = ScratchDb::create("bg11p13_links").await;
        migrate_to_before_the_move(db.pool()).await;
        let old = seed_old(db.pool()).await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("the move");
        let app = app_on(db).await;
        let categories = app.state.categories();
        let saved = categories
            .update_tag(
                old.flat_linked,
                UpdateTag {
                    label: Some("Flat linked, saved".to_string()),
                    description: Some("Saved after the move".to_string()),
                    slug: None,
                    weight: None,
                },
            )
            .await
            .expect("the tag saves")
            .expect("the tag is there");
        assert_eq!(saved.label, "Flat linked, saved");
        let parents: Vec<Uuid> = categories
            .get_parents(old.flat_linked)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(
            parents,
            vec![old.alpha],
            "the link to another category stays"
        );
        let revisions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item_revision WHERE item_id = $1")
                .bind(old.flat_linked)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(revisions, 2, "the save is a revision of the tag");

        // The cut link stays cut; the cycle is not stored again.
        let loop_parents: Vec<Uuid> = categories
            .get_parents(old.loop_z)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert!(loop_parents.is_empty(), "{loop_parents:?}");
        let refused = categories.set_parents(old.loop_z, &[old.loop_x]).await;
        assert!(refused.is_err(), "the cycle cannot be stored again");
    });
}

// =============================================================================
// After the move, on the shared database
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A tag made through the category service is a tag item, and deleting its
/// category removes every tag, their links and their counts, and
/// leaves no entry of a post under them. (Its taps: `plugin_lifecycle_taps_test`.)
#[test]
fn deleting_a_category_deletes_its_tag_items() {
    run_test(async {
        let app = shared_app().await;
        let category = format!("bg11p13_del_{}", suffix());
        let categories = app.state.categories();
        categories
            .create_category(CreateCategory {
                id: category.clone(),
                label: "BG11p13 delete".to_string(),
                description: None,
                hierarchy: Some(2),
                weight: None,
            })
            .await
            .expect("a category");
        {
            let db = app.db.clone();
            let category = category.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                    .bind(&category)
                    .execute(&db)
                    .await;
            });
        }
        let make = |label: &str, parents: Vec<Uuid>| CreateTag {
            category_id: category.clone(),
            label: label.to_string(),
            description: None,
            slug: None,
            weight: None,
            parent_ids: Some(parents),
        };
        let root = categories.create_tag(make("Root", vec![])).await.unwrap();
        let child = categories
            .create_tag(make("Child", vec![root.id]))
            .await
            .unwrap();
        let ids = vec![root.id, child.id];
        let kinds: Vec<i16> = sqlx::query_scalar("SELECT kind FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&app.db)
            .await
            .unwrap();
        assert_eq!(kinds, vec![2, 2], "each tag is a tag item");
        let links: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item_tag_parent WHERE tag_id = ANY($1)")
                .bind(&ids)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(links, 1);

        // A post holding the child is counted under it.
        let post_type = format!("bg11p13_t_{}", suffix());
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) VALUES ($1, $1, 'core', $2)",
        )
        .bind(&post_type)
        .bind(json!({ "fields": [
            { "field_name": "field_t", "field_type": { "CategoryReference": category },
              "label": "T", "required": false, "cardinality": -1, "settings": {} }
        ]}))
        .execute(&app.db)
        .await
        .unwrap();
        app.cleanup_content_type_on_exit(&post_type);
        let post = app
            .state
            .items()
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: post_type.clone(),
                    title: "BG11p13 tagged".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(json!({ "field_t": [child.id.to_string()] })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("a post");
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(post.id)
                    .execute(&db)
                    .await;
            });
        }
        let counted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_aggregate WHERE name = 'tagged' AND key = $1",
        )
        .bind(child.id.to_string())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(counted > 0, "the child is counted");

        assert!(categories.delete_category(&category).await.unwrap());
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "the tags went with their category");
        let links: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_tag_parent WHERE tag_id = ANY($1) OR parent_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(links, 0, "and their links");
        let counted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_aggregate WHERE name = 'tagged' AND key = ANY($1)",
        )
        .bind(ids.iter().map(Uuid::to_string).collect::<Vec<_>>())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(counted, 0, "and their counts");
        let indexed: i64 =
            sqlx::query_scalar("SELECT count(*) FROM item_tag_index WHERE tag_id = ANY($1)")
                .bind(&ids)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(indexed, 0, "and the posts' entries under them");
    });
}

/// A tag delete takes a tag item and nothing else: an item of another kind
/// sent as a tag stays. A category's delete takes the category of one site with
/// that site's tags of it, leaving none behind without a category, and touches
/// no other site's of the name.
#[test]
fn a_delete_takes_only_what_it_may() {
    run_test(async {
        let app = shared_app().await;
        let categories = app.state.categories();
        let category = format!("bg11p13_net_{}", suffix());
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("bg11p13-{}", suffix()))
            .execute(&app.db)
            .await
            .expect("a site");
        {
            let db = app.db.clone();
            let category = category.clone();
            defer_cleanup(move || async move {
                for sql in [
                    "DELETE FROM item WHERE category_id = $1",
                    "DELETE FROM category WHERE id = $1",
                ] {
                    let _ = sqlx::query(sql).bind(&category).execute(&db).await;
                }
                for sql in [
                    "DELETE FROM item WHERE tenant_id = $1",
                    "DELETE FROM tenant WHERE id = $1",
                ] {
                    let _ = sqlx::query(sql).bind(site).execute(&db).await;
                }
            });
        }
        categories
            .create_category(CreateCategory {
                id: category.clone(),
                label: "BG11p13 network".to_string(),
                description: None,
                hierarchy: Some(2),
                weight: None,
            })
            .await
            .expect("a category of the main site");
        // The site has its own of the name.
        give_category(&app.db, &category, site).await;
        let make = |label: &str| CreateTag {
            category_id: category.clone(),
            label: label.to_string(),
            description: None,
            slug: None,
            weight: None,
            parent_ids: Some(vec![]),
        };
        let network_tag = categories.create_tag(make("Network")).await.unwrap();
        let on_site = Scope {
            tenant: site,
            network_host: false,
        };
        let site_tag = tenant_scope::scope(on_site, categories.create_tag(make("Site's own")))
            .await
            .expect("a site's tag in its own category");

        // An item that is not a tag, sent as one, stays.
        let post_type = format!("bg11p13_p_{}", suffix());
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) VALUES ($1, $1, 'core', '{}')",
        )
        .bind(&post_type)
        .execute(&app.db)
        .await
        .unwrap();
        app.cleanup_content_type_on_exit(&post_type);
        let post = app
            .state
            .items()
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: post_type.clone(),
                    title: "BG11p13 not a tag".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: None,
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("an item")
            .id;
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(post)
                    .execute(&db)
                    .await;
            });
        }
        assert!(
            !categories.delete_tag(post).await.unwrap(),
            "no tag of that id"
        );
        let kept: Option<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = $1")
            .bind(post)
            .fetch_optional(&app.db)
            .await
            .unwrap();
        assert_eq!(kept, Some(post), "the item is not a tag, and stays");

        // A delete takes the category of one site and that site's tags of it,
        // whichever site it is.
        let left = async || -> Vec<Uuid> {
            sqlx::query_scalar("SELECT id FROM item WHERE category_id = $1 ORDER BY id")
                .bind(&category)
                .fetch_all(&app.db)
                .await
                .unwrap()
        };
        assert!(categories.delete_category(&category).await.unwrap());
        assert_eq!(left().await, [site_tag.id], "the site's tag stays");
        assert!(!categories.category_exists(&category).await.unwrap());
        assert!(
            tenant_scope::scope(on_site, categories.category_exists(&category))
                .await
                .unwrap(),
            "and its category"
        );
        // The main site has none of the name now: nothing is found to delete.
        assert!(!categories.delete_category(&category).await.unwrap());
        assert_eq!(left().await, [site_tag.id]);
        assert!(
            tenant_scope::scope(on_site, categories.delete_category(&category))
                .await
                .unwrap()
        );
        assert!(
            left().await.is_empty(),
            "no tag is left without its category"
        );
        assert!(
            !categories.delete_tag(network_tag.id).await.unwrap(),
            "the main site's tag went with its category"
        );
    });
}

/// The category service's tag list, which reads the tag items, shows a tag a
/// plugin made through the item service (save-item), and loses it when the
/// plugin deletes it: the write clears every server's list, as a write
/// through the category service does. Waits for the clear, which a server's
/// watcher lands on its next poll, at most ten seconds; the list is kept far
/// longer than that otherwise.
#[test]
fn a_tag_written_as_an_item_shows_in_the_cached_list() {
    run_test(async {
        let app = shared_app().await;
        let categories = app.state.categories();
        let category = format!("bg11p13_list_{}", suffix());
        categories
            .create_category(CreateCategory {
                id: category.clone(),
                label: "BG11p13 list".to_string(),
                description: None,
                hierarchy: Some(0),
                weight: None,
            })
            .await
            .expect("a category");
        {
            let db = app.db.clone();
            let category = category.clone();
            defer_cleanup(move || async move {
                for sql in [
                    "DELETE FROM item WHERE category_id = $1",
                    "DELETE FROM category WHERE id = $1",
                ] {
                    let _ = sqlx::query(sql).bind(&category).execute(&db).await;
                }
            });
        }
        common::settle_cache_generations().await;
        assert!(
            categories.list_tags(&category).await.unwrap().is_empty(),
            "cached empty"
        );
        let tag = app
            .state
            .items()
            .create_tag(
                trovato_kernel::content::tag_kind::NewTag {
                    category_id: category.clone(),
                    label: "Made as an item".to_string(),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .expect("a tag made through the item service");
        let mut listed = Vec::new();
        for _ in 0..40 {
            listed = categories.list_tags(&category).await.unwrap();
            if !listed.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert_eq!(
            listed.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![tag.id]
        );
        assert!(
            app.state
                .items()
                .delete_tag(tag.id, &admin())
                .await
                .unwrap()
        );
        for _ in 0..40 {
            listed = categories.list_tags(&category).await.unwrap();
            if listed.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert!(listed.is_empty(), "{listed:?}");
    });
}

/// A category of several parents on the shared database, deleted at the end
/// with whatever is left in it.
async fn shared_category(app: &TestApp, name: &str) -> String {
    let category = format!("bg11p13_{name}_{}", suffix());
    app.state
        .categories()
        .create_category(CreateCategory {
            id: category.clone(),
            label: format!("BG11p13 {name}"),
            description: None,
            hierarchy: Some(2),
            weight: None,
        })
        .await
        .expect("a category");
    let db = app.db.clone();
    let gone = category.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE category_id = $1",
            "DELETE FROM category WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(&gone).execute(&db).await;
        }
    });
    category
}

fn new_tag(category: &str, label: &str) -> CreateTag {
    CreateTag {
        category_id: category.to_string(),
        label: label.to_string(),
        description: None,
        slug: None,
        weight: None,
        parent_ids: Some(vec![]),
    }
}

/// Take the lock every tag write of `category` waits for, in a transaction;
/// with the id of its session.
async fn hold_category(
    app: &TestApp,
    category: &str,
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = app.db.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM category WHERE id = $1 FOR NO KEY UPDATE")
            .bind(category)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    (tx, pid)
}

/// Wait until `n` sessions wait for the session `pid`, directly or behind one
/// that does.
async fn wait_for_waiters(app: &TestApp, pid: i32, n: i64) {
    for _ in 0..600 {
        let waiting: i64 = sqlx::query_scalar(
            "WITH RECURSIVE w(pid) AS ( \
                 SELECT $1::int \
                 UNION \
                 SELECT a.pid FROM pg_stat_activity a JOIN w ON w.pid = ANY(pg_blocking_pids(a.pid)) \
             ) SELECT count(*) - 1 FROM w",
        )
        .bind(pid)
        .fetch_one(&app.db)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{n} session(s) never waited for the category's lock");
}

/// A tag made while its category is being deleted is deleted as every other
/// tag of it is, its count with it: the delete reads the tags once it
/// holds the lock the new tag was made under.
#[test]
fn a_tag_made_during_its_categorys_delete_is_deleted_whole() {
    run_test(async {
        let app = shared_app().await;
        let category = shared_category(app, "race").await;
        let (mut tx, pid) = hold_category(app, &category).await;
        let delete = {
            let categories = app.state.categories().clone();
            let category = category.clone();
            tokio::spawn(async move { categories.delete_category(&category).await })
        };
        wait_for_waiters(app, pid, 1).await;
        // The writer that holds the lock makes a tag, which a post then counts.
        let tag = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
             item_group_id, category_id) VALUES ($1, 'tag', 'Late', $2, 1, '{}', 9, 9, $1, $3)",
        )
        .bind(tag)
        .bind(Uuid::nil())
        .bind(&category)
        .execute(&mut *tx)
        .await
        .expect("a late tag");
        sqlx::query(
            "INSERT INTO item_aggregate (name, key, scope, value) VALUES ('tagged', $1, '', 1)",
        )
        .bind(tag.to_string())
        .execute(&mut *tx)
        .await
        .expect("its count");
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ =
                    sqlx::query("DELETE FROM item_aggregate WHERE name = 'tagged' AND key = $1")
                        .bind(tag.to_string())
                        .execute(&db)
                        .await;
            });
        }
        tx.commit().await.unwrap();
        assert!(delete.await.unwrap().unwrap(), "the category is deleted");
        let left: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM item WHERE id = $1), \
                    (SELECT count(*) FROM item_aggregate WHERE name = 'tagged' AND key = $2)",
        )
        .bind(tag)
        .bind(tag.to_string())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(left, (0, 0), "the tag, and its count");
    });
}

/// Two parents added at once are both kept, and so is one added while another
/// is taken away: each change is made to the parents the tag has when it is
/// written.
#[test]
fn parents_changed_at_once_are_all_kept() {
    run_test(async {
        let app = shared_app().await;
        let categories = app.state.categories().clone();
        let category = shared_category(app, "parents").await;
        let make = |label: &'static str| categories.create_tag(new_tag(&category, label));
        let child = make("Child").await.unwrap().id;
        let (a, b, c) = (
            make("A").await.unwrap().id,
            make("B").await.unwrap().id,
            make("C").await.unwrap().id,
        );
        let parents = async || {
            let mut ids: Vec<Uuid> = categories
                .get_parents(child)
                .await
                .unwrap()
                .into_iter()
                .map(|t| t.id)
                .collect();
            ids.sort();
            ids
        };

        // Both have read the tag, and wait for the lock.
        let (tx, pid) = hold_category(app, &category).await;
        let add = |parent: Uuid| {
            let categories = categories.clone();
            tokio::spawn(async move { categories.add_parent(child, parent).await })
        };
        let (one, two) = (add(a), add(b));
        wait_for_waiters(app, pid, 2).await;
        tx.rollback().await.unwrap();
        one.await.unwrap().expect("the first parent");
        two.await.unwrap().expect("the second parent");
        let mut both = vec![a, b];
        both.sort();
        assert_eq!(parents().await, both);

        let (tx, pid) = hold_category(app, &category).await;
        let one = add(c);
        let two = {
            let categories = categories.clone();
            tokio::spawn(async move { categories.remove_parent(child, a).await })
        };
        wait_for_waiters(app, pid, 2).await;
        tx.rollback().await.unwrap();
        one.await.unwrap().expect("a parent added");
        two.await.unwrap().expect("a parent removed");
        let mut both = vec![b, c];
        both.sort();
        assert_eq!(parents().await, both);
    });
}

/// A category deleted through config storage takes its tags as a delete
/// anywhere else does: a tag of another category that was under one of them, a
/// link the move kept, loses it in its field as well as in the index, and
/// the tags' counts go.
#[test]
fn a_config_delete_of_a_category_leaves_no_parent_behind() {
    use trovato_kernel::config_storage::{ConfigStorage, DirectConfigStorage, entity_types};
    run_test(async {
        let app = shared_app().await;
        let categories = app.state.categories();
        let (going, staying) = (
            shared_category(app, "going").await,
            shared_category(app, "staying").await,
        );
        let parent = categories
            .create_tag(new_tag(&going, "Parent"))
            .await
            .unwrap()
            .id;
        let child = categories
            .create_tag(new_tag(&staying, "Child"))
            .await
            .unwrap()
            .id;
        // A link between categories, as the move leaves one: no write makes it.
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('parent', \
             jsonb_build_array($2::text)) WHERE id = $1",
        )
        .bind(child)
        .bind(parent.to_string())
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id) VALUES ($1, $2, $3)",
        )
        .bind(child)
        .bind(parent)
        .bind(DEFAULT_TENANT_ID)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_aggregate (name, key, scope, value) VALUES ('tagged', $1, '', 1)",
        )
        .bind(parent.to_string())
        .execute(&app.db)
        .await
        .unwrap();
        {
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ =
                    sqlx::query("DELETE FROM item_aggregate WHERE name = 'tagged' AND key = $1")
                        .bind(parent.to_string())
                        .execute(&db)
                        .await;
            });
        }
        let storage = DirectConfigStorage::new(app.db.clone());
        assert!(
            storage
                .delete(entity_types::CATEGORY, &going)
                .await
                .expect("the category is deleted")
        );
        let (field, edges, counts): (Option<Value>, i64, i64) = sqlx::query_as(
            "SELECT (SELECT fields->'parent' FROM item WHERE id = $1), \
                    (SELECT count(*) FROM item_tag_parent WHERE tag_id = $1), \
                    (SELECT count(*) FROM item_aggregate WHERE name = 'tagged' AND key = $2)",
        )
        .bind(child)
        .bind(parent.to_string())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(
            field.is_none_or(|f| f == json!([]) || f.is_null()),
            "the child names no deleted parent"
        );
        assert_eq!((edges, counts), (0, 0));
    });
}

/// The category service makes a tag of the category's tag type as the request's
/// site reads it: a type of the main site alone makes one there and none on a
/// site that has no copy, and a type of another kind makes none anywhere.
#[test]
fn a_tag_is_made_of_the_type_its_site_has() {
    run_test(async {
        let app = shared_app().await;
        let categories = app.state.categories();
        let category = shared_category(app, "type").await;
        let own = format!("bg11p13_o_{}", suffix());
        let content = format!("bg11p13_c_{}", suffix());
        let site = Uuid::now_v7();
        {
            // Before the types: what is of them goes first (the last registered
            // runs first).
            let db = app.db.clone();
            let (own, content) = (own.clone(), content.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE type = $1")
                    .bind(&own)
                    .execute(&db)
                    .await;
                for sql in [
                    "DELETE FROM site_item_type WHERE tenant_id = $1",
                    "DELETE FROM tenant WHERE id = $1",
                ] {
                    let _ = sqlx::query(sql).bind(site).execute(&db).await;
                }
                let _ = sqlx::query("DELETE FROM item_type WHERE type = ANY($1)")
                    .bind(vec![own, content])
                    .execute(&db)
                    .await;
            });
        }
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("bg11p13-{}", suffix()))
            .execute(&app.db)
            .await
            .expect("a site");
        give_category(&app.db, &category, site).await;
        for (name, kind) in [(&own, "tag"), (&content, "content")] {
            sqlx::query(
                "INSERT INTO item_type (type, label, plugin, settings, kind, template) \
                 VALUES ($1, $1, 'core', '{}', $2, TRUE)",
            )
            .bind(name)
            .bind(kind)
            .execute(&app.db)
            .await
            .expect("a type of the main site");
        }
        let use_type = async |name: &str| {
            sqlx::query("UPDATE category SET tag_type = $2 WHERE id = $1")
                .bind(&category)
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
        };
        let stored = async || -> Vec<(String, String, Uuid, i64)> {
            sqlx::query_as(
                "SELECT i.title::text, i.type::text, i.tenant_id, \
                        (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id) \
                 FROM item i WHERE i.category_id = $1 ORDER BY i.title",
            )
            .bind(&category)
            .fetch_all(&app.db)
            .await
            .unwrap()
        };
        let on_site = Scope {
            tenant: site,
            network_host: false,
        };

        use_type(&content).await;
        assert!(
            categories
                .create_tag(new_tag(&category, "Kind"))
                .await
                .is_err()
        );
        use_type(&own).await;
        assert!(
            tenant_scope::scope(on_site, categories.create_tag(new_tag(&category, "Site")))
                .await
                .is_err(),
            "the site has no such type"
        );
        assert!(stored().await.is_empty(), "nothing is written");

        categories
            .create_tag(new_tag(&category, "Main"))
            .await
            .expect("the main site has the type");
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
             VALUES ($1, $2, $2, 'core', '{}', 'tag')",
        )
        .bind(site)
        .bind(&own)
        .execute(&app.db)
        .await
        .expect("the site's copy");
        tenant_scope::scope(on_site, categories.create_tag(new_tag(&category, "Site")))
            .await
            .expect("the site has a copy now");
        assert_eq!(
            stored().await,
            vec![
                ("Main".to_string(), own.clone(), DEFAULT_TENANT_ID, 1),
                ("Site".to_string(), own.clone(), site, 1)
            ]
        );
    });
}

/// The filter on a tag or any tag under it walks each tag once, however many
/// ways lead to it. Forty levels of two tags, each under both of the level
/// above, have 2^40 ways down: a walk of every way does not end.
#[test]
fn a_descendant_filter_walks_a_tag_of_many_parents_once() {
    run_test(async {
        let app = shared_app().await;
        let category = shared_category(app, "layers").await;
        let levels: Vec<[Uuid; 2]> = (0..40).map(|_| [Uuid::now_v7(), Uuid::now_v7()]).collect();
        for (n, level) in levels.iter().enumerate() {
            for tag in level {
                common::tags::insert_tag(
                    &app.db,
                    common::tags::SeedTag::new(*tag, &category, &format!("Level {n}")),
                )
                .await;
            }
        }
        let (mut tags, mut parents) = (Vec::new(), Vec::new());
        for pair in levels.windows(2) {
            for tag in pair[1] {
                for parent in pair[0] {
                    tags.push(tag);
                    parents.push(parent);
                }
            }
        }
        sqlx::query(
            "INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id) \
             SELECT t, p, $3 FROM unnest($1::uuid[], $2::uuid[]) AS l(t, p)",
        )
        .bind(&tags)
        .bind(&parents)
        .bind(DEFAULT_TENANT_ID)
        .execute(&app.db)
        .await
        .unwrap();
        // The first level's tags stand for posts: one holds a tag of the last
        // level in a field, and the other holds none.
        let holder = levels[0][0];
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('field_t', \
             jsonb_build_array($2::text)) WHERE id = $1",
        )
        .bind(holder)
        .bind(levels[39][1].to_string())
        .execute(&app.db)
        .await
        .unwrap();
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "kinds": ["tag"],
            "filters": [
                { "field": "id", "operator": "in", "value": levels[0] },
                { "field": "fields.field_t", "operator": "has_tag_or_descendants",
                  "value": levels[0][1] }
            ]
        }))
        .expect("a definition");
        let sql =
            trovato_kernel::gather::GatherQueryBuilder::new(definition, LIVE_STAGE_ID).build(1, 10);
        let found: Vec<Uuid> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT id FROM ({sql}) found")))
                .fetch_all(&app.db)
                .await
                .expect("the walk ends");
        assert_eq!(found, vec![holder]);
    });
}
