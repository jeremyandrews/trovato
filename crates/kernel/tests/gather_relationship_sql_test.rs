#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Gather filters and sorts on related tables (B379a).
//!
//! Builds definitions over tables this file creates and registers, asserts
//! the SQL the builder prints (`--nocapture` shows each), and asserts rows on
//! seeded data: follow feeds, `exists` and `not_exists`, chained semi joins,
//! a sort through a join, the anonymous viewer, private rows, and paging.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::collections::HashMap;

use common::{TestApp, run_test, shared_app};
use trovato_kernel::gather::{
    DisplayFormat, GatherQueryBuilder, GatherService, JoinableTable, PagerConfig, PagerStyle,
    QueryContext, QueryDefinition, QueryDisplay, RowScope, register_joinable_table,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const ITEM_TYPE: &str = "gather_relsql_test";

/// One turn at the tables and the item type, across both copies of this target.
static TABLES_LOCK: common::SiteLock = common::SiteLock::new("gather_relationship_sql_tables");
const TYPE_SEED_LOCK: i64 = 0x_1A46_0000_0379;
const TABLES: [&str; 5] = [
    "test_follow",
    "test_bookmark",
    "test_count",
    "test_group_content",
    "test_group_member",
];

fn register_tables() {
    let unique = |cols: &[&str]| vec![cols.iter().map(|c| c.to_string()).collect::<Vec<_>>()];
    register_joinable_table(JoinableTable {
        table: "test_follow".into(),
        columns: None,
        unique_keys: unique(&["follower_id", "followed_id"]),
        row_scope: None,
    })
    .unwrap();
    register_joinable_table(JoinableTable {
        table: "test_bookmark".into(),
        columns: Some(vec!["user_id".into(), "item_id".into()]),
        unique_keys: Vec::new(),
        row_scope: Some(RowScope::OwnerIsViewer {
            column: "user_id".into(),
        }),
    })
    .unwrap();
    register_joinable_table(JoinableTable {
        table: "test_count".into(),
        columns: None,
        unique_keys: unique(&["item_id"]),
        row_scope: None,
    })
    .unwrap();
    for table in ["test_group_content", "test_group_member"] {
        register_joinable_table(JoinableTable::open(table)).unwrap();
    }
}

fn def(json: serde_json::Value) -> QueryDefinition {
    serde_json::from_value(json).expect("definition parses")
}

fn viewer(id: Uuid) -> UserContext {
    UserContext::administrator(id, vec!["administer site".to_string()])
}

fn display(per_page: u32) -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(per_page),
        pager: PagerConfig {
            enabled: true,
            style: PagerStyle::Full,
            show_count: true,
            zero_based: false,
        },
        empty_text: None,
        header: None,
        footer: None,
        canonical_url: None,
        routes: Vec::new(),
        feed: None,
        layout: Default::default(),
    }
}

/// The follow feed of the task: items whose author the current user follows.
fn follow_feed_json() -> serde_json::Value {
    serde_json::json!({
        "base_table": "item",
        "stage_aware": false,
        "filters": [{"field": "status", "operator": "equals", "value": 1}],
        "relationships": [{
            "name": "f",
            "target_table": "test_follow",
            "mode": "exists",
            "local_field": "author_id",
            "foreign_field": "followed_id",
            "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]
        }],
        "sorts": [{"field": "created", "direction": "desc"}]
    })
}

/// The keyed page of the follow feed (`GatherQueryBuilder::keyed_exists`): each
/// followed author's first `per_key` items, merged and cut to the window.
fn keyed_page(me: &str, per_key: u32, limit: u32, offset: u32) -> String {
    format!(
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE \"item\".\"status\" = '1' AND (item.kind = 0) AND \"item\".\"id\" IN \
         (SELECT \"x\".\"id\" FROM (SELECT \"f\".\"followed_id\" AS \"key\" FROM \"test_follow\" AS \"f\" \
         WHERE \"f\".\"follower_id\" = '{me}') AS \"gather_keys\" INNER JOIN LATERAL \
         (SELECT \"item\".\"created\", \"item\".\"id\" FROM \"item\" WHERE \"item\".\"status\" = '1' AND (item.kind = 0) \
         AND \"item\".\"author_id\" = \"gather_keys\".\"key\" ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC \
         LIMIT {per_key}) AS \"x\" ON TRUE ORDER BY \"x\".\"created\" DESC, \"x\".\"id\" DESC \
         LIMIT {limit} OFFSET {offset}) ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC LIMIT {limit}"
    )
}

