#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plans of relationship gathers at a smaller scale (B379b).
//!
//! Seeds 100,000 items, 10,000 users, the same skew (10% of users write 80% of
//! the items) and the two viewer cohorts of
//! `docs/benchmarks/gather-relationships.md`, then asserts on
//! `EXPLAIN (FORMAT JSON)` of the follow feed (Q1) and the OR feed (Q3) built
//! by the gather engine: the composite `item (author_id, created DESC, id DESC)`
//! index and the follow table's unique index appear, and neither `item` nor a
//! follow table is read by a sequential scan. No timing. A migration or a
//! builder change that loses the index fails here.
//!
//! The seed lives in a schema this test creates and drops (`gather_relationship_seed`).
//! Requires Postgres + Redis (the shared `TestApp`, for the migrated database).

mod common;
#[path = "gather_relationship_seed/mod.rs"]
mod seed;

use common::{defer_cleanup, run_test, shared_app};
use seed::Scale;

fn scale() -> Scale {
    Scale {
        users: 10_000,
        items: 100_000,
        terms: 500,
        viewers: 50,
    }
}

/// Whether `index`, in `schema`, reads one author's published items in feed
/// order: keyed on `(author_id, created DESC, id DESC)`, partial on
/// `status = 1`.
async fn author_feed_order(pool: &sqlx::PgPool, schema: &str, index: &str) -> bool {
    let def: Option<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = $1 AND indexname = $2",
    )
    .bind(schema)
    .bind(index)
    .fetch_optional(pool)
    .await
    .unwrap();
    def.is_some_and(|def| {
        def.contains("(author_id, created DESC, id DESC)") && def.contains("(status = 1)")
    })
}

