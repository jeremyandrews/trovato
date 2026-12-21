#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The conversation inbox and thread read through indexes (B298d).
//!
//! Seeds 100,000 conversations of two members, 20 heavy users in 500 of them
//! each (10 messages per conversation, one elsewhere), then asks PostgreSQL
//! for the plan (`EXPLAIN (FORMAT JSON)`, no execution) of the two gathers'
//! SQL as the gather service builds it for a heavy user, and asserts that:
//!
//! - the inbox reads `group_relationship` through `idx_group_relationship_active_member`
//!   and never scans `group_relationship` or `item` in sequence;
//! - the thread reads `group_relationship` through
//!   `group_relationship_unique` (or `idx_group_relationship_group_kind_created`) and never scans either in
//!   sequence.
//!
//! The timed version, at a million conversations, is
//! `group_conversation_bench_test` (ignored by default). Requires Postgres and
//! Redis; it drops everything it seeds.

mod common;
mod conversation_seed;

use common::{run_test, shared_app};
use conversation_seed::{Seed, Shape, conversation_id};

/// Every `(node type, relation, index)` of a plan, depth first.
fn nodes(plan: &serde_json::Value, out: &mut Vec<(String, Option<String>, Option<String>)>) {
    if let Some(node_type) = plan["Node Type"].as_str() {
        out.push((
            node_type.to_string(),
            plan["Relation Name"].as_str().map(String::from),
            plan["Index Name"].as_str().map(String::from),
        ));
    }
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            nodes(child, out);
        }
    }
}

async fn plan_of(pool: &sqlx::PgPool, sql: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let json: serde_json::Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (FORMAT JSON) SELECT row_to_json(t) FROM ({sql}) t"
    )))
    .fetch_one(pool)
    .await
    .expect("explain");
    println!("{sql}\n{}", serde_json::to_string_pretty(&json).unwrap());
    let mut out = Vec::new();
    nodes(&json[0]["Plan"], &mut out);
    out
}

fn assert_no_seq_scan(label: &str, plan: &[(String, Option<String>, Option<String>)]) {
    for (node, relation, _) in plan {
        let relation = relation.as_deref().unwrap_or("");
        assert!(
            !(node.contains("Seq Scan")
                && (relation == "group_relationship" || relation == "item")),
            "{label}: {node} on {relation}: {plan:?}"
        );
    }
}

fn uses_index(plan: &[(String, Option<String>, Option<String>)], index: &str) -> bool {
    plan.iter().any(|(_, _, i)| i.as_deref() == Some(index))
}

#[test]
fn the_inbox_and_the_thread_read_through_indexes() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "conversation_seed:the_inbox_and_the_thread_read_through_indexes",
        );
        TURN.hold().await;
        let app = shared_app().await;
        let seed = Seed::write(
            app,
            Shape {
                users: 20_000,
                conversations: 100_000,
                heavy: 20,
                heavy_conversations: 500,
                heavy_messages: 10,
            },
        )
        .await;
        {
            let viewer = seed.viewer(1);
            let inbox = plan_of(&app.db, &seed.inbox_sql(app, &viewer, 0, 20).await).await;
            assert_no_seq_scan("inbox", &inbox);
            assert!(
                uses_index(&inbox, "idx_group_relationship_active_member"),
                "the inbox reads active memberships through their own index: {inbox:?}"
            );

            // The first conversation of heavy user 1 holds 10 messages.
            let thread = plan_of(
                &app.db,
                &seed
                    .thread_sql(app, &viewer, conversation_id(1), 0, 50)
                    .await,
            )
            .await;
            assert_no_seq_scan("thread", &thread);
            assert!(
                uses_index(&thread, "group_relationship_unique")
                    || uses_index(&thread, "idx_group_relationship_group_kind_created"),
                "the thread reads its group's content through the group index: {thread:?}"
            );
        }
    });
}