#[test]
fn the_follow_feed_page_is_keyed_and_a_deep_page_is_one_exists() {
    register_tables();
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    // `current_user` is resolved by the service before the builder runs.
    let mut json = follow_feed_json();
    json["relationships"][0]["conditions"][0]["value"] = serde_json::json!(me.to_string());
    let sql = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID)
        .with_viewer(Some(viewer(me)))
        .build(1, 21);
    println!("follow feed:\n{sql}\n");
    assert_eq!(
        sql,
        keyed_page("0193a5a0-0000-7000-8000-0000000000aa", 21, 21, 0)
    );
    // Deeper than a keyed page reads, and the count, stay `EXISTS`.
    let mut json = follow_feed_json();
    json["relationships"][0]["conditions"][0]["value"] = serde_json::json!(me.to_string());
    let deep = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID)
        .with_viewer(Some(viewer(me)))
        .build(51, 20);
    println!("deep page:\n{deep}\n");
    assert_eq!(
        deep,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE \"item\".\"status\" = '1' AND (item.kind = 0) AND EXISTS(SELECT 1 \
         FROM \"test_follow\" AS \"f\" WHERE \"f\".\"followed_id\" = \"item\".\"author_id\" \
         AND \"f\".\"follower_id\" = '0193a5a0-0000-7000-8000-0000000000aa') \
         ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC LIMIT 20 OFFSET 1000"
    );
}

#[test]
fn an_or_of_two_exists_and_a_not_exists_compile_inside_the_where() {
    register_tables();
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    let blocked = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000bb").unwrap();
    let sql = GatherQueryBuilder::new(def(or_feed_json(me, blocked)), LIVE_STAGE_ID)
        .with_viewer(Some(viewer(me)))
        .build(1, 21);
    println!("or feed:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE (NOT EXISTS(SELECT 1 FROM \"test_follow\" AS \"nb\" \
         WHERE \"nb\".\"followed_id\" = \"item\".\"author_id\" AND \"nb\".\"followed_id\" = \
         '0193a5a0-0000-7000-8000-0000000000bb')) AND (EXISTS(SELECT 1 FROM \"test_follow\" AS \"f\" \
         WHERE \"f\".\"followed_id\" = \"item\".\"author_id\" AND \"f\".\"follower_id\" = \
         '0193a5a0-0000-7000-8000-0000000000aa') OR EXISTS(SELECT 1 FROM \"test_bookmark\" AS \"bm\" \
         WHERE \"bm\".\"item_id\" = \"item\".\"id\" AND \"bm\".\"user_id\" = \
         '0193a5a0-0000-7000-8000-0000000000aa')) AND (item.kind = 0) \
         ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC LIMIT 21 OFFSET 0"
    );
}

fn or_feed_json(me: Uuid, blocked: Uuid) -> serde_json::Value {
    serde_json::json!({
        "base_table": "item",
        "stage_aware": false,
        "relationships": [
            {"name": "f", "target_table": "test_follow", "mode": "exists",
             "local_field": "author_id", "foreign_field": "followed_id",
             "conditions": [{"field": "follower_id", "operator": "equals", "value": me.to_string()}]},
            {"name": "bm", "target_table": "test_bookmark", "mode": "exists",
             "local_field": "id", "foreign_field": "item_id"},
            {"name": "nb", "target_table": "test_follow", "mode": "exists",
             "local_field": "author_id", "foreign_field": "followed_id",
             "conditions": [{"field": "followed_id", "operator": "equals", "value": blocked.to_string()}]}
        ],
        "filter_groups": [{"conjunction": "or", "filters": [
            {"field": "f", "operator": "exists"},
            {"field": "bm", "operator": "exists"}
        ]}],
        "filters": [{"field": "nb", "operator": "not_exists"}],
        "sorts": [{"field": "created", "direction": "desc"}]
    })
}

fn nested_json(me: &str) -> serde_json::Value {
    serde_json::json!({
        "base_table": "item",
        "stage_aware": false,
        "relationships": [
            {"name": "gc", "target_table": "test_group_content", "mode": "exists",
             "local_field": "id", "foreign_field": "item_id"},
            {"name": "gm", "target_table": "test_group_member", "mode": "exists",
             "local_table": "gc", "local_field": "group_id", "foreign_field": "group_id",
             "conditions": [{"field": "user_id", "operator": "equals", "value": me}]}
        ],
        "sorts": [{"field": "created", "direction": "desc"}]
    })
}

