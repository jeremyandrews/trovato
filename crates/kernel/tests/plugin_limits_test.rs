#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B365: a plugin's `db` calls are held to a number of rows, a number of bytes
//! and a wait for a lock.
//!
//! A WAT probe calls the real host functions, on tables each test makes and
//! drops, over a pool of one connection of its own: what a refused call leaves
//! on that connection is what the next plugin would get.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::db_probe::call_within;
use common::{run_test, shared_app};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool};
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginInfo};
use trovato_kernel::tap::RequestServices;
use trovato_sdk::host_errors::{ERR_DB_RESULT_TOO_LARGE, ERR_SQL_FAILED};
use uuid::Uuid;

const TOO_LARGE: i64 = ERR_DB_RESULT_TOO_LARGE as i64;
const FAILED: i64 = ERR_SQL_FAILED as i64;

/// The policy of the plugin `name`, with raw SQL whose one table is `table`.
fn policy(name: &str, table: &str) -> DbPolicy {
    let manifest = format!(
        "name = \"{name}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n[capabilities]\n\
         host_interfaces = [\"db\"]\nraw_sql = true\ndb_tables = [\"{table}\"]\n"
    );
    let info = PluginInfo::parse_str(&manifest, Path::new(&format!("{name}.info.toml")))
        .expect("the manifest parses");
    DbPolicy::derive(&info, Path::new("/nonexistent"))
}

/// One test's plugin: a table only it uses, dropped when the test ends, and a
/// pool of one connection.
struct Plugin {
    policy: DbPolicy,
    pool: PgPool,
    table: String,
    limits: ResourceLimits,
}

impl Plugin {
    async fn new(limits: ResourceLimits) -> Self {
        let app = shared_app().await;
        let table = format!("b365l_{}", Uuid::now_v7().simple());
        sqlx::query(AssertSqlSafe(format!(
            "CREATE TABLE {table} (id int PRIMARY KEY, body text, \
             late int UNIQUE DEFERRABLE INITIALLY DEFERRED)"
        )))
        .execute(&app.db)
        .await
        .expect("create the plugin's table");
        let (db, dropped) = (app.db.clone(), table.clone());
        common::defer_cleanup(move || async move {
            sqlx::query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {dropped}")))
                .execute(&db)
                .await
                .ok();
        });
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*app.db.connect_options()).clone())
            .await
            .expect("a pool of one");
        Self {
            policy: policy("b365_limits", &table),
            pool,
            table,
            limits,
        }
    }

    async fn call(&self, func: &str, args: &[&str], out: bool) -> (i64, String) {
        let services =
            RequestServices::for_background(self.pool.clone(), None, None, reqwest::Client::new());
        call_within(&self.policy, self.limits, services, func, args, out).await
    }

    /// `query-raw`: the code, and the rows when it answered them.
    async fn query(&self, sql: &str) -> (i64, Value) {
        rows(self.call("query-raw", &[sql, "[]"], true).await)
    }

    async fn select(&self, query: Value) -> (i64, Value) {
        rows(self.call("select", &[&query.to_string()], true).await)
    }

    async fn execute(&self, sql: &str) -> i64 {
        self.call("execute-raw", &[sql, "[]"], false).await.0
    }

    async fn fill(&self, rows: i32) {
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (id) SELECT generate_series(1, $1)",
            self.table
        )))
        .bind(rows)
        .execute(&self.pool)
        .await
        .expect("fill the table");
    }

    async fn stored(&self) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM {}",
            self.table
        )))
        .fetch_one(&self.pool)
        .await
        .expect("count the table")
    }
}

/// The answer as JSON, null for a refusal.
fn rows((code, body): (i64, String)) -> (i64, Value) {
    let body = if code > 0 {
        serde_json::from_str(&body).expect("the whole answer was written")
    } else {
        Value::Null
    };
    (code, body)
}

fn count(answer: &(i64, Value)) -> usize {
    answer
        .1
        .as_array()
        .unwrap_or_else(|| panic!("no rows: {}", answer.0))
        .len()
}

fn within(rows: u64, bytes: u64) -> ResourceLimits {
    ResourceLimits {
        query_max_rows: rows,
        query_max_bytes: bytes,
        ..ResourceLimits::default()
    }
}

