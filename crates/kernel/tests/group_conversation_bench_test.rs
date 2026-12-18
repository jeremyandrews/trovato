#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Private groups as message threads, at scale (B298d). Ignored by default;
//! run it on purpose against a quiet database:
//!
//! ```sh
//! cargo test -p trovato-kernel --test group_conversation_bench_test -- --ignored --nocapture
//! ```
//!
//! Seeds 200,000 users and 1,000,000 conversations of two members, 20 heavy
//! users each in 2,000 of them, 10 messages per heavy conversation and one
//! elsewhere, `last_activity` spread over a year, `ANALYZE`. Then, warm, 200
//! runs each, rotating over the heavy users:
//!
//! - inbox page 1 of 20: the SQL the gather runs (budget p95 30 ms), and the
//!   whole `GatherService` execute (budget p95 100 ms);
//! - thread page 1 of 50: the SQL (budget p95 20 ms);
//! - the access check of one message, the item page's path (budget p95 5 ms).
//!
//! It prints the SQL, the plans and the table docs/benchmarks/group-conversations.md
//! records, and fails when a budget is missed. Everything it seeds is removed.

mod common;
mod conversation_seed;

use std::collections::HashMap;
use std::time::Instant;

use common::{run_test, shared_app};
use conversation_seed::{Seed, Shape, conversation_id, message_id};
use trovato_kernel::gather::{
    DisplayFormat, PagerConfig, PagerStyle, QueryContext, QueryDefinition, QueryDisplay,
};
use trovato_kernel::group::conversation::inbox_query;
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;

const RUNS: usize = 200;
const WARMUP: usize = 20;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

/// p50, p95, max in milliseconds.
fn summary(label: &str, mut samples: Vec<f64>) -> (f64, f64, f64) {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let r = (
        percentile(&samples, 0.5),
        percentile(&samples, 0.95),
        *samples.last().unwrap(),
    );
    println!(
        "{label}: n={} p50={:.2}ms p95={:.2}ms max={:.2}ms",
        samples.len(),
        r.0,
        r.1,
        r.2
    );
    r
}

async fn explain(pool: &sqlx::PgPool, label: &str, sql: &str) {
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, BUFFERS, COSTS OFF) SELECT row_to_json(t) FROM ({sql}) t"
    )))
    .fetch_all(pool)
    .await
    .expect("explain");
    println!(
        "\n--- EXPLAIN (ANALYZE, BUFFERS) {label} ---\n{sql}\n\n{}\n",
        plan.join("\n")
    );
}