fn count_sort_json() -> serde_json::Value {
    serde_json::json!({
        "base_table": "item",
        "stage_aware": false,
        "relationships": [{
            "name": "cnt", "target_table": "test_count",
            "local_field": "id", "foreign_field": "item_id"
        }],
        "sorts": [{"field": "n", "table_alias": "cnt", "direction": "desc"}]
    })
}

#[test]
fn nested_exists_and_a_sort_through_a_join_compile() {
    register_tables();
    let me = "0193a5a0-0000-7000-8000-0000000000aa";
    let sql = GatherQueryBuilder::new(def(nested_json(me)), LIVE_STAGE_ID)
        .with_viewer(Some(viewer(Uuid::parse_str(me).unwrap())))
        .build(1, 21);
    println!("nested:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE (item.kind = 0) AND EXISTS(SELECT 1 FROM \"test_group_content\" AS \
         \"gc\" WHERE \"gc\".\"item_id\" = \"item\".\"id\" AND EXISTS(SELECT 1 FROM \
         \"test_group_member\" AS \"gm\" WHERE \"gm\".\"group_id\" = \"gc\".\"group_id\" AND \
         \"gm\".\"user_id\" = '0193a5a0-0000-7000-8000-0000000000aa')) \
         ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC LIMIT 21 OFFSET 0"
    );

    let sql = GatherQueryBuilder::new(def(count_sort_json()), LIVE_STAGE_ID).build(1, 21);
    println!("sort through a join:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" INNER JOIN \"test_count\" AS \"cnt\" ON \
         \"item\".\"id\" = \"cnt\".\"item_id\" WHERE item.kind = 0 ORDER BY \"cnt\".\"n\" DESC, \"item\".\"id\" DESC \
         LIMIT 21 OFFSET 0"
    );
    let count = GatherQueryBuilder::new(def(count_sort_json()), LIVE_STAGE_ID).build_count();
    println!("count:\n{count}\n");
    assert_eq!(
        count,
        "SELECT COUNT(*) FROM \"item\" INNER JOIN \"test_count\" AS \"cnt\" ON \"item\".\"id\" = \"cnt\".\"item_id\" WHERE item.kind = 0"
    );

    let mut json = follow_feed_json();
    json["relationships"][0]["conditions"][0]["value"] =
        serde_json::json!("0193a5a0-0000-7000-8000-0000000000aa");
    let builder = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID);
    let page_two = builder.build(2, 20);
    println!("page two:\n{page_two}\n");
    assert_eq!(
        page_two,
        keyed_page("0193a5a0-0000-7000-8000-0000000000aa", 40, 20, 20)
    );
    let follow_count = builder.build_count();
    println!("follow count:\n{follow_count}\n");
    assert_eq!(
        follow_count,
        "SELECT COUNT(*) FROM \"item\" WHERE \"item\".\"status\" = '1' AND (item.kind = 0) AND EXISTS(SELECT 1 FROM \"test_follow\" AS \"f\" WHERE \"f\".\"followed_id\" = \"item\".\"author_id\" AND \"f\".\"follower_id\" = '0193a5a0-0000-7000-8000-0000000000aa')"
    );
}

#[test]
fn a_private_table_scope_is_in_every_subquery_and_join() {
    register_tables();
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    let other = "0193a5a0-0000-7000-8000-0000000000cc";
    let json = serde_json::json!({
        "base_table": "item", "stage_aware": false,
        "relationships": [{"name": "bm", "target_table": "test_bookmark", "mode": "exists",
            "local_field": "id", "foreign_field": "item_id",
            "conditions": [{"field": "user_id", "operator": "equals", "value": other}]}]
    });
    let sql = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID)
        .with_viewer(Some(viewer(me)))
        .build(1, 21);
    println!("private rows, exists:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE (item.kind = 0) AND EXISTS(SELECT 1 FROM \"test_bookmark\" AS \"bm\" WHERE \"bm\".\"item_id\" = \"item\".\"id\" AND \"bm\".\"user_id\" = '0193a5a0-0000-7000-8000-0000000000aa' AND \"bm\".\"user_id\" = '0193a5a0-0000-7000-8000-0000000000cc') ORDER BY \"item\".\"id\" ASC LIMIT 21 OFFSET 0"
    );
    let json = serde_json::json!({
        "base_table": "item", "stage_aware": false,
        "relationships": [{"name": "bm", "target_table": "test_bookmark", "join_type": "left",
            "local_field": "id", "foreign_field": "item_id"}]
    });
    let sql = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID)
        .with_viewer(None)
        .build(1, 21);
    println!("private rows, join, anonymous:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" LEFT JOIN \"test_bookmark\" AS \"bm\" ON \"item\".\"id\" = \"bm\".\"item_id\" AND (FALSE) WHERE item.kind = 0 ORDER BY \"item\".\"id\" ASC LIMIT 21 OFFSET 0"
    );
}