const MIB: u64 = 1024 * 1024;

#[test]
fn a_structured_select_past_the_row_limit_is_refused_never_cut_short() {
    run_test(async {
        // The shipped limit, on its edge.
        let plugin = Plugin::new(ResourceLimits::default()).await;
        let all = json!({"table": plugin.table, "columns": ["id"]});
        plugin.fill(10_000).await;
        assert_eq!(count(&plugin.select(all.clone()).await), 10_000);
        let mut asked = all.clone();
        asked["limit"] = json!(20_000);
        assert_eq!(count(&plugin.select(asked.clone()).await), 10_000);

        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (id) VALUES (10001)",
            plugin.table
        )))
        .execute(&plugin.pool)
        .await
        .unwrap();
        assert_eq!(plugin.select(all.clone()).await.0, TOO_LARGE, "no limit");
        assert_eq!(plugin.select(asked).await.0, TOO_LARGE, "a larger limit");
        let mut page = all;
        page["limit"] = json!(10_000);
        assert_eq!(count(&plugin.select(page.clone()).await), 10_000);
        page["limit"] = json!(10_001);
        assert_eq!(plugin.select(page).await.0, TOO_LARGE, "one more than it");
    });
}

#[test]
fn raw_sql_past_the_row_limit_is_refused() {
    run_test(async {
        let plugin = Plugin::new(ResourceLimits::default()).await;
        let series = |n: i32| format!("SELECT n FROM generate_series(1, {n}) AS n");
        assert_eq!(count(&plugin.query(&series(10_000)).await), 10_000);
        assert_eq!(plugin.query(&series(10_001)).await.0, TOO_LARGE);
    });
}

/// The rows after the limit are not read: the statement would fail at its last
/// row, and is refused for its size instead.
#[test]
fn reading_stops_at_the_limit() {
    run_test(async {
        let plugin = Plugin::new(within(100, 16 * MIB)).await;
        let sql = "SELECT 1 / (1000000 - n) AS q, repeat('x', 200) AS pad \
                   FROM generate_series(1, 1000000) AS n";
        assert_eq!(plugin.query(sql).await.0, TOO_LARGE);
    });
}

#[test]
fn an_answer_past_the_byte_limit_is_refused() {
    run_test(async {
        // One value over the shipped limit, and many small ones.
        let shipped = Plugin::new(ResourceLimits::default()).await;
        assert_eq!(
            shipped
                .query("SELECT repeat('x', 17000000) AS body")
                .await
                .0,
            TOO_LARGE
        );
        assert_eq!(
            shipped
                .query("SELECT repeat('x', 10000) AS body FROM generate_series(1, 5000) AS n")
                .await
                .0,
            TOO_LARGE
        );

        let small = Plugin::new(within(10_000, 1000)).await;
        // `[{"b":"..."}]` is 10 bytes round the text.
        let text = |n: usize| format!("SELECT repeat('x', {n}) AS b");
        assert_eq!(small.query(&text(990)).await.0, 1000, "exactly the limit");
        assert_eq!(small.query(&text(991)).await.0, TOO_LARGE, "one byte more");
        // What the plugin would be sent counts, column names included.
        assert_eq!(
            small
                .query(
                    "SELECT NULL AS a_long_column_name_that_carries_no_value \
                     FROM generate_series(1, 100) AS n"
                )
                .await
                .0,
            TOO_LARGE
        );
        // So does what the database sent for a value the plugin sees as null.
        assert_eq!(
            small
                .query("SELECT array_agg(n) AS a FROM generate_series(1, 1000) AS n")
                .await
                .0,
            TOO_LARGE
        );
        // An escaped text is longer than the text itself.
        assert_eq!(
            small.query("SELECT repeat(chr(1), 200) AS b").await.0,
            TOO_LARGE
        );
    });
}