/// Time `sql` over `RUNS` runs after a warm up, cycling through `statements`.
async fn time_sql(pool: &sqlx::PgPool, label: &str, statements: &[String]) -> (f64, f64, f64) {
    let mut samples = Vec::with_capacity(RUNS);
    for i in 0..WARMUP + RUNS {
        let sql = format!(
            "SELECT row_to_json(t) FROM ({}) t",
            statements[i % statements.len()]
        );
        let started = Instant::now();
        let rows = sqlx::query_scalar::<_, serde_json::Value>(sqlx::AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .expect("query");
        let took = started.elapsed().as_secs_f64() * 1000.0;
        assert!(!rows.is_empty(), "{label} returned no rows");
        if i >= WARMUP {
            samples.push(took);
        }
    }
    summary(label, samples)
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

#[test]
#[ignore = "a benchmark: run with --ignored against a quiet database"]
fn a_million_conversations() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("conversation_seed:a_million_conversations");
        TURN.hold().await;
        let app = shared_app().await;
        let pool = app.db.clone();
        let version: String = sqlx::query_scalar("SELECT version()")
            .fetch_one(&pool)
            .await
            .unwrap();
        println!("{version}");
        let seeding = Instant::now();
        let shape = Shape {
            users: 200_000,
            conversations: 1_000_000,
            heavy: 20,
            heavy_conversations: 2_000,
            heavy_messages: 10,
        };
        let seed = Seed::write(app, shape).await;
        println!("seeded in {:.0}s", seeding.elapsed().as_secs_f64());
        for table in ["users", "item", "group_relationship", "group_stats"] {
            let rows: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            println!("{table}: {rows} rows");
        }

        // --- Inbox SQL, page 1 of 20, rotating over the heavy users.
        let mut inbox = Vec::new();
        for n in 1..=shape.heavy {
            inbox.push(seed.inbox_sql(app, &seed.viewer(n), 0, 20).await);
        }
        explain(&pool, "inbox page 1 of 20 (heavy user 1)", &inbox[0]).await;
        let inbox_sql = time_sql(&pool, "inbox SQL, page 1 of 20", &inbox).await;
        let scan = seed.inbox_sql(app, &seed.viewer(1), 0, 1000).await;
        explain(
            &pool,
            "inbox access scan, 1000 candidates (heavy user 1)",
            &scan,
        )
        .await;

        // --- Diagnostics, not budgeted: what the inbox costs when the plan is
        // not the one PostgreSQL picked, and with the order of work a gather
        // cannot ask for.
        let forced = time_sql_with(
            &pool,
            "diagnostic: inbox SQL, nested loops forced, no parallelism",
            &inbox,
            "SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; \
             SET LOCAL max_parallel_workers_per_gather = 0",
        )
        .await;
        let _ = forced;
        let mut top_first = Vec::new();
        for n in 1..=shape.heavy {
            top_first.push(format!(
                "SELECT item.* FROM (SELECT s.group_id, s.last_activity \
                 FROM group_relationship me JOIN group_stats s ON s.group_id = me.group_id \
                 WHERE me.kind = 'member' AND me.target_id = '{}' AND me.state = 'active' \
                 ORDER BY s.last_activity DESC, s.group_id DESC LIMIT 20) top \
                 JOIN item ON item.id = top.group_id \
                 WHERE item.status = 1 AND item.type = '{}' \
                 ORDER BY top.last_activity DESC, item.id DESC",
                conversation_seed::user_id(n),
                seed.conversation
            ));
        }
        explain(
            &pool,
            "diagnostic: the 20 newest memberships first, then their items (no group predicate)",
            &top_first[0],
        )
        .await;
        let _ = time_sql(
            &pool,
            "diagnostic: top 20 first, then items, no group predicate",
            &top_first,
        )
        .await;

        // --- The inbox through GatherService::execute_definition.
        let definition: QueryDefinition =
            serde_json::from_value(inbox_query(&seed.conversation)).unwrap();
        let mut samples = Vec::new();
        for i in 0..WARMUP + RUNS {
            let viewer = seed.viewer(i as i64 % shape.heavy + 1);
            let ctx = QueryContext {
                current_user_id: Some(viewer.id),
                viewer: Some(viewer),
                url_args: HashMap::new(),
                ..Default::default()
            };
            let started = Instant::now();
            let result = app
                .state
                .gather()
                .execute_definition(
                    &definition,
                    &display(20),
                    1,
                    HashMap::new(),
                    LIVE_STAGE_ID,
                    &ctx,
                )
                .await
                .expect("gather executes");
            let took = started.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(result.items.len(), 20, "a full inbox page");
            if i >= WARMUP {
                samples.push(took);
            }
        }
        let inbox_gather = summary("inbox through GatherService, page 1 of 20", samples);

        // --- Thread SQL, page 1 of 50, in the first conversation of each heavy user.
        let mut thread = Vec::new();
        for n in 1..=shape.heavy {
            let conversation = (n - 1) * shape.heavy_conversations + 1;
            thread.push(
                seed.thread_sql(app, &seed.viewer(n), conversation_id(conversation), 0, 50)
                    .await,
            );
        }
        explain(&pool, "thread page 1 of 50 (heavy user 1)", &thread[0]).await;
        let thread_sql = time_sql(&pool, "thread SQL, page 1 of 50", &thread).await;

        // --- The access check of one message, as the item page runs it.
        let mut messages = Vec::new();
        for n in 1..=shape.heavy {
            let conversation = (n - 1) * shape.heavy_conversations + 1;
            for j in 1..=shape.heavy_messages {
                let id = message_id(conversation, j);
                messages.push((
                    n,
                    Item::find_by_id(&pool, id).await.unwrap().expect("message"),
                ));
            }
        }
        let mut samples = Vec::new();
        for i in 0..WARMUP + RUNS {
            let (n, item) = &messages[i % messages.len()];
            let viewer = seed.viewer(*n);
            let started = Instant::now();
            let allowed = app
                .state
                .items()
                .check_access(item, "view", &viewer)
                .await
                .expect("check access");
            let took = started.elapsed().as_secs_f64() * 1000.0;
            assert!(allowed, "a member may view their message");
            if i >= WARMUP {
                samples.push(took);
            }
        }
        let access = summary("access check of one message", samples);

        let rows = [
            ("Inbox page 1 of 20, SQL", inbox_sql, 30.0),
            (
                "Inbox page 1 of 20, through GatherService",
                inbox_gather,
                100.0,
            ),
            ("Thread page 1 of 50, SQL", thread_sql, 20.0),
            ("Access check of one message", access, 5.0),
        ];
        println!(
            "\n| Measure | n | p50 | p95 | max | Budget p95 | Result |\n|---|---|---|---|---|---|---|"
        );
        let mut failed = Vec::new();
        for (label, (p50, p95, max), budget) in rows {
            let ok = p95 <= budget;
            println!(
                "| {label} | {RUNS} | {p50:.2} ms | {p95:.2} ms | {max:.2} ms | {budget:.0} ms | {} |",
                if ok { "pass" } else { "FAIL" }
            );
            if !ok {
                failed.push(format!(
                    "{label}: p95 {p95:.2} ms over {budget:.0} ms by {:.2} ms",
                    p95 - budget
                ));
            }
        }
        assert!(failed.is_empty(), "budgets missed: {failed:?}");
    });
}

/// [`time_sql`] with `settings` (`SET LOCAL ...;` statements) applied in the
/// transaction each run is in.
async fn time_sql_with(
    pool: &sqlx::PgPool,
    label: &str,
    statements: &[String],
    settings: &str,
) -> (f64, f64, f64) {
    let mut samples = Vec::with_capacity(RUNS);
    for i in 0..WARMUP + RUNS {
        let sql = format!(
            "SELECT row_to_json(t) FROM ({}) t",
            statements[i % statements.len()]
        );
        let mut tx = pool.begin().await.unwrap();
        for setting in settings.split(';') {
            sqlx::query(sqlx::AssertSqlSafe(setting.trim().to_string()))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let started = Instant::now();
        let rows = sqlx::query_scalar::<_, serde_json::Value>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&mut *tx)
            .await
            .expect("query");
        let took = started.elapsed().as_secs_f64() * 1000.0;
        tx.rollback().await.unwrap();
        assert!(!rows.is_empty(), "{label} returned no rows");
        if i >= WARMUP {
            samples.push(took);
        }
    }
    summary(label, samples)
}
