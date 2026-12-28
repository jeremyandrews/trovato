#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B491: `db.batch`, up to 50 structured writes in one transaction.
//!
//! A WAT probe calls the real host function with the allowlist of a plugin
//! that owns four tables (`b491_ledger`, `b491_balance`, `b491_grant`, `b491_unique`) and
//! `lens_config`, a kernel table whose cache generation a write bumps.
//!
//! Requires Postgres and Redis.

mod common;

use std::sync::Arc;

use common::{TestApp, run_test};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use trovato_kernel::cache::generation::{self, CacheKind};
use trovato_kernel::host;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginInfo, PluginState};
use trovato_kernel::tap::{RequestState, UserContext};
use trovato_sdk::host_errors::{
    ERR_DB_BATCH_TOO_LARGE, ERR_DB_CONSTRAINT, ERR_DB_GUARD_UNMATCHED, ERR_PARAM_DESERIALIZE,
    ERR_TABLE_NOT_DECLARED,
};
use uuid::Uuid;
use wasmtime::{Engine, Linker, Module, Store};

const SETUP_LOCK: i64 = 0x_B491_0000_0001;

/// The probe: `db.batch(ops)` with the ops at 0 and the output buffer at 512 KiB.
fn batch_wat(ops: &str) -> String {
    let data = ops.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        r#"(module
  (import "trovato:kernel/db" "batch" (func $f (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 16)
  (data (i32.const 0) "{data}")
  (func (export "run") (result i32)
    (call $f (i32.const 0) (i32.const {}) (i32.const 524288) (i32.const 262144))))"#,
        ops.len()
    )
}