/// `RETURNING` is held to the same limits on every write that has one, and a
/// refused write leaves nothing behind.
#[test]
fn a_write_that_returns_too_much_is_rolled_back() {
    run_test(async {
        let plugin = Plugin::new(within(10, 2000)).await;
        let table = &plugin.table;
        let insert = |n: i32, returning: &str| {
            format!(
                "INSERT INTO {table} (id) SELECT n FROM generate_series(1, {n}) AS n {returning}"
            )
        };
        assert_eq!(plugin.execute(&insert(11, "RETURNING id")).await, TOO_LARGE);
        assert_eq!(plugin.stored().await, 0);
        assert_eq!(plugin.execute(&insert(10, "RETURNING id")).await, 10);
        assert_eq!(
            plugin
                .execute(&format!(
                    "UPDATE {table} SET body = repeat('x', 500) RETURNING body"
                ))
                .await,
            TOO_LARGE
        );
        // Nothing is read back, so nothing is counted.
        let filled = format!("UPDATE {table} SET body = repeat('x', 500)");
        assert_eq!(plugin.execute(&filled).await, 10);
        assert_eq!(plugin.execute(&format!("DELETE FROM {table}")).await, 10);
        assert_eq!(plugin.execute(&insert(50, "")).await, 50);
        assert_eq!(plugin.execute(&format!("DELETE FROM {table}")).await, 50);

        let big = "x".repeat(2000);
        let row = json!({"id": 1, "body": big}).to_string();
        let fits = json!({"id": 1, "body": "small"}).to_string();
        let target = json!({"target": ["id"]}).to_string();
        for (func, args) in [
            ("insert", vec![table.as_str(), row.as_str()]),
            (
                "upsert",
                vec![table.as_str(), row.as_str(), target.as_str()],
            ),
        ] {
            assert_eq!(plugin.call(func, &args, true).await.0, TOO_LARGE, "{func}");
            assert_eq!(plugin.stored().await, 0, "{func}");
        }
        assert!(
            plugin
                .call("upsert", &[table, &fits, &target], true)
                .await
                .0
                > 0
        );
        assert_eq!(plugin.stored().await, 1);
    });
}

#[test]
fn a_batch_that_returns_too_much_is_rolled_back() {
    run_test(async {
        let plugin = Plugin::new(within(10, 2000)).await;
        let insert = |id: i32, size: usize| {
            json!({"op": "insert", "table": plugin.table,
                   "data": {"id": id, "body": "x".repeat(size)}})
        };
        // One statement past the limit, and three that pass it together.
        for ops in [
            json!([insert(1, 10), insert(2, 2000)]),
            json!([insert(1, 900), insert(2, 900), insert(3, 900)]),
        ] {
            let code = plugin.call("batch", &[&ops.to_string()], true).await.0;
            assert_eq!(code, TOO_LARGE);
            assert_eq!(plugin.stored().await, 0);
        }
        let ops = json!([insert(1, 900), insert(2, 900)]).to_string();
        assert!(plugin.call("batch", &[&ops], true).await.0 > 0);
        assert_eq!(plugin.stored().await, 2);
    });
}

/// A refused call hands back neither a connection with rows still to read nor
/// one that keeps the plugin's settings, and the server stops the statement.
#[test]
fn a_refused_call_leaves_the_pool_as_it_was() {
    run_test(async {
        let plugin = Plugin::new(within(10, 16 * MIB)).await;
        let settings = || async {
            sqlx::query_as::<_, (String, String, String)>(
                "SELECT current_setting('lock_timeout'), current_setting('statement_timeout'), \
                 current_setting('transaction_read_only')",
            )
            .fetch_one(&plugin.pool)
            .await
            .unwrap()
        };
        let before = settings().await;
        let marker = plugin.table.clone();
        // About 20 GB, were it all read.
        let huge =
            format!("SELECT repeat('x', 1000) AS {marker} FROM generate_series(1, 20000000) AS n");
        let started = Instant::now();
        assert_eq!(plugin.query(&huge).await.0, TOO_LARGE);
        assert_eq!(settings().await, before);
        assert_eq!(count(&plugin.query("SELECT 1 AS n").await), 1);
        assert_eq!(settings().await, before);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the rest was not read: {:?}",
            started.elapsed()
        );
        let app = shared_app().await;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut watch = trovato_test_utils::login_role::activity_watcher(&app.db).await;
        loop {
            let running: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE strpos(query, $1) > 0 AND pid <> pg_backend_pid() AND state <> 'idle'",
            )
            .bind(&marker)
            .fetch_one(&mut watch)
            .await
            .unwrap();
            if running == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "the server is still sending");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}

