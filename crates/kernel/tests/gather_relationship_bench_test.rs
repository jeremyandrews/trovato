#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Relationship gathers at scale (B379b): a follow feed read at 1,000,000
//! items, 100,000 users and 500 follows per viewer, measured. Ignored by
//! default; run it on purpose against a quiet database:
//!
//! ```sh
//! cargo test -p trovato-kernel --test gather_relationship_bench_test -- --ignored --nocapture
//! ```
//!
//! It seeds a schema with `generate_series` (about ten minutes), then for two
//! viewer cohorts (active: follows mostly prolific authors; sparse: follows 500
//! authors with at most three items each) prints each query's SQL as the
//! gather engine builds it, its `EXPLAIN (ANALYZE, BUFFERS)`, and p50, p95 and
//! max over 200 warm runs across sampled viewers. It fails when a budget is
//! missed. `docs/benchmarks/gather-relationships.md` records a run.
//!
//! Set `GATHER_BENCH_ITEMS` (and `GATHER_BENCH_USERS`) to try a smaller set;
//! the budgets are for the default.

mod common;
#[path = "gather_relationship_seed/mod.rs"]
mod seed;

use std::time::Instant;

use common::{defer_cleanup, run_test, shared_app};
use seed::Scale;
use sqlx::{AssertSqlSafe, PgPool};

const RUNS: usize = 200;
/// Think time after each timed run. A viewer reads a feed, then something else;
/// back to back queries on a database container with a CPU quota (the pod's
/// PostgreSQL is throttled to about half a core) measure the throttle: every
/// fifth query stalls about 50 ms waiting for the next quota period, whatever
/// the query is. Set `GATHER_BENCH_PACE_MS=0` to see it.
fn pace_ms() -> u64 {
    std::env::var("GATHER_BENCH_PACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
}

async fn pace() {
    tokio::time::sleep(std::time::Duration::from_millis(pace_ms())).await;
}

/// (query, budget in ms) for the SQL timings.
const BUDGETS: [(&str, f64); 4] = [
    ("Q1 follow feed, page 1", 20.0),
    ("Q2 follow feed, page 10", 60.0),
    ("Q3 or feed, page 1", 50.0),
    ("Q4 count of Q1", 100.0),
];
const Q1_SERVICE_BUDGET: f64 = 100.0;

fn env_i64(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

/// (p50, p95, max) in ms.
fn stats(mut samples: Vec<f64>) -> (f64, f64, f64) {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (
        percentile(&samples, 0.5),
        percentile(&samples, 0.95),
        *samples.last().unwrap(),
    )
}

async fn explain_analyze(pool: &PgPool, sql: &str) -> String {
    let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, BUFFERS, COSTS OFF) {sql}"
    )))
    .fetch_all(pool)
    .await
    .unwrap();
    rows.join("\n")
}