#[test]
fn validation_names_the_offending_relationship() {
    register_tables();
    let check = |json: serde_json::Value| GatherService::validate_definition(&def(json));
    let rel = |extra: serde_json::Value| {
        let mut rel = serde_json::json!({"name": "r", "target_table": "test_follow",
            "local_field": "author_id", "foreign_field": "followed_id"});
        for (k, v) in extra.as_object().unwrap() {
            rel[k] = v.clone();
        }
        serde_json::json!({"base_table": "item", "relationships": [rel]})
    };

    // A join to a table with unique keys must bind one fully.
    let errors = check(rel(serde_json::json!({})));
    assert!(
        errors
            .iter()
            .any(|e| e.contains("Relationship 'r'") && e.contains("unique key")),
        "{errors:?}"
    );
    let bound = rel(serde_json::json!({"conditions": [
        {"field": "follower_id", "operator": "equals", "value": "current_user"}]}));
    let errors = check(bound);
    assert!(errors.is_empty(), "{errors:?}");
    // exists never multiplies rows, so it needs no key.
    assert!(check(rel(serde_json::json!({"mode": "exists"}))).is_empty());

    // The denylist wins; a denied table cannot even register.
    let errors = check(
        serde_json::json!({"base_table": "item", "relationships": [{"name": "u",
        "target_table": "users", "mode": "exists", "local_field": "author_id", "foreign_field": "id"}]}),
    );
    assert!(errors.iter().any(|e| e.contains("may not be joined")));
    assert!(register_joinable_table(JoinableTable::open("users")).is_err());

    // Column allowlist: test_bookmark exposes user_id and item_id only.
    let errors = check(
        serde_json::json!({"base_table": "item", "relationships": [{"name": "b",
        "target_table": "test_bookmark", "mode": "exists", "local_field": "id", "foreign_field": "item_id",
        "conditions": [{"field": "secret_note", "operator": "equals", "value": "x"}]}]}),
    );
    assert!(
        errors.iter().any(|e| e.contains("Relationship 'b'")),
        "{errors:?}"
    );

    // An exists alias is only a predicate: no sort or filter reads it.
    let mut json = rel(serde_json::json!({"mode": "exists"}));
    json["sorts"] = serde_json::json!([{"field": "created", "table_alias": "r"}]);
    assert!(
        check(json)
            .iter()
            .any(|e| e.contains("exists relationship"))
    );
    // Unknown alias, unknown local_table, bad identifiers.
    let mut json = rel(serde_json::json!({"mode": "exists", "local_table": "nope"}));
    json["filters"] =
        serde_json::json!([{"field": "x", "table_alias": "zz", "operator": "equals", "value": 1}]);
    let errors = check(json);
    assert!(errors.iter().any(|e| e.contains("local_table 'nope'")));
    assert!(
        errors
            .iter()
            .any(|e| e.contains("unknown relationship 'zz'"))
    );
    let errors = check(rel(
        serde_json::json!({"mode": "exists", "foreign_field": "a; drop"}),
    ));
    assert!(errors.iter().any(|e| e.contains("foreign field")));

    // Limits: 8 exists, nesting depth 3.
    let many: Vec<_> = (0..9)
        .map(|i| {
            serde_json::json!({"name": format!("e{i}"), "target_table": "item",
            "mode": "exists", "local_field": "id", "foreign_field": "id"})
        })
        .collect();
    let errors = check(serde_json::json!({"base_table": "item", "relationships": many}));
    assert!(errors.iter().any(|e| e.contains("exists relationships")));
    let chain: Vec<_> = (0..4)
        .map(|i| {
            let mut r = serde_json::json!({"name": format!("c{i}"), "target_table": "item",
                "mode": "exists", "local_field": "id", "foreign_field": "id"});
            if i > 0 {
                r["local_table"] = serde_json::json!(format!("c{}", i - 1));
            }
            r
        })
        .collect();
    let errors = check(serde_json::json!({"base_table": "item", "relationships": chain}));
    assert!(
        errors
            .iter()
            .any(|e| e.contains("Relationship 'c3'") && e.contains("nest"))
    );
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("lock");
    let settings = serde_json::json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Relationship SQL Test', 'Fixture', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit");
    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "Relationship SQL Test",
            Some("Fixture"),
            settings,
        )
        .await
        .ok();
}