/// Every call that can wait for a lock gives up at the lock timeout, long
/// before the 5 seconds a statement has.
#[test]
fn every_call_gives_up_waiting_for_a_lock() {
    run_test(async {
        let app = shared_app().await;
        let plugin = Plugin::new(ResourceLimits {
            query_lock_timeout_ms: 200,
            ..ResourceLimits::default()
        })
        .await;
        plugin.fill(1).await;
        let table = plugin.table.as_str();
        let item = Uuid::now_v7();

        let mut holder = app.db.begin().await.unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
        )))
        .execute(&mut *holder)
        .await
        .unwrap();
        sqlx::query("INSERT INTO search_index_queue (item_id, op, reason) VALUES ($1, 1, 'b365')")
            .bind(item)
            .execute(&mut *holder)
            .await
            .unwrap();

        let row = json!({"id": 2}).to_string();
        let set = json!({"body": "x"}).to_string();
        let one = json!({"id": 1}).to_string();
        let many = json!([{"id": 2}]).to_string();
        let target = json!({"target": ["id"]}).to_string();
        let select = json!({"table": table}).to_string();
        let read = format!("SELECT id FROM {table}");
        let write = format!("DELETE FROM {table}");
        let ops = json!([{"op": "delete", "table": table, "where": {"id": 1}}]).to_string();
        let ids = json!([item]).to_string();
        for (func, args, out) in [
            ("select", vec![select.as_str()], true),
            ("query-raw", vec![read.as_str(), "[]"], true),
            ("execute-raw", vec![write.as_str(), "[]"], false),
            ("insert", vec![table, row.as_str()], true),
            ("update", vec![table, set.as_str(), one.as_str()], false),
            ("delete", vec![table, one.as_str()], false),
            ("upsert", vec![table, row.as_str(), target.as_str()], true),
            ("insert-many", vec![table, many.as_str()], false),
            ("batch", vec![ops.as_str()], true),
            ("search-index-enqueue", vec![ids.as_str()], false),
        ] {
            let started = Instant::now();
            let call = plugin.call(func, &args, out);
            let (code, _) = tokio::time::timeout(Duration::from_secs(20), call)
                .await
                .unwrap_or_else(|_| panic!("{func} waited for the lock without end"));
            assert_eq!(code, FAILED, "{func}");
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "{func} waited {:?}",
                started.elapsed()
            );
        }
        holder.rollback().await.unwrap();

        // The wait was the calls' own: the connection has none.
        let left: String = sqlx::query_scalar("SELECT current_setting('lock_timeout')")
            .fetch_one(&plugin.pool)
            .await
            .unwrap();
        let usual: String = sqlx::query_scalar("SELECT current_setting('lock_timeout')")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, usual);
        assert_eq!(plugin.execute(&write).await, 1);
    });
}

/// A check deferred to the commit is part of the write: one that fails there
/// is an error, not rows that were never stored. A lock timeout can end a
/// commit the same way.
#[test]
fn a_write_whose_commit_fails_is_an_error() {
    run_test(async {
        let plugin = Plugin::new(ResourceLimits::default()).await;
        let table = plugin.table.as_str();
        assert_eq!(
            plugin
                .execute(&format!("INSERT INTO {table} (id, late) VALUES (1, 1)"))
                .await,
            1
        );
        let again = json!({"id": 2, "late": 1}).to_string();
        assert_eq!(
            plugin.call("insert", &[table, &again], true).await.0,
            FAILED
        );
        assert_eq!(
            plugin
                .execute(&format!("INSERT INTO {table} (id, late) VALUES (3, 1)"))
                .await,
            FAILED
        );
        assert_eq!(plugin.stored().await, 1);
    });
}