#[test]
fn relationship_gathers_keep_their_indexes() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "gather_relationship_seed:relationship_gathers_keep_their_indexes",
        );
        TURN.hold().await;
        let app = shared_app().await;
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        seed::register_tables();
        let schema = seed::unique_schema("bench_gr_plan");
        // Registered before the schema exists: a failed seed drops what it made.
        let admin = app.db.clone();
        let owned = schema.clone();
        defer_cleanup(move || async move {
            seed::drop_schema(&admin, &owned).await;
        });
        // A snapshot older than the seed's rows, open until they are vacuumed:
        // `VACUUM` marks no page all visible while it is, so a seed that needs
        // a quiet server fails here every time, not once in a while.
        let mut older = app.db.begin().await.unwrap();
        sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT 1")
            .execute(&mut *older)
            .await
            .unwrap();
        seed::seed(&app.db, &schema, scale()).await;
        older.rollback().await.unwrap();
        let pool = seed::scoped_pool(&url, &schema).await;

        // The content only index keeps the predicate every listing proves
        // from it; one partial on `status = 1` alone would not cover
        // `kind = 0`.
        let content: Option<String> = sqlx::query_scalar(
            "SELECT indexdef FROM pg_indexes WHERE schemaname = $1 \
             AND indexname = 'idx_item_author_content_published_created'",
        )
        .bind(&schema)
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert!(
            content
                .as_deref()
                .is_some_and(|def| def.contains("(author_id, created DESC, id DESC)")
                    && def.contains("(status = 1) AND (kind = 0)")),
            "idx_item_author_content_published_created: {content:?}"
        );

        for cohort in ["active", "sparse"] {
            let viewers = seed::viewers(&pool, cohort).await;
            assert_eq!(viewers.len(), 50, "{cohort} viewers");
            let follows: i64 = sqlx::query_scalar(
                "SELECT min(c) FROM (SELECT count(*) c FROM bench_follow f \
                 JOIN bench_viewer v ON v.id = f.follower_id WHERE v.cohort = $1 \
                 GROUP BY f.follower_id) q",
            )
            .bind(cohort)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(
                follows == seed::FOLLOWS,
                "{cohort} viewers follow exactly 500, got {follows}"
            );

            let viewer = viewers[0].id;
            for (name, sql) in seed::queries(viewer)
                .into_iter()
                .filter(|(name, _)| name.starts_with("Q1") || name.starts_with("Q3"))
            {
                let plan = seed::explain_json(&pool, &sql).await;
                let mut scans = Vec::new();
                seed::scans(&plan[0], &mut scans);
                println!("{cohort} {name}:\n{sql}\n{scans:#?}\n{plan:#}\n");
                for (kind, relation, _) in &scans {
                    let rel = relation.as_deref().unwrap_or("");
                    assert!(
                        !(kind == "Seq Scan" && (rel == "item" || rel.starts_with("bench_"))),
                        "{cohort} {name}: sequential scan on {rel}"
                    );
                }
                let uses = |index: &str| scans.iter().any(|(_, _, i)| i.as_deref() == Some(index));
                let required: &[&str] = if name.starts_with("Q1") {
                    // The keyed page: one probe per followed author of an
                    // index that reads that author's items already in feed
                    // order, never the walk of an index by date alone that
                    // EXISTS invites.
                    assert!(
                        !uses("idx_item_content_created")
                            && !uses("idx_item_listed_created")
                            && !uses("idx_item_no_profile_created"),
                        "{cohort} {name}: walks an index by date alone"
                    );
                    // Which such index is the planner's: two of the migrated
                    // ones have that key (`idx_item_listed_author_published`
                    // and its content only successor), every seeded item is
                    // in both, and the planner picks either on cost alone.
                    // Asserting one by name asserted that pick.
                    let mut by_author = Vec::new();
                    for (_, relation, index) in &scans {
                        if relation.as_deref() == Some("item")
                            && let Some(index) = index
                            && author_feed_order(&pool, &schema, index).await
                        {
                            by_author.push(index.clone());
                        }
                    }
                    assert!(
                        !by_author.is_empty(),
                        "{cohort} {name}: item is not read through an index on \
                         (author_id, created DESC, id DESC): {scans:?}"
                    );
                    // The content only index is the one a listing filtering
                    // `kind = 0` needs: with the older one out of reach, in a
                    // transaction on this test's own copy of `item` that is
                    // rolled back, the plan still probes per author, through
                    // it. A migration that loses it fails here whichever
                    // index the planner prefers above.
                    let mut tx = pool.begin().await.unwrap();
                    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                        "DROP INDEX {schema}.idx_item_listed_author_published"
                    )))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                    let row =
                        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("EXPLAIN (FORMAT JSON) {sql}")))
                            .fetch_one(&mut *tx)
                            .await
                            .unwrap();
                    tx.rollback().await.unwrap();
                    let alone: serde_json::Value = sqlx::Row::get(&row, 0);
                    let mut alone_scans = Vec::new();
                    seed::scans(&alone[0], &mut alone_scans);
                    assert!(
                        alone_scans.iter().any(|(_, relation, index)| {
                            relation.as_deref() == Some("item")
                                && index.as_deref()
                                    == Some("idx_item_author_content_published_created")
                        }),
                        "{cohort} {name}: without idx_item_listed_author_published, item \
                         is not read through idx_item_author_content_published_created: \
                         {alone_scans:?}"
                    );
                    &["bench_follow_key"]
                } else {
                    &[
                        "idx_item_content_created",
                        "bench_follow_key",
                        "bench_follow_term_key",
                        "bench_item_term_by_term",
                        "bench_mute_key",
                    ]
                };
                for index in required {
                    assert!(uses(index), "{cohort} {name}: {index} not in the plan");
                }
            }
        }

        // Leftover check: dropping the schema leaves nothing behind.
        seed::drop_schema(&app.db, &schema).await;
        assert!(
            !seed::schema_exists(&app.db, &schema).await,
            "schema left behind"
        );
        let tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relname LIKE 'bench\\_%' AND n.nspname = 'public'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(tables, 0, "bench tables left in public");
    });
}