async fn user(app: &TestApp, label: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(format!("{label}_{}", id.simple()))
        .bind(format!("{label}_{}@example.test", id.simple()))
        .execute(&app.db)
        .await
        .expect("create user");
    id
}

async fn item(app: &TestApp, marker: &str, label: &str, author: Uuid, created: i64) -> Uuid {
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("{marker} {label}"),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("relationship sql test".to_string()),
            },
            &admin,
        )
        .await
        .expect("create item")
        .id;
    sqlx::query("UPDATE item SET created = $1 WHERE id = $2")
        .bind(created)
        .bind(id)
        .execute(&app.db)
        .await
        .expect("set created");
    id
}

/// Titles (the label after the marker), in result order.
async fn run(
    app: &TestApp,
    mut json: serde_json::Value,
    marker: &str,
    viewer_ctx: UserContext,
    current_user: Option<Uuid>,
    per_page: u32,
    page: u32,
) -> (Vec<String>, u64) {
    json["item_type"] = serde_json::json!(ITEM_TYPE);
    let marker_filter =
        serde_json::json!({"field": "title", "operator": "contains", "value": marker});
    match json.get_mut("filters").and_then(|f| f.as_array_mut()) {
        Some(filters) => filters.push(marker_filter),
        None => json["filters"] = serde_json::json!([marker_filter]),
    }
    json["stage_aware"] = serde_json::json!(true);
    let ctx = QueryContext {
        current_user_id: current_user,
        viewer: Some(viewer_ctx),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    let result = app
        .state
        .gather()
        .execute_definition(
            &def(json),
            &display(per_page),
            page,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes");
    let titles = result
        .items
        .iter()
        .filter_map(|v| v.get("title").and_then(|t| t.as_str()))
        .map(|t| t.rsplit(' ').next().unwrap_or(t).to_string())
        .collect();
    (titles, result.total)
}

#[test]
fn related_table_filters_and_sorts_return_the_right_rows() {
    run_test(async {
        let app = shared_app().await;
        // The tables and the item type below have one name for the whole network.
        TABLES_LOCK.hold().await;
        let cleanup_db = app.db.clone();
        common::defer_cleanup(move || async move {
            // Where the body failed before its own cleanup: the items of the type
            // first, which keep the type from being deleted.
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(ITEM_TYPE).execute(&cleanup_db).await;
            }
            let _ = sqlx::query(
                "DROP TABLE IF EXISTS test_follow, test_bookmark, test_count, \
                 test_group_content, test_group_member",
            )
            .execute(&cleanup_db)
            .await;
        });
        ensure_item_type(app).await;
        register_tables();
        // A run that failed midway leaves its tables; start clean.
        sqlx::query(
            "DROP TABLE IF EXISTS test_follow, test_bookmark, test_count, \
             test_group_content, test_group_member",
        )
        .execute(&app.db)
        .await
        .unwrap();
        for ddl in [
            "CREATE TABLE test_follow (follower_id uuid NOT NULL, followed_id uuid NOT NULL, \
             created bigint NOT NULL DEFAULT 0, UNIQUE (follower_id, followed_id))",
            "CREATE TABLE test_bookmark (user_id uuid NOT NULL, item_id uuid NOT NULL)",
            "CREATE TABLE test_count (item_id uuid NOT NULL UNIQUE, n integer NOT NULL)",
            "CREATE TABLE test_group_content (group_id uuid NOT NULL, item_id uuid NOT NULL)",
            "CREATE TABLE test_group_member (group_id uuid NOT NULL, user_id uuid NOT NULL)",
        ] {
            sqlx::query(ddl)
                .execute(&app.db)
                .await
                .expect("create test table");
        }

        let marker = format!("relsql{}", Uuid::now_v7().simple());
        let (me, b, c, d) = (
            user(app, "me").await,
            user(app, "authb").await,
            user(app, "authc").await,
            user(app, "authd").await,
        );
        let b1 = item(app, &marker, "b1", b, 100).await;
        let b2 = item(app, &marker, "b2", b, 300).await;
        let c1 = item(app, &marker, "c1", c, 200).await;
        let d1 = item(app, &marker, "d1", d, 400).await;
        let d2 = item(app, &marker, "d2", d, 50).await;
        let items = [b1, b2, c1, d1, d2];

        // me follows b and c; me bookmarked d1; b bookmarked c1 (not mine).
        for followed in [b, c] {
            sqlx::query("INSERT INTO test_follow (follower_id, followed_id) VALUES ($1, $2)")
                .bind(me)
                .bind(followed)
                .execute(&app.db)
                .await
                .unwrap();
        }
        // someone else follows d: must not leak into my feed.
        sqlx::query("INSERT INTO test_follow (follower_id, followed_id) VALUES ($1, $2)")
            .bind(b)
            .bind(d)
            .execute(&app.db)
            .await
            .unwrap();
        for (u, i) in [(me, d1), (b, c1)] {
            sqlx::query("INSERT INTO test_bookmark (user_id, item_id) VALUES ($1, $2)")
                .bind(u)
                .bind(i)
                .execute(&app.db)
                .await
                .unwrap();
        }
        // groups: g1 (me is a member) holds b1 and d2; g2 (not mine) holds c1.
        let (g1, g2) = (Uuid::now_v7(), Uuid::now_v7());
        for (g, i) in [(g1, b1), (g1, d2), (g2, c1)] {
            sqlx::query("INSERT INTO test_group_content (group_id, item_id) VALUES ($1, $2)")
                .bind(g)
                .bind(i)
                .execute(&app.db)
                .await
                .unwrap();
        }
        for (g, u) in [(g1, me), (g2, b)] {
            sqlx::query("INSERT INTO test_group_member (group_id, user_id) VALUES ($1, $2)")
                .bind(g)
                .bind(u)
                .execute(&app.db)
                .await
                .unwrap();
        }
        // counts: b1 and b2 tie, c1 leads, d1 trails, d2 has none.
        for (i, n) in [(b1, 5), (b2, 5), (c1, 9), (d1, 1)] {
            sqlx::query("INSERT INTO test_count (item_id, n) VALUES ($1, $2)")
                .bind(i)
                .bind(n)
                .execute(&app.db)
                .await
                .unwrap();
        }

        let run_as = |json: serde_json::Value, who: Uuid, per_page: u32, page: u32| {
            let marker = marker.clone();
            async move { run(app, json, &marker, viewer(who), Some(who), per_page, page).await }
        };

        // Follow feed, newest first.
        let (titles, total) = run_as(follow_feed_json(), me, 20, 1).await;
        assert_eq!(titles, ["b2", "c1", "b1"]);
        assert_eq!(total, 3);

        // OR of two exists, with a not_exists excluding author b.
        let (titles, total) = run_as(or_feed_json(me, b), me, 20, 1).await;
        assert_eq!(titles, ["d1", "c1"]);
        assert_eq!(total, 2);

        // Nested: items in a group I belong to.
        let (titles, _) = run_as(nested_json("current_user"), me, 20, 1).await;
        assert_eq!(titles, ["b1", "d2"]);
        let (titles, _) = run_as(nested_json("current_user"), b, 20, 1).await;
        assert_eq!(titles, ["c1"]);

        // Sort by a related count; ties broken by id (descending, like the sort).
        let (titles, total) = run_as(count_sort_json(), me, 20, 1).await;
        let mut tied = [(b1, "b1"), (b2, "b2")];
        tied.sort_by_key(|y| std::cmp::Reverse(y.0));
        assert_eq!(titles, ["c1", tied[0].1, tied[1].1, "d1"]);
        assert_eq!(total, 4);

        // Count and paging agree with the row query: no duplicates, no gaps.
        for json in [count_sort_json(), follow_feed_json()] {
            let (all, total) = run_as(json.clone(), me, 50, 1).await;
            let mut paged = Vec::new();
            for page in 1..=3 {
                let (rows, t) = run_as(json.clone(), me, 2, page).await;
                assert_eq!(t, total);
                paged.extend(rows);
            }
            assert_eq!(paged, all, "pages must tile the row query");
            assert_eq!(all.len() as u64, total);
        }

        // The anonymous viewer (nil id, no current user) gets nothing, not everything.
        let anon = Uuid::nil();
        let (titles, total) =
            run(app, follow_feed_json(), &marker, viewer(anon), None, 20, 1).await;
        assert!(titles.is_empty() && total == 0, "{titles:?}");
        let (titles, _) = run(
            app,
            nested_json("current_user"),
            &marker,
            viewer(anon),
            None,
            20,
            1,
        )
        .await;
        assert!(titles.is_empty());

        // A viewer never reads another user's bookmarks, even naming them.
        let bookmarks = |who: Uuid| {
            serde_json::json!({
                "base_table": "item",
                "relationships": [{"name": "bm", "target_table": "test_bookmark",
                    "mode": "exists", "local_field": "id", "foreign_field": "item_id",
                    "conditions": [{"field": "user_id", "operator": "equals", "value": who.to_string()}]}]
            })
        };
        let (titles, _) = run_as(bookmarks(b), me, 20, 1).await; // b bookmarked c1
        assert!(
            titles.is_empty(),
            "another user's bookmarks leaked: {titles:?}"
        );
        let (titles, _) = run_as(bookmarks(me), me, 20, 1).await;
        assert_eq!(titles, ["d1"]);
        // The same through a join's ON clause.
        let joined = serde_json::json!({
            "base_table": "item",
            "relationships": [{"name": "bm", "target_table": "test_bookmark",
                "local_field": "id", "foreign_field": "item_id",
                "conditions": [{"field": "user_id", "operator": "equals", "value": b.to_string()}]}]
        });
        let (titles, _) = run_as(joined, me, 20, 1).await;
        assert!(titles.is_empty(), "{titles:?}");

        // Clean up, then prove nothing is left.
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        for id in items {
            app.state.items().delete(id, &admin).await.ok();
        }
        sqlx::query(
            "DROP TABLE IF EXISTS test_follow, test_bookmark, test_count, \
             test_group_content, test_group_member",
        )
        .execute(&app.db)
        .await
        .unwrap();
        for user in [me, b, c, d] {
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user)
                .execute(&app.db)
                .await
                .unwrap();
        }
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(ITEM_TYPE)
            .execute(&app.db)
            .await
            .expect("delete the seeded item type");
        let left_types: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_type WHERE type = $1")
            .bind(ITEM_TYPE)
            .fetch_one(&app.db)
            .await
            .unwrap();

        let left_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_name = ANY($1)",
        )
        .bind(TABLES.iter().map(|t| t.to_string()).collect::<Vec<_>>())
        .fetch_one(&app.db)
        .await
        .unwrap();
        let left_items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title LIKE $1")
            .bind(format!("{marker}%"))
            .fetch_one(&app.db)
            .await
            .unwrap();
        let left_users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = ANY($1)")
            .bind(vec![me, b, c, d])
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(
            (left_tables, left_items, left_users, left_types),
            (0, 0, 0, 0),
            "test leftovers"
        );
    });
}

