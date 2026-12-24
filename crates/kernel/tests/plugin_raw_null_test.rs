#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B504: a `null` parameter of a plugin's raw SQL takes the type its place in
//! the statement needs, before or after a value on the same statement.
//!
//! A WAT guest calls the real `query-raw` and `execute-raw` host functions over
//! a pool of one connection, so every call of a test shares one statement cache.
//!
//! Requires Postgres.

mod common;

use std::str::FromStr;
use std::sync::Arc;

use common::{defer_cleanup, run_test};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use trovato_kernel::host;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginInfo, PluginState};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_sdk::host_errors::ERR_SQL_FAILED;
use wasmtime::{Engine, Instance, Linker, Module, Store};

const WAT: &str = r#"(module
  (import "trovato:kernel/db" "query-raw"
    (func $query (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/db" "execute-raw"
    (func $execute (param i32 i32 i32 i32) (result i64)))
  (memory (export "memory") 2)
  (func (export "query") (param i32 i32) (result i64)
    (i64.extend_i32_s (call $query (i32.const 0) (local.get 0)
      (i32.const 4096) (local.get 1) (i32.const 65536) (i32.const 65536))))
  (func (export "execute") (param i32 i32) (result i64)
    (call $execute (i32.const 0) (local.get 0) (i32.const 4096) (local.get 1))))"#;

/// One connection, keeping up to `statements` prepared statements.
async fn pool(statements: usize) -> PgPool {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string());
    let options = PgConnectOptions::from_str(&url)
        .expect("DATABASE_URL parses")
        .statement_cache_capacity(statements);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect test DB")
}

/// The guest, and a table of the test's own holding one row of values.
struct Guest {
    store: Store<PluginState>,
    instance: Instance,
    db: PgPool,
    table: String,
}

impl Guest {
    async fn new() -> Self {
        Self::keeping(100).await
    }

    /// A guest whose connection keeps up to `statements` prepared statements.
    async fn keeping(statements: usize) -> Self {
        let db = pool(statements).await;
        let table = format!("b504_{}", uuid::Uuid::now_v7().simple());
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE TABLE {table} (flag boolean, n integer, at timestamptz, note text, \
             amount double precision); \
             INSERT INTO {table} VALUES (false, 5, '2026-01-02T03:04:05Z', 'kept')"
        )))
        .execute(&db)
        .await
        .expect("create the plugin's table");
        let (pool, dropped) = (db.clone(), table.clone());
        defer_cleanup(move || async move {
            sqlx::query(AssertSqlSafe(format!("DROP TABLE {dropped}")))
                .execute(&pool)
                .await
                .expect("drop the plugin's table");
        });

        let info = PluginInfo::parse_str(
            &format!(
                "name = \"null_probe\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
                 [capabilities]\nhost_interfaces = [\"db\"]\nraw_sql = true\n\
                 db_tables = [\"{table}\"]\n"
            ),
            std::path::Path::new("null_probe.info.toml"),
        )
        .expect("probe manifest parses");
        let services =
            RequestServices::for_background(db.clone(), None, None, reqwest::Client::new());
        let state = PluginState::with_db_policy(
            RequestState::new(UserContext::anonymous(), services),
            "null_probe".to_string(),
            Arc::new(DbPolicy::derive(&info, std::path::Path::new("."))),
            ResourceLimits::default(),
        );
        let engine = Engine::default();
        let mut linker = Linker::new(&engine);
        host::register_all(&mut linker).expect("register host functions");
        let module = Module::new(&engine, WAT).expect("compile the guest");
        let mut store = Store::new(&engine, state);
        let instance = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate the guest");
        Self {
            store,
            instance,
            db,
            table,
        }
    }

    /// Call `export` with `sql`, its `{t}` the test's table: the host's answer.
    async fn call(&mut self, export: &str, sql: &str, params: &Value) -> i64 {
        let sql = sql.replace("{t}", &self.table);
        let params = params.to_string();
        let memory = self.instance.get_memory(&mut self.store, "memory").unwrap();
        memory.write(&mut self.store, 0, sql.as_bytes()).unwrap();
        memory
            .write(&mut self.store, 4096, params.as_bytes())
            .unwrap();
        self.instance
            .get_typed_func::<(i32, i32), i64>(&mut self.store, export)
            .unwrap()
            .call_async(&mut self.store, (sql.len() as i32, params.len() as i32))
            .await
            .expect("the guest returns")
    }

    /// The `note` of every row `WHERE {predicate}` matches.
    async fn notes(&mut self, predicate: &str, params: Value) -> Value {
        let sql = format!("SELECT note FROM {{t}} WHERE {predicate}");
        let code = self.call("query", &sql, &params).await;
        assert!(code > 0, "{predicate} with {params} answered {code}");
        let mut out = vec![0u8; usize::try_from(code).unwrap()];
        let memory = self.instance.get_memory(&mut self.store, "memory").unwrap();
        memory.read(&self.store, 65536, &mut out).unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&out).expect("the host wrote JSON");
        rows.iter().map(|row| row["note"].clone()).collect()
    }
}

#[test]
fn a_null_compares_with_a_column_of_any_type() {
    run_test(async {
        let mut guest = Guest::new().await;
        for column in ["flag", "n", "at", "note"] {
            let found = guest.notes(&format!("{column} = $1"), json!([null])).await;
            assert_eq!(found, json!([]), "{column} = null matches nothing");
        }
    });
}