/// A long JSON value reaches the plugin whole and as it was written: taking it
/// apart would hold many times its size.
#[test]
fn a_long_json_value_is_handed_over_as_written() {
    run_test(async {
        let plugin = Plugin::new(ResourceLimits::default()).await;
        let long = |ty: &str| {
            format!("SELECT ('[' || repeat('{{\"a\":  1.50}},', 10000) || '0]')::{ty} AS j, 7 AS n")
        };
        let mut expected = vec![json!({"a": 1.5}); 10_000];
        expected.push(json!(0));
        for ty in ["json", "jsonb"] {
            let answer = plugin.query(&long(ty)).await;
            assert!(answer.0 > 0, "{ty}: {}", answer.0);
            assert_eq!(answer.1, json!([{"j": expected.clone(), "n": 7}]), "{ty}");
        }
        let (_, body) = plugin.call("query-raw", &[&long("json"), "[]"], true).await;
        assert!(body.contains("{\"a\":  1.50}"), "{}", &body[..80]);
        // A short one, and a name given twice, are as ever.
        assert_eq!(
            plugin
                .query("SELECT '{\"a\":  [1, null]}'::json AS j, 1 AS n, 2 AS n")
                .await
                .1,
            json!([{"j": {"a": [1, null]}, "n": 2}])
        );
    });
}

/// What a trigger of the plugin's sets neither stays on the connection nor
/// lifts the limits of the batch's later ops.
#[test]
fn a_trigger_that_changes_settings_changes_them_for_nobody_else() {
    run_test(async {
        let app = shared_app().await;
        let plugin = Plugin::new(ResourceLimits {
            query_lock_timeout_ms: 200,
            ..ResourceLimits::default()
        })
        .await;
        let table = plugin.table.as_str();
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE FUNCTION {table}_f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               PERFORM set_config('lock_timeout', '0', false); \
               PERFORM set_config('statement_timeout', '0', false); \
               PERFORM set_config('work_mem', '1234kB', false); \
               RETURN NEW; END $$; \
             CREATE TRIGGER t BEFORE INSERT ON {table} FOR EACH ROW EXECUTE FUNCTION {table}_f()"
        )))
        .execute(&app.db)
        .await
        .unwrap();
        let (db, function) = (app.db.clone(), format!("{table}_f"));
        common::defer_cleanup(move || async move {
            sqlx::query(AssertSqlSafe(format!(
                "DROP FUNCTION IF EXISTS {function} CASCADE"
            )))
            .execute(&db)
            .await
            .ok();
        });
        let settings = || async {
            sqlx::query_as::<_, (String, String, String)>(
                "SELECT current_setting('lock_timeout'), current_setting('statement_timeout'), \
                 current_setting('work_mem')",
            )
            .fetch_one(&plugin.pool)
            .await
            .unwrap()
        };
        let before = settings().await;
        let insert = format!("INSERT INTO {table} (id) VALUES (1)");
        assert_eq!(plugin.execute(&insert).await, 1);
        assert_eq!(settings().await, before);

        let mut holder = app.db.begin().await.unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE id = 1 FOR UPDATE"
        )))
        .execute(&mut *holder)
        .await
        .unwrap();
        let ops = json!([
            {"op": "insert", "table": table, "data": {"id": 2}},
            {"op": "delete", "table": table, "where": {"id": 1}},
        ])
        .to_string();
        let started = Instant::now();
        assert_eq!(plugin.call("batch", &[&ops], true).await.0, FAILED);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the second op waited {:?}",
            started.elapsed()
        );
        holder.rollback().await.unwrap();
        assert_eq!(settings().await, before);
        assert_eq!(plugin.stored().await, 1);
    });
}

/// A candidate pool the operator made larger than the row limit is answered in
/// full: the kernel wrote that statement and bounds it itself.
#[test]
fn a_similarity_search_may_return_what_it_asked_for() {
    run_test(async {
        let app = shared_app().await;
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipping the similarity search test");
            return;
        }
        let mut plugin = Plugin::new(within(2, 16 * MIB)).await;
        let table = plugin.table.clone();
        plugin.policy = policy("trovato_semantic", &table);
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER TABLE {table} ADD item_id uuid, ADD model text, ADD embedding vector(2), \
             ADD tenant_id uuid; \
             INSERT INTO {table} (id, item_id, model, embedding) \
             SELECT n, gen_random_uuid(), 'm', '[1,2]' FROM generate_series(1, 5) AS n"
        )))
        .execute(&app.db)
        .await
        .unwrap();
        let ask = json!({"table": table, "vector": [1.0, 2.0], "model": "m", "limit": 5});
        let found = rows(
            plugin
                .call("similarity-search", &[&ask.to_string()], true)
                .await,
        );
        assert_eq!(found.1.as_array().map(Vec::len), Some(5), "{}", found.0);
    });
}