#[test]
fn a_right_join_to_a_scoped_table_is_refused() {
    register_tables();
    let errors = GatherService::validate_definition(&def(serde_json::json!({
        "base_table": "item",
        "relationships": [{"name": "bm", "target_table": "test_bookmark", "join_type": "right",
            "local_field": "id", "foreign_field": "item_id"}]
    })));
    assert!(
        errors
            .iter()
            .any(|e| e.contains("'bm'") && e.contains("right join")),
        "{errors:?}"
    );
}

#[test]
fn a_list_value_does_not_bind_a_unique_key_and_never_drops_out_of_the_on_clause() {
    register_tables();
    let json = serde_json::json!({
        "base_table": "item", "stage_aware": false,
        "relationships": [{"name": "f", "target_table": "test_follow",
            "local_field": "author_id", "foreign_field": "followed_id",
            "conditions": [{"field": "follower_id", "operator": "equals",
                "value": ["0193a5a0-0000-7000-8000-0000000000aa"]}]}]
    });
    let errors = GatherService::validate_definition(&def(json.clone()));
    assert!(
        errors.iter().any(|e| e.contains("unique key")),
        "{errors:?}"
    );
    // A condition with no usable value restricts the join rather than vanishing.
    let sql = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID).build(1, 21);
    assert!(sql.contains("AND (FALSE)"), "{sql}");
}