fn policy() -> DbPolicy {
    let manifest = "name = \"test_db_batch\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
         [capabilities]\nhost_interfaces = [\"db\"]\n\
         db_tables = [\"b491_ledger\", \"b491_balance\", \"b491_grant\", \"b491_unique\", \"lens_config\"]\n";
    let info = PluginInfo::parse_str(manifest, std::path::Path::new("test_db_batch.info.toml"))
        .expect("probe manifest parses");
    DbPolicy::derive(&info, std::path::Path::new("."))
}

/// What the probe returned: the host code, and the output when it wrote some.
struct Answer {
    code: i32,
    body: Value,
}

async fn batch(app: &TestApp, ops: &Value) -> Answer {
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, batch_wat(&ops.to_string())).expect("compile probe");
    let request = RequestState::new(UserContext::anonymous(), app.state.tap_services().clone());
    let state = PluginState::with_db_policy(
        request,
        "test_db_batch".to_string(),
        Arc::new(policy()),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("the probe instantiates against the kernel linker");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .unwrap();
    let code = run.call_async(&mut store, ()).await.expect("run completes");
    let body = if code > 0 {
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        let mut buf = vec![0u8; code as usize];
        memory.read(&store, 524288, &mut buf).unwrap();
        serde_json::from_slice(&buf).expect("the host wrote JSON")
    } else {
        Value::Null
    };
    Answer { code, body }
}

/// A run's own rows in the plugin's tables, removed when the test ends.
struct Run {
    id: String,
}

impl Run {
    async fn new(app: &TestApp) -> Self {
        let mut tx = app.db.begin().await.expect("begin table create");
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(SETUP_LOCK)
            .execute(&mut *tx)
            .await
            .expect("take table create lock");
        for ddl in [
            "CREATE TABLE IF NOT EXISTS b491_ledger \
             (id text PRIMARY KEY, run text NOT NULL, note text)",
            "CREATE TABLE IF NOT EXISTS b491_balance \
             (id text PRIMARY KEY, run text NOT NULL, refundable bigint NOT NULL, \
              provider_synced_at bigint NOT NULL DEFAULT 0)",
            "CREATE TABLE IF NOT EXISTS b491_grant (id text PRIMARY KEY, run text NOT NULL)",
            "CREATE TABLE IF NOT EXISTS b491_unique (id text PRIMARY KEY, run text NOT NULL, tag text, \
             UNIQUE (run, tag) DEFERRABLE INITIALLY DEFERRED)",
        ] {
            sqlx::query(ddl)
                .execute(&mut *tx)
                .await
                .expect("create table");
        }
        tx.commit().await.expect("commit table create");
        let id = Uuid::now_v7().simple().to_string();
        let (pool, run) = (app.db.clone(), id.clone());
        common::defer_cleanup(move || async move {
            for table in ["b491_ledger", "b491_balance", "b491_grant", "b491_unique"] {
                sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE run = $1")))
                    .bind(&run)
                    .execute(&pool)
                    .await
                    .ok();
            }
            sqlx::query("DELETE FROM lens_config WHERE item_type = $1")
                .bind(format!("b491_{run}"))
                .execute(&pool)
                .await
                .ok();
        });
        Self { id }
    }

    fn key(&self, name: &str) -> String {
        format!("{}-{name}", self.id)
    }

    fn ledger(&self, name: &str) -> Value {
        json!({"op": "insert", "table": "b491_ledger",
               "data": {"id": self.key(name), "run": self.id}})
    }

    async fn seed_balance(&self, app: &TestApp, refundable: i64, synced_at: i64) {
        sqlx::query(
            "INSERT INTO b491_balance (id, run, refundable, provider_synced_at) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (id) DO UPDATE SET refundable = $3, provider_synced_at = $4",
        )
        .bind(self.key("bal"))
        .bind(&self.id)
        .bind(refundable)
        .bind(synced_at)
        .execute(&app.db)
        .await
        .expect("seed balance");
    }

    /// Reserve `amount` from the balance only if that much is left, and record it.
    fn reserve(&self, name: &str, amount: i64) -> Value {
        json!([
            {"op": "update", "table": "b491_balance", "add": {"refundable": -amount}, "guard": true,
             "where": [{"field": "id", "op": "=", "value": self.key("bal")},
                       {"field": "refundable", "op": ">=", "value": amount}]},
            self.ledger(name),
        ])
    }

    async fn count(&self, app: &TestApp, table: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE run = $1"
        )))
        .bind(&self.id)
        .fetch_one(&app.db)
        .await
        .expect("count rows")
    }

    async fn refundable(&self, app: &TestApp) -> i64 {
        sqlx::query_scalar("SELECT refundable FROM b491_balance WHERE id = $1")
            .bind(self.key("bal"))
            .fetch_one(&app.db)
            .await
            .expect("read balance")
    }
}

#[test]
fn inserts_on_two_tables_commit_together() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        let ops = json!([
            run.ledger("a"),
            run.ledger("b"),
            {"op": "insert", "table": "b491_grant", "data": {"id": run.key("g"), "run": run.id}},
        ]);
        let answer = batch(app, &ops).await;
        assert!(answer.code > 0, "batch refused with {}", answer.code);
        let results = answer.body.as_array().expect("one entry per op");
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["id"], run.key("a"));
        assert_eq!(run.count(app, "b491_ledger").await, 2);
        assert_eq!(run.count(app, "b491_grant").await, 1);
    });
}

#[test]
fn a_unique_violation_leaves_earlier_ops_unwritten() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        let ops = json!([run.ledger("a"), run.ledger("b"), run.ledger("a")]);
        assert_eq!(batch(app, &ops).await.code, ERR_DB_CONSTRAINT);
        assert_eq!(run.count(app, "b491_ledger").await, 0);
    });
}

#[test]
fn a_guarded_add_aborts_the_batch_when_the_balance_is_short() {
    run_test(async {
        let app = common::shared_app().await;
        for (balance, aborts, left, ledger_rows) in [(300, true, 300, 0), (800, false, 300, 1)] {
            let run = Run::new(app).await;
            run.seed_balance(app, balance, 0).await;
            let answer = batch(app, &run.reserve("refund", 500)).await;
            if aborts {
                assert_eq!(answer.code, ERR_DB_GUARD_UNMATCHED);
            } else {
                assert_eq!(
                    answer.body,
                    json!([{"rows": 1}, {"id": run.key("refund"), "run": run.id, "note": null}])
                );
            }
            assert_eq!(run.refundable(app).await, left, "balance {balance}");
            assert_eq!(
                run.count(app, "b491_ledger").await,
                ledger_rows,
                "balance {balance}"
            );
        }
    });
}

