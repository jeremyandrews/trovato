#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plans of the tag item reads (BG11 part 12), on a scratch database of
//! their own with 10,000 tags in one category and 10,000 in another. Seeding
//! is slow, so it is a target of its own beside `tag_items_test`.
//!
//! Each read uses its partial index, sorts nothing past its page and never
//! scans `item`: by slug, in order by cursor, by prefix, and the children
//! and descendants through `item_tag_parent`.

mod common;

use common::run_test;
use serde_json::Value;
use trovato_kernel::content::tag_kind;
use uuid::Uuid;

/// Every node of an `EXPLAIN (FORMAT JSON)` plan.
fn nodes(plan: &Value) -> Vec<Value> {
    let mut all = vec![plan[0]["Plan"].clone()];
    let mut i = 0;
    while i < all.len() {
        if let Some(children) = all[i]["Plans"].as_array().cloned() {
            all.extend(children);
        }
        i += 1;
    }
    all
}

/// The rows a scan node read over all its loops, those it dropped included.
fn rows_read(node: &Value) -> f64 {
    let of = |key: &str| node[key].as_f64().unwrap_or(0.0);
    (of("Actual Rows") + of("Rows Removed by Filter") + of("Rows Removed by Index Recheck"))
        * of("Actual Loops")
}

/// What one read must show: no sequential scan of `item` (nor of
/// `item_tag_parent`), `index` used, and at most `bound` rows of `item` read.
fn check(what: &str, plan: &Value, index: &str, bound: f64) {
    let all = nodes(plan);
    println!("{what}: {plan:#}");
    for node in &all {
        assert!(
            !(node["Node Type"] == "Seq Scan"
                && (node["Relation Name"] == "item" || node["Relation Name"] == "item_tag_parent")),
            "{what} scans a table: {plan:#}"
        );
    }
    assert!(
        all.iter().any(|n| n["Index Name"] == index),
        "{what} reads {index}: {plan:#}"
    );
    let read: f64 = all
        .iter()
        .filter(|n| n["Relation Name"] == "item")
        .map(rows_read)
        .sum();
    assert!(read <= bound, "{what} read {read} item rows: {plan:#}");
}

async fn explain(pool: &sqlx::PgPool, sql: &str, binds: Vec<Value>) -> Value {
    // Bound as text and cast in a prepared wrapper would change the plan;
    // each read binds its own types, so the statement is prepared with
    // them: the values come as JSON and are bound by their shape.
    let statement = format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}");
    let mut query = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(statement));
    for b in binds {
        query = match b {
            Value::String(s) => match Uuid::parse_str(&s) {
                Ok(id) => query.bind(id),
                Err(_) => query.bind(s),
            },
            Value::Number(n) if n.is_i64() => query.bind(n.as_i64().unwrap()),
            Value::Number(n) => query.bind(n.as_f64().unwrap()),
            other => panic!("cannot bind {other}"),
        };
    }
    query.fetch_one(pool).await.expect("explain the read")
}

/// 10,000 tags in each of two categories, the first a tree ten wide; every
/// read on the first uses its partial index and reads what it returns.
#[test]
fn every_tag_read_uses_its_index_on_ten_thousand_tags() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p12_plans").await;
        let pool = db.pool();
        for sql in [
            "ALTER TABLE item DISABLE TRIGGER USER",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "INSERT INTO category (id, label, hierarchy, weight) VALUES \
             ('big', 'Big', 2, 0), ('noise', 'Noise', 2, 0)",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
        let tenant: Uuid = sqlx::query_scalar("SELECT id FROM tenant ORDER BY created LIMIT 1")
            .fetch_one(pool)
            .await
            .unwrap();
        const TAGS: i64 = 10_000;
        for category in ["big", "noise"] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                                   sticky, fields, language, tenant_id, kind, category_id) \
                 SELECT md5($1 || n::text)::uuid, 'tag', 'Tag ' || lpad(n::text, 5, '0'), $2, 1, \
                        n, n, 0, 0, \
                        jsonb_build_object('weight', n % 7, 'slug', 'tag-' || n::text), \
                        'en', $3, 2, $1 \
                 FROM generate_series(0, $4 - 1) n",
            )
            .bind(category)
            .bind(Uuid::nil())
            .bind(tenant)
            .bind(TAGS)
            .execute(pool)
            .await
            .expect("seed the tags");
        }
        // A tree ten wide in `big`: tag n's parent is tag (n - 1) / 10.
        sqlx::query(
            "INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id) \
             SELECT md5('big' || n::text)::uuid, md5('big' || ((n - 1) / 10)::text)::uuid, $1 \
             FROM generate_series(1, $2 - 1) n",
        )
        .bind(tenant)
        .bind(TAGS)
        .execute(pool)
        .await
        .expect("seed the tree");
        for sql in ["ANALYZE item", "ANALYZE item_tag_parent"] {
            sqlx::query(sql).execute(pool).await.unwrap();
        }
        let ids: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT title, id FROM item WHERE category_id = 'big' \
             AND title IN ('Tag 00000', 'Tag 00001', 'Tag 05000')",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let t = |n: i64| -> Value {
            let title = format!("Tag {n:05}");
            let id = ids
                .iter()
                .find(|(t, _)| *t == title)
                .expect("a seeded tag")
                .1;
            Value::String(id.to_string())
        };
        let site = Value::String(tenant.to_string());
        let big = Value::String("big".to_string());

        let plan = explain(
            pool,
            &tag_kind::by_slug_sql(),
            vec![site.clone(), big.clone(), Value::String("tag-4242".into())],
        )
        .await;
        check("by slug", &plan, "idx_item_tag_slug", 1.0);

        const PAGE: i64 = 50;
        let plan = explain(
            pool,
            &tag_kind::in_order_sql(false),
            vec![site.clone(), big.clone(), Value::from(PAGE)],
        )
        .await;
        check(
            "the first page in order",
            &plan,
            "idx_item_tag_order",
            PAGE as f64,
        );
        let plan = explain(
            pool,
            &tag_kind::in_order_sql(true),
            vec![
                site.clone(),
                big.clone(),
                Value::from(PAGE),
                Value::from(3),
                Value::String("Tag 05000".into()),
                t(5000),
            ],
        )
        .await;
        check(
            "a deep page in order",
            &plan,
            "idx_item_tag_order",
            PAGE as f64,
        );

        let plan = explain(
            pool,
            &tag_kind::by_prefix_sql(),
            vec![
                site.clone(),
                big.clone(),
                Value::String("tag 042".into()),
                Value::from(10),
            ],
        )
        .await;
        check("by prefix", &plan, "idx_item_tag_prefix", 10.0);

        let plan = explain(pool, &tag_kind::children_sql(), vec![site.clone(), t(0)]).await;
        check("children", &plan, "idx_item_tag_parent_parent", 10.0);

        // Tag 1's subtree: 1, 10 to 19, 100 to 199, 1,000 to 1,999.
        let plan = explain(pool, &tag_kind::descendants_sql(), vec![site.clone(), t(1)]).await;
        check(
            "descendants",
            &plan,
            "idx_item_tag_parent_parent",
            1111.0 * 2.0,
        );
    });
}