#[test]
fn a_filter_on_a_join_gets_the_id_tie_breaker() {
    register_tables();
    let sql = GatherQueryBuilder::new(
        def(serde_json::json!({
            "base_table": "item", "stage_aware": false,
            "relationships": [{"name": "cnt", "target_table": "test_count",
                "local_field": "id", "foreign_field": "item_id"}],
            "filters": [{"field": "n", "table_alias": "cnt", "operator": "greater_than", "value": 1}],
            "sorts": [{"field": "created", "direction": "desc"}]
        })),
        LIVE_STAGE_ID,
    )
    .build(1, 21);
    println!("filter on a join:\n{sql}\n");
    assert!(
        sql.contains("ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC"),
        "{sql}"
    );
}

#[test]
fn a_condition_naming_the_current_item_counts_as_naming_it() {
    let d = def(serde_json::json!({
        "base_table": "item",
        "relationships": [{"name": "f", "target_table": "test_follow", "mode": "exists",
            "local_field": "author_id", "foreign_field": "followed_id",
            "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_item"}]}]
    }));
    assert!(d.names_current_item());
}

#[test]
fn a_keyed_page_needs_a_pinned_unique_key_and_only_semi_joins() {
    register_tables();
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    let build = |json: serde_json::Value| {
        GatherQueryBuilder::new(def(json), LIVE_STAGE_ID)
            .with_viewer(Some(viewer(me)))
            .build(1, 20)
    };
    let keyed = |sql: &str| sql.contains("LATERAL");

    // The follow feed with its key pinned to the viewer: keyed.
    let mut json = follow_feed_json();
    json["relationships"][0]["conditions"][0]["value"] = serde_json::json!(me.to_string());
    assert!(keyed(&build(json.clone())));

    // No condition pins `follower_id`: the keys are every follow, not one
    // owner's, so the relationship stays an `EXISTS`.
    let mut unpinned = json.clone();
    unpinned["relationships"][0]["conditions"] = serde_json::json!([]);
    assert!(!keyed(&build(unpinned)));

    // A list does not pin a key.
    let mut listed = json.clone();
    listed["relationships"][0]["conditions"][0] = serde_json::json!(
        {"field": "follower_id", "operator": "in", "value": [me.to_string()]});
    assert!(!keyed(&build(listed)));

    // A table with no unique key (the bookmarks) is not keyed.
    let bookmarks = serde_json::json!({
        "base_table": "item", "stage_aware": false,
        "relationships": [{"name": "bm", "target_table": "test_bookmark", "mode": "exists",
            "local_field": "id", "foreign_field": "item_id"}],
        "sorts": [{"field": "created", "direction": "desc"}]
    });
    assert!(!keyed(&build(bookmarks)));

    // A sort on a related table, or a join beside the exists: not keyed.
    let mut sorted = json.clone();
    sorted["relationships"].as_array_mut().unwrap().push(serde_json::json!(
        {"name": "cnt", "target_table": "test_count", "local_field": "id", "foreign_field": "item_id"}));
    assert!(!keyed(&build(sorted)));

    // Referenced by a filter (an OR group, a `not_exists`): the filter owns it.
    let mut referenced = json;
    referenced["filters"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"field": "f", "operator": "not_exists"}));
    assert!(!keyed(&build(referenced)));
}

