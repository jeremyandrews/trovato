#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plans of the listings beside many profiles (BG11 part 14), on a scratch
//! database of their own with 5,000 pages and 20,000 accounts whose profiles
//! sort first in every order a listing has. Seeding is slow, so it is a target of
//! its own beside `profile_items_test`.
//!
//! A listing that shows no profile reads none: what it reads is what it returns,
//! however many accounts there are. No clock.

mod common;

use common::run_test;
use serde_json::{Value, json};
use trovato_kernel::content::kind;
use trovato_kernel::gather::GatherQueryBuilder;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use uuid::Uuid;

/// The rows of `item` the plan of `sql` read over all its loops, those it
/// dropped included. A read of the whole table counts all of them.
async fn rows_read(pool: &sqlx::PgPool, sql: &str) -> (f64, Value) {
    let statement = format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}");
    let plan: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(statement))
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut open = vec![&plan[0]["Plan"]];
    let mut read = 0.0;
    while let Some(node) = open.pop() {
        open.extend(node["Plans"].as_array().into_iter().flatten());
        if node["Relation Name"] == "item" {
            let of = |key: &str| node[key].as_f64().unwrap_or(0.0);
            read += of("Actual Loops")
                * (of("Actual Rows")
                    + of("Rows Removed by Filter")
                    + of("Rows Removed by Index Recheck"));
        }
    }
    (read, plan)
}

#[test]
fn a_listing_reads_past_no_profile() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p14_plans").await;
        let pool = db.pool();
        for sql in [
            "ALTER TABLE item DISABLE TRIGGER USER",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id, kind) \
             SELECT md5('page' || n)::uuid, 'page', 'Things ' || lpad(n::text, 5, '0'), $1, 1, \
                    n, n, $2, 0 FROM generate_series(1, 5000) n",
            // Profiles are newer than every page, and `Profile` sorts before.
            "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             SELECT md5('account' || n)::uuid, 'account_' || n, '', '', 1, $2 \
             FROM generate_series(1, 20000) n WHERE $1::uuid IS NOT NULL",
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id, kind) \
             SELECT md5('profile' || n)::uuid, 'profile', 'Profile', md5('account' || n)::uuid, 1, \
                    1000000 + n, 1000000 + n, $2, 4 \
             FROM generate_series(1, 20000) n WHERE $1::uuid IS NOT NULL",
            "ANALYZE item",
        ] {
            let query = sqlx::query(sql);
            let query = if sql.contains("$1") {
                query.bind(Uuid::nil()).bind(DEFAULT_TENANT_ID)
            } else {
                query
            };
            query.execute(pool).await.expect(sql);
        }
        // The few tiles and menu links of a new site are newer than the pages.
        let others: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind NOT IN (0, 4)")
            .fetch_one(pool)
            .await
            .unwrap();
        assert!(others < 10, "{others}");
        const PAGE: u32 = 10;
        // With its kinds looked up by name the planner may sort every row there is
        // of them, but none of them is a profile.
        const PAGES: u32 = 5000;
        let gather = |kinds: Value, field: &str, direction: &str| {
            let definition = json!({ "base_table": "item", "kinds": kinds,
                "sorts": [{ "field": field, "direction": direction }] });
            GatherQueryBuilder::new(serde_json::from_value(definition).unwrap(), LIVE_STAGE_ID)
                .with_tenant(DEFAULT_TENANT_ID)
                .build(1, PAGE)
        };
        let by = |order: &str, predicate: &str| {
            format!("SELECT id FROM item WHERE {predicate} ORDER BY {order} LIMIT {PAGE}")
        };
        let mixed = json!(["content", "media", "form"]);
        let mut wrong = Vec::new();
        for (what, sql, bound) in [
            ("changed", gather(json!([]), "changed", "desc"), PAGE),
            ("created", gather(json!([]), "created", "desc"), PAGE),
            (
                "mixed by changed",
                gather(mixed.clone(), "changed", "desc"),
                PAGES,
            ),
            ("mixed by created", gather(mixed, "created", "desc"), PAGES),
            (
                "title",
                by(
                    "lower(title) COLLATE trovato_natural",
                    kind::listable_predicate(),
                ),
                PAGE,
            ),
            // As `config export` lists the items.
            (
                "created, on its own",
                by("created", kind::standalone_predicate()),
                PAGE,
            ),
            (
                "changed, content and media",
                by("changed", "kind IN (0, 5)"),
                PAGE,
            ),
            (
                "changed, on its own",
                format!(
                    "SELECT id FROM item WHERE {} ORDER BY changed DESC LIMIT {PAGE}",
                    kind::standalone_predicate()
                ),
                PAGE,
            ),
            // As `routes::sitemap_items` reads a chunk of 1,000.
            (
                "sitemap",
                format!(
                    "SELECT id, changed FROM item WHERE tenant_id = '{DEFAULT_TENANT_ID}' \
                     AND stage_id = '{LIVE_STAGE_ID}' AND status = 1 AND kind = 0 \
                     ORDER BY changed DESC, id DESC LIMIT 1001"
                ),
                1001,
            ),
        ] {
            let (read, plan) = rows_read(pool, &sql).await;
            println!("{what}: {read} rows of item\n{sql}\n{plan:#}");
            let bound = i64::from(bound) + others;
            if read > bound as f64 + 1.0 {
                wrong.push(format!("{what}: {read} rows for {bound}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    });
}