/// The type a null was given must not outlive it: the connection keeps the
/// statement, and a later value is encoded as its own type (a string as text,
/// an integer as `bigint`), not as the column's.
#[test]
fn a_value_binds_on_the_statement_a_null_ran_first() {
    run_test(async {
        for statements in [100, 0] {
            let mut guest = Guest::keeping(statements).await;
            for (predicate, value) in [
                ("flag = $1", json!(false)),
                ("n = $1", json!(5)),
                ("at = $1::timestamptz", json!("2026-01-02T03:04:05Z")),
                ("note = $1", json!("kept")),
            ] {
                for (param, expected) in [
                    (Value::Null, json!([])),
                    (value, json!(["kept"])),
                    (Value::Null, json!([])),
                ] {
                    let found = guest.notes(predicate, json!([param])).await;
                    assert_eq!(
                        found, expected,
                        "{predicate} with {param}, keeping {statements} statements"
                    );
                }
            }
        }
    });
}

/// The other parameters' types are the statement's too: 5 is sent as `int8` and
/// 5.5 as `float8`, eight bytes either way.
#[test]
fn numbers_of_either_kind_beside_a_null_are_stored_as_sent() {
    run_test(async {
        for amounts in [[json!(5), json!(5.5)], [json!(5.5), json!(5)]] {
            let mut guest = Guest::new().await;
            for amount in &amounts {
                let sql = "INSERT INTO {t} (flag, amount) VALUES ($1, $2)";
                let code = guest.call("execute", sql, &json!([null, amount])).await;
                assert_eq!(code, 1, "insert {amount}");
            }
            let stored: Vec<f64> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT amount FROM {} WHERE amount IS NOT NULL ORDER BY amount",
                guest.table
            )))
            .fetch_all(&guest.db)
            .await
            .unwrap();
            assert_eq!(stored, [5.0, 5.5], "inserted in the order {amounts:?}");
        }
    });
}

/// `flag = $1` takes no text and `$2 IS NULL` no inferred type, so the two nulls
/// of one statement are typed apart.
#[test]
fn nulls_needing_different_types_share_a_statement() {
    run_test(async {
        let mut guest = Guest::new().await;
        for _ in 0..2 {
            let found = guest
                .notes("(flag = $1 OR $2 IS NULL)", json!([null, null]))
                .await;
            assert_eq!(found, json!(["kept"]));
        }
    });
}

#[test]
fn an_insert_stores_null_in_a_column_of_any_type_and_then_a_value() {
    run_test(async {
        let mut guest = Guest::new().await;
        for (column, hole, value) in [
            ("flag", "$1", json!(true)),
            ("n", "$1", json!(6)),
            ("at", "$1::timestamptz", json!("2026-02-03T04:05:06Z")),
            ("at", "$1", Value::Null),
            ("note", "$1", json!("new")),
        ] {
            sqlx::query(AssertSqlSafe(format!("DELETE FROM {}", guest.table)))
                .execute(&guest.db)
                .await
                .unwrap();
            let sql = format!("INSERT INTO {{t}} ({column}) VALUES ({hole})");
            for param in [&Value::Null, &value] {
                let code = guest.call("execute", &sql, &json!([param])).await;
                assert_eq!(code, 1, "insert {param} into {column} by {hole}");
            }
            let nulls: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT count(*) FROM {} WHERE {column} IS NULL",
                guest.table
            )))
            .fetch_one(&guest.db)
            .await
            .unwrap();
            assert_eq!(nulls, if value.is_null() { 2 } else { 1 }, "{column}");
        }
    });
}

/// Guards what worked before B504: a null is text wherever text is accepted.
/// Postgres infers no type for `$1 IS NULL`, and infers `text[]` after an array,
/// where the null would no longer be appended.
#[test]
fn a_null_stays_text_where_text_is_accepted() {
    run_test(async {
        let mut guest = Guest::new().await;
        for predicate in [
            "($1 IS NULL OR note = $1)",
            "cardinality(ARRAY[note] || $1) = 2",
        ] {
            for _ in 0..2 {
                let found = guest.notes(predicate, json!([null])).await;
                assert_eq!(found, json!(["kept"]), "{predicate}");
            }
        }
    });
}

/// Typing a null takes the table's lock, and must give up at the statement
/// timeout like any other plugin statement: the call is seen waiting for the
/// lock, and answers while it is still held.
#[test]
fn a_null_on_a_locked_table_answers_at_the_statement_timeout() {
    run_test(async {
        let mut guest = Guest::new().await;
        let locker = pool(0).await;
        let mut held = locker.begin().await.unwrap();
        sqlx::query(AssertSqlSafe(format!(
            "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
            guest.table
        )))
        .execute(&mut *held)
        .await
        .unwrap();
        let table = guest.table.clone();
        let waited = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = $1::regclass AND NOT granted)",
            )
            .bind(&table)
            .fetch_one(&mut *held)
            .await
            .unwrap()
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        let params = json!([null]);
        let blocked = guest.call("query", "SELECT n FROM {t} WHERE n = $1", &params);
        let (code, ()) = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            tokio::join!(blocked, waited)
        })
        .await
        .expect("the call waits for the lock and gives up on its own");
        assert_eq!(code, i64::from(ERR_SQL_FAILED));
        held.rollback().await.unwrap();
        assert_eq!(guest.notes("n = $1", json!([null])).await, json!([]));
    });
}