#[test]
fn a_keyed_page_is_never_read_through_a_whole_table_of_keys() {
    register_tables();
    let build =
        |json: serde_json::Value| GatherQueryBuilder::new(def(json), LIVE_STAGE_ID).build(1, 20);
    // A unique key of one column pins nothing: every row of the table would be
    // a key, so the relationship stays an `EXISTS`.
    let whole_table = serde_json::json!({
        "base_table": "item", "stage_aware": false,
        "relationships": [{"name": "cnt", "target_table": "test_count", "mode": "exists",
            "local_field": "id", "foreign_field": "item_id"}],
        "sorts": [{"field": "created", "direction": "desc"}]
    });
    let sql = build(whole_table);
    assert!(!sql.contains("LATERAL"), "{sql}");

    // A definition without relationships is a plain sorted page.
    let plain = serde_json::json!({
        "base_table": "item", "stage_aware": false,
        "sorts": [{"field": "created", "direction": "desc"}]
    });
    assert!(!build(plain).contains("LATERAL"));
}

#[test]
fn a_keyed_page_names_its_keys_apart_from_the_base_table() {
    register_tables();
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    let mut json = follow_feed_json();
    json["base_table"] = serde_json::json!("k");
    json["relationships"][0]["conditions"][0]["value"] = serde_json::json!(me.to_string());
    let sql = GatherQueryBuilder::new(def(json), LIVE_STAGE_ID)
        .with_viewer(Some(viewer(me)))
        .build(1, 20);
    assert!(sql.contains("LATERAL"), "{sql}");
    // The probe's `FROM "k"` must not capture the outer keys' alias.
    assert!(sql.contains("\"gather_keys\".\"key\""), "{sql}");
    assert!(!sql.contains("\"k\".\"key\""), "{sql}");
}