#[test]
fn two_reservations_started_together_let_exactly_one_through() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        for round in 0..50 {
            run.seed_balance(app, 1000, 0).await;
            sqlx::query("DELETE FROM b491_ledger WHERE run = $1")
                .bind(&run.id)
                .execute(&app.db)
                .await
                .expect("clear ledger");
            let (first, second) = (
                run.reserve(&format!("a{round}"), 600),
                run.reserve(&format!("b{round}"), 600),
            );
            let (a, b) = tokio::join!(batch(app, &first), batch(app, &second));
            let mut codes = [a.code.min(0), b.code.min(0)];
            codes.sort();
            assert_eq!(codes, [ERR_DB_GUARD_UNMATCHED, 0], "round {round}");
            assert_eq!(run.refundable(app).await, 400, "round {round}");
            assert_eq!(run.count(app, "b491_ledger").await, 1, "round {round}");
        }
    });
}

#[test]
fn a_stale_snapshot_drops_the_grant_written_with_it() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        run.seed_balance(app, 100, 10).await;
        let ops = json!([
            {"op": "update", "table": "b491_balance", "set": {"refundable": 0}, "guard": true,
             "where": [{"field": "id", "op": "=", "value": run.key("bal")},
                       {"field": "provider_synced_at", "op": "<", "value": 5}]},
            {"op": "insert", "table": "b491_grant", "data": {"id": run.key("g"), "run": run.id}},
        ]);
        assert_eq!(batch(app, &ops).await.code, ERR_DB_GUARD_UNMATCHED);
        assert_eq!(run.count(app, "b491_grant").await, 0);
        assert_eq!(run.refundable(app).await, 100);
    });
}

#[test]
fn a_refused_batch_writes_nothing() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        let fifty_one: Vec<Value> = (0..51).map(|i| run.ledger(&format!("n{i}"))).collect();
        let cases: [(&str, Value, i32); 6] = [
            (
                "table outside the allowlist",
                json!({"op": "insert", "table": "b491_other", "data": {"a": 1}}),
                ERR_TABLE_NOT_DECLARED,
            ),
            (
                "protected table",
                json!({"op": "delete", "table": "users", "where": {"name": "x"}}),
                ERR_TABLE_NOT_DECLARED,
            ),
            (
                "update with neither set nor add",
                json!({"op": "update", "table": "b491_balance", "where": {"id": "x"}}),
                ERR_PARAM_DESERIALIZE,
            ),
            (
                "unknown op",
                json!({"op": "truncate", "table": "b491_ledger"}),
                ERR_PARAM_DESERIALIZE,
            ),
            (
                "add that is not an integer",
                json!({"op": "update", "table": "b491_balance", "add": {"refundable": 1.5}, "where": {"id": "x"}}),
                ERR_PARAM_DESERIALIZE,
            ),
            (
                "empty where",
                json!({"op": "delete", "table": "b491_ledger", "where": {}}),
                ERR_PARAM_DESERIALIZE,
            ),
        ];
        for (name, bad, code) in cases {
            let ops = json!([run.ledger("first"), bad]);
            assert_eq!(batch(app, &ops).await.code, code, "{name}");
        }
        assert_eq!(
            batch(app, &json!(fifty_one)).await.code,
            ERR_DB_BATCH_TOO_LARGE,
            "51 ops"
        );
        assert_eq!(
            batch(app, &json!([])).await.code,
            ERR_PARAM_DESERIALIZE,
            "no ops"
        );
        assert_eq!(run.count(app, "b491_ledger").await, 0);
    });
}