#[test]
#[ignore = "seeds 1,000,000 items; run on purpose with --ignored --nocapture"]
fn relationship_gathers_meet_their_budgets() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "gather_relationship_seed:relationship_gathers_meet_their_budgets",
        );
        TURN.hold().await;
        let app = shared_app().await;
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        seed::register_tables();
        let schema = seed::unique_schema("bench_gr_big");
        let admin = app.db.clone();
        let owned = schema.clone();
        defer_cleanup(move || async move {
            seed::drop_schema(&admin, &owned).await;
        });
        let scale = Scale {
            users: env_i64("GATHER_BENCH_USERS", 100_000),
            items: env_i64("GATHER_BENCH_ITEMS", 1_000_000),
            terms: 5_000,
            viewers: 500,
        };
        let started = Instant::now();
        seed::seed(&app.db, &schema, scale).await;
        println!("seeded in {:.0}s", started.elapsed().as_secs_f64());
        let pool = seed::scoped_pool(&url, &schema).await;
        let version: String = sqlx::query_scalar("SHOW server_version")
            .fetch_one(&pool)
            .await
            .unwrap();
        println!("PostgreSQL {version}");

        let gather = seed::gather_service(pool.clone());
        let mut rows: Vec<(String, String, f64, f64, f64, f64)> = Vec::new();
        for cohort in ["active", "sparse"] {
            let viewers = seed::viewers(&pool, cohort).await;
            println!("\n===== cohort {cohort}: {} viewers =====", viewers.len());
            let first = viewers[0].id;
            for (name, sql) in seed::queries(first) {
                println!("\n--- {cohort} {name}: SQL ---\n{sql}");
                println!(
                    "\n--- {cohort} {name}: EXPLAIN (ANALYZE, BUFFERS) ---\n{}\n",
                    explain_analyze(&pool, &sql).await
                );
            }
            let budget_of = |name: &str| BUDGETS.iter().find(|(n, _)| *n == name).unwrap().1;
            for (qi, (name, _)) in seed::queries(first).iter().enumerate() {
                // Warm: two passes over the sampled viewers, untimed.
                for v in viewers.iter().take(RUNS).cycle().take(RUNS * 2) {
                    let sql = seed::queries(v.id).remove(qi).1;
                    sqlx::query(AssertSqlSafe(sql))
                        .fetch_all(&pool)
                        .await
                        .unwrap();
                }
                let mut samples = Vec::with_capacity(RUNS);
                for i in 0..RUNS {
                    let sql = seed::queries(viewers[i % viewers.len()].id).remove(qi).1;
                    let t = Instant::now();
                    sqlx::query(AssertSqlSafe(sql))
                        .fetch_all(&pool)
                        .await
                        .unwrap();
                    samples.push(t.elapsed().as_secs_f64() * 1000.0);
                    pace().await;
                }
                let (p50, p95, max) = stats(samples);
                println!("{cohort} {name}: p50={p50:.2}ms p95={p95:.2}ms max={max:.2}ms");
                rows.push((
                    cohort.to_string(),
                    name.to_string(),
                    p50,
                    p95,
                    max,
                    budget_of(name),
                ));
            }
            // Q1 through GatherService::execute_definition, access pass included.
            for v in viewers.iter().take(RUNS).cycle().take(RUNS * 2) {
                seed::execute_q1(&gather, v.id).await;
            }
            let mut samples = Vec::with_capacity(RUNS);
            let mut returned = 0;
            for i in 0..RUNS {
                let t = Instant::now();
                returned += seed::execute_q1(&gather, viewers[i % viewers.len()].id).await;
                samples.push(t.elapsed().as_secs_f64() * 1000.0);
                pace().await;
            }
            assert!(returned > 0, "{cohort}: the service returned no items");
            let (p50, p95, max) = stats(samples);
            println!(
                "{cohort} Q1 through GatherService: p50={p50:.2}ms p95={p95:.2}ms max={max:.2}ms"
            );
            rows.push((
                cohort.to_string(),
                "Q1 through GatherService".to_string(),
                p50,
                p95,
                max,
                Q1_SERVICE_BUDGET,
            ));
        }

        println!("\n| Cohort | Query | p50 ms | p95 ms | max ms | Budget p95 ms | Met |");
        println!("| --- | --- | ---: | ---: | ---: | ---: | --- |");
        let mut missed = Vec::new();
        for (cohort, name, p50, p95, max, budget) in &rows {
            let met = p95 <= budget;
            println!(
                "| {cohort} | {name} | {p50:.2} | {p95:.2} | {max:.2} | {budget:.0} | {} |",
                if met { "yes" } else { "NO" }
            );
            if !met {
                missed.push(format!("{cohort} {name}: p95 {p95:.2}ms over {budget}ms"));
            }
        }

        seed::drop_schema(&app.db, &schema).await;
        assert!(
            !seed::schema_exists(&app.db, &schema).await,
            "schema left behind"
        );
        assert!(missed.is_empty(), "budgets missed: {missed:?}");
    });
}