#[test]
fn cache_generations_bump_once_after_a_commit_and_not_after_a_rollback() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("cache_generation:lenses");
        TURN.hold().await;
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        let lens = |name: &str| {
            json!({"op": "insert", "table": "lens_config",
                   "data": {"item_type": format!("b491_{}", run.id), "lens": name, "changed": 0}})
        };
        let read = || async {
            generation::current(app.state.redis(), CacheKind::Lenses)
                .await
                .unwrap_or(0)
        };
        // The bump runs on a spawned task, so wait for it rather than guess.
        let wait_for = |want: i64| async move {
            for _ in 0..100 {
                if read().await >= want {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            panic!("the generation never reached {want}");
        };

        let before = read().await;
        let rolled_back = json!([lens("a"), run.ledger("x"), run.ledger("x")]);
        assert_eq!(batch(app, &rolled_back).await.code, ERR_DB_CONSTRAINT);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(read().await, before, "a rolled back batch bumps nothing");

        let committed = json!([lens("a"), lens("b")]);
        assert!(batch(app, &committed).await.code > 0);
        wait_for(before + 1).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(read().await, before + 1, "one bump for two writes");
    });
}

#[test]
fn a_deferred_constraint_failing_at_commit_answers_the_constraint_code() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        let row = |name: &str| {
            json!({"op": "insert", "table": "b491_unique",
                   "data": {"id": run.key(name), "run": run.id, "tag": "same"}})
        };
        let answer = batch(app, &json!([run.ledger("a"), row("1"), row("2")])).await;
        assert_eq!(answer.code, ERR_DB_CONSTRAINT);
        assert_eq!(run.count(app, "b491_ledger").await, 0);
        assert_eq!(run.count(app, "b491_unique").await, 0);
    });
}

#[test]
fn an_answer_too_large_for_the_buffer_rolls_the_batch_back() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        let wide = json!({"op": "insert", "table": "b491_ledger",
            "data": {"id": run.key("wide"), "run": run.id, "note": "x".repeat(300_000)}});
        assert_eq!(
            batch(app, &json!([wide])).await.code,
            ERR_DB_BATCH_TOO_LARGE
        );
        assert_eq!(run.count(app, "b491_ledger").await, 0);
    });
}

#[test]
fn upsert_delete_and_set_with_add_answer_and_a_guarded_delete_that_matches_nothing_aborts() {
    run_test(async {
        let app = common::shared_app().await;
        let run = Run::new(app).await;
        run.seed_balance(app, 100, 0).await;
        let note = |text: &str| {
            json!({"op": "upsert", "table": "b491_ledger", "conflict": {"target": ["id"]},
                   "data": {"id": run.key("u"), "run": run.id, "note": text}})
        };
        let ops = json!([
            note("one"),
            note("two"),
            {"op": "update", "table": "b491_balance", "set": {"provider_synced_at": 7},
             "add": {"refundable": 5}, "where": {"id": run.key("bal")}},
            {"op": "delete", "table": "b491_ledger", "where": {"id": run.key("none")}},
        ]);
        let answer = batch(app, &ops).await;
        assert_eq!(answer.body[0]["note"], "one");
        assert_eq!(answer.body[1]["note"], "two");
        assert_eq!(answer.body[2], json!({"rows": 1}));
        assert_eq!(answer.body[3], json!({"rows": 0}));
        assert_eq!(run.refundable(app).await, 105);

        let ops = json!([
            note("three"),
            {"op": "delete", "table": "b491_ledger", "guard": true, "where": {"id": run.key("none")}},
        ]);
        assert_eq!(batch(app, &ops).await.code, ERR_DB_GUARD_UNMATCHED);
        let kept: String = sqlx::query_scalar("SELECT note FROM b491_ledger WHERE id = $1")
            .bind(run.key("u"))
            .fetch_one(&app.db)
            .await
            .expect("read ledger");
        assert_eq!(kept, "two");
    });
}
