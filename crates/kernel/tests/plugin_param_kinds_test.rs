#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B639: a plugin's parameter reaches PostgreSQL as the type the host encoded
//! it as, whatever kinds of value the same statement was sent before.
//!
//! The connection caches a prepared statement by its text, with the parameter
//! types of its first run. A value of another kind sent on that text later is
//! read as the cached type: `int8` and `float8` are both eight bytes, so 5.5
//! after 5 was stored as an integer's bytes, with no error.
//!
//! A WAT guest calls the real `db` host functions over a pool of one
//! connection, so every call of a test shares one statement cache.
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
use wasmtime::{Engine, Instance, Linker, Module, Store};

/// Every export takes the lengths of up to three strings, written at 0, 4096
/// and 8192; an answer is written at 65536.
const WAT: &str = r#"(module
  (import "trovato:kernel/db" "query-raw"
    (func $query (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/db" "execute-raw"
    (func $execute (param i32 i32 i32 i32) (result i64)))
  (import "trovato:kernel/db" "select"
    (func $select (param i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/db" "insert"
    (func $insert (param i32 i32 i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/db" "update"
    (func $update (param i32 i32 i32 i32 i32 i32) (result i64)))
  (import "trovato:kernel/db" "upsert"
    (func $upsert (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32)))
  (import "trovato:kernel/db" "insert-many"
    (func $insert_many (param i32 i32 i32 i32) (result i64)))
  (import "trovato:kernel/db" "batch"
    (func $batch (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 3)
  (func (export "query-raw") (param i32 i32 i32) (result i64)
    (i64.extend_i32_s (call $query (i32.const 0) (local.get 0)
      (i32.const 4096) (local.get 1) (i32.const 65536) (i32.const 65536))))
  (func (export "execute-raw") (param i32 i32 i32) (result i64)
    (call $execute (i32.const 0) (local.get 0) (i32.const 4096) (local.get 1)))
  (func (export "select") (param i32 i32 i32) (result i64)
    (i64.extend_i32_s (call $select (i32.const 0) (local.get 0)
      (i32.const 65536) (i32.const 65536))))
  (func (export "insert") (param i32 i32 i32) (result i64)
    (i64.extend_i32_s (call $insert (i32.const 0) (local.get 0)
      (i32.const 4096) (local.get 1) (i32.const 65536) (i32.const 65536))))
  (func (export "update") (param i32 i32 i32) (result i64)
    (call $update (i32.const 0) (local.get 0) (i32.const 4096) (local.get 1)
      (i32.const 8192) (local.get 2)))
  (func (export "upsert") (param i32 i32 i32) (result i64)
    (i64.extend_i32_s (call $upsert (i32.const 0) (local.get 0)
      (i32.const 4096) (local.get 1) (i32.const 8192) (local.get 2)
      (i32.const 65536) (i32.const 65536))))
  (func (export "insert-many") (param i32 i32 i32) (result i64)
    (call $insert_many (i32.const 0) (local.get 0) (i32.const 4096) (local.get 1)))
  (func (export "batch") (param i32 i32 i32) (result i64)
    (i64.extend_i32_s (call $batch (i32.const 0) (local.get 0)
      (i32.const 65536) (i32.const 65536)))))"#;

/// One connection, keeping up to 100 prepared statements.
async fn pool() -> PgPool {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string());
    let options = PgConnectOptions::from_str(&url)
        .expect("DATABASE_URL parses")
        .statement_cache_capacity(100);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("connect test DB")
}

/// The guest, and an empty table of the test's own.
struct Guest {
    store: Store<PluginState>,
    instance: Instance,
    db: PgPool,
    table: String,
}

impl Guest {
    async fn new() -> Self {
        let db = pool().await;
        let table = format!("b639_{}", uuid::Uuid::now_v7().simple());
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE TABLE {table} (id serial PRIMARY KEY, k text UNIQUE, \
             amount double precision, note text, flag boolean, n bigint)"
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
                "name = \"kinds_probe\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
                 [capabilities]\nhost_interfaces = [\"db\"]\nraw_sql = true\n\
                 db_tables = [\"{table}\"]\n"
            ),
            std::path::Path::new("kinds_probe.info.toml"),
        )
        .expect("probe manifest parses");
        let services =
            RequestServices::for_background(db.clone(), None, None, reqwest::Client::new());
        let state = PluginState::with_db_policy(
            RequestState::new(UserContext::anonymous(), services),
            "kinds_probe".to_string(),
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

    /// Call `export` with up to three strings, each `{t}` the test's table:
    /// the host's answer.
    async fn call(&mut self, export: &str, args: &[&str]) -> i64 {
        let memory = self.instance.get_memory(&mut self.store, "memory").unwrap();
        let mut lens = [0i32; 3];
        for (i, arg) in args.iter().enumerate() {
            let arg = arg.replace("{t}", &self.table);
            memory
                .write(&mut self.store, i * 4096, arg.as_bytes())
                .unwrap();
            lens[i] = i32::try_from(arg.len()).unwrap();
        }
        self.instance
            .get_typed_func::<(i32, i32, i32), i64>(&mut self.store, export)
            .unwrap()
            .call_async(&mut self.store, (lens[0], lens[1], lens[2]))
            .await
            .expect("the guest returns")
    }

    /// The JSON answer of `export`, or its error code.
    async fn answer(&mut self, export: &str, args: &[&str]) -> Result<Value, i64> {
        let code = self.call(export, args).await;
        if code < 0 {
            return Err(code);
        }
        let mut out = vec![0u8; usize::try_from(code).unwrap()];
        let memory = self.instance.get_memory(&mut self.store, "memory").unwrap();
        memory.read(&self.store, 65536, &mut out).unwrap();
        Ok(serde_json::from_slice(&out).expect("the host wrote JSON"))
    }

    /// `query-raw` of `sql` with `params`: its rows, or its error code.
    async fn query(&mut self, sql: &str, params: &Value) -> Result<Value, i64> {
        self.answer("query-raw", &[sql, &params.to_string()]).await
    }

    /// `execute-raw` of `sql` with `params`: rows affected, or its error code.
    async fn execute(&mut self, sql: &str, params: &Value) -> i64 {
        self.call("execute-raw", &[sql, &params.to_string()]).await
    }

    /// `column` of every row, in the order of `id`, read by the test itself.
    async fn stored(&self, column: &str) -> Vec<Option<String>> {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT {column}::text FROM {} ORDER BY id",
            self.table
        )))
        .fetch_all(&self.db)
        .await
        .unwrap()
    }

    /// The `amount` of every row, in the order of `id`.
    async fn amounts(&self) -> Vec<f64> {
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT amount FROM {} ORDER BY id",
            self.table
        )))
        .fetch_all(&self.db)
        .await
        .unwrap()
    }
}

/// 5 and 5.5, in the order a test sends them.
const ORDERS: [(f64, f64); 2] = [(5.0, 5.5), (5.5, 5.0)];

/// `value` as the plugin writes it: 5 as an integer, 5.5 as a fraction.
fn number(value: f64) -> Value {
    serde_json::from_str(&value.to_string()).unwrap()
}

#[test]
fn execute_raw_stores_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            for value in [first, second] {
                let affected = guest
                    .execute(
                        "INSERT INTO {t} (amount) VALUES ($1)",
                        &json!([number(value)]),
                    )
                    .await;
                assert_eq!(affected, 1, "insert {value}");
            }
            assert_eq!(guest.amounts().await, vec![first, second]);
        }
    });
}

#[test]
fn query_raw_compares_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {} (amount) VALUES (5), (5.5)",
                guest.table
            )))
            .execute(&guest.db)
            .await
            .unwrap();
            for value in [first, second] {
                let rows = guest
                    .query(
                        "SELECT amount FROM {t} WHERE amount = $1",
                        &json!([number(value)]),
                    )
                    .await
                    .expect("the query runs");
                assert_eq!(rows, json!([{ "amount": value }]), "match {value}");
            }
        }
    });
}

#[test]
fn insert_stores_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            for value in [first, second] {
                let data = json!({ "amount": number(value) }).to_string();
                guest
                    .answer("insert", &["{t}", &data])
                    .await
                    .expect("the insert runs");
            }
            assert_eq!(guest.amounts().await, vec![first, second]);
        }
    });
}

#[test]
fn insert_many_stores_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            for value in [first, second] {
                let rows = json!([{ "amount": number(value) }]).to_string();
                assert_eq!(guest.call("insert-many", &["{t}", &rows]).await, 1);
            }
            assert_eq!(guest.amounts().await, vec![first, second]);
        }
    });
}

#[test]
fn update_stores_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {} (k) VALUES ('a'), ('b')",
                guest.table
            )))
            .execute(&guest.db)
            .await
            .unwrap();
            for (k, value) in [("a", first), ("b", second)] {
                let set = json!({ "amount": number(value) }).to_string();
                let filter = json!({ "k": k }).to_string();
                assert_eq!(guest.call("update", &["{t}", &set, &filter]).await, 1);
            }
            assert_eq!(guest.amounts().await, vec![first, second]);
        }
    });
}

#[test]
fn upsert_stores_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            for (k, value) in [("a", first), ("b", second)] {
                let data = json!({ "k": k, "amount": number(value) }).to_string();
                let conflict = json!({ "target": ["k"] }).to_string();
                guest
                    .answer("upsert", &["{t}", &data, &conflict])
                    .await
                    .expect("the upsert runs");
            }
            assert_eq!(guest.amounts().await, vec![first, second]);
        }
    });
}

#[test]
fn select_compares_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {} (amount) VALUES (5), (5.5)",
                guest.table
            )))
            .execute(&guest.db)
            .await
            .unwrap();
            for value in [first, second] {
                let query = json!({
                    "table": "{t}",
                    "columns": ["amount"],
                    "where": { "amount": number(value) },
                })
                .to_string();
                let rows = guest
                    .answer("select", &[&query])
                    .await
                    .expect("select runs");
                assert_eq!(rows, json!([{ "amount": value }]), "match {value}");
            }
        }
    });
}

#[test]
fn batch_stores_a_fraction_after_an_integer_and_the_reverse() {
    run_test(async {
        for (first, second) in ORDERS {
            let mut guest = Guest::new().await;
            for value in [first, second] {
                let ops = json!([
                    { "op": "insert", "table": "{t}", "data": { "amount": number(value) } },
                ])
                .to_string();
                guest
                    .answer("batch", &[&ops])
                    .await
                    .expect("the batch runs");
            }
            assert_eq!(guest.amounts().await, vec![first, second]);
        }
    });
}

/// A value of each kind the host encodes differently, and how PostgreSQL
/// prints it as text.
fn kinds() -> [(&'static str, Value, &'static str); 4] {
    [
        ("integer", json!(5), "5"),
        ("fraction", json!(5.5), "5.5"),
        ("boolean", json!(true), "true"),
        ("string", json!("abcdefgh"), "abcdefgh"),
    ]
}

#[test]
fn query_raw_reads_every_kind_after_every_other() {
    run_test(async {
        let mut guest = Guest::new().await;
        let mut wrong = Vec::new();
        for (a, first, _) in kinds() {
            for (b, second, printed) in kinds() {
                // A statement of the pair's own, so no pair shares a cache entry.
                let sql = format!("SELECT $1::text AS v -- {a} then {b}");
                guest
                    .query(&sql, &json!([first]))
                    .await
                    .expect("first runs");
                let got = guest.query(&sql, &json!([second])).await;
                if got != Ok(json!([{ "v": printed }])) {
                    wrong.push(format!("{a} then {b}: {got:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "read wrongly: {wrong:#?}");
    });
}

#[test]
fn insert_stores_every_kind_after_every_other_in_a_text_column() {
    run_test(async {
        let mut wrong = Vec::new();
        for (a, first, first_printed) in kinds() {
            for (b, second, printed) in kinds() {
                // A connection of the pair's own: the insert's text is the same
                // for every pair.
                let mut guest = Guest::new().await;
                let mut answers = Vec::new();
                for value in [&first, &second] {
                    let data = json!({ "note": value }).to_string();
                    answers.push(guest.answer("insert", &["{t}", &data]).await.map(|_| ()));
                }
                let stored = guest.stored("note").await;
                let expected = vec![Some(first_printed.to_string()), Some(printed.to_string())];
                if answers != [Ok(()), Ok(())] || stored != expected {
                    wrong.push(format!("{a} then {b}: {answers:?} {stored:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "stored wrongly: {wrong:#?}");
    });
}

/// The name and prepare time of each statement the connection holds prepared
/// whose text has `marker`, in the order of name. A statement prepared again
/// under the same text has another name and a later time.
async fn prepared(db: &PgPool, marker: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name || ' ' || prepare_time::text FROM pg_prepared_statements \
         WHERE statement LIKE $1 ORDER BY name",
    )
    .bind(format!("%{marker}%"))
    .fetch_all(db)
    .await
    .unwrap()
}

#[test]
fn a_statement_run_again_with_the_same_kinds_is_prepared_once() {
    run_test(async {
        let mut guest = Guest::new().await;
        let numbers = "INSERT INTO {t} (amount, n, flag) VALUES ($1, $2, $3) -- numbers";
        let texts = "INSERT INTO {t} (k, note) VALUES ($1, $2) -- texts";
        let (mut first_numbers, mut first_texts) = (Vec::new(), Vec::new());
        for i in 0..10 {
            assert_eq!(guest.execute(numbers, &json!([i, 7, true])).await, 1);
            let k = format!("k{i}");
            assert_eq!(guest.execute(texts, &json!([k, "x"])).await, 1);
            if i == 0 {
                first_numbers = prepared(&guest.db, "-- numbers").await;
                first_texts = prepared(&guest.db, "-- texts").await;
                assert_eq!(first_numbers.len(), 1, "{first_numbers:?}");
                assert_eq!(first_texts.len(), 1, "{first_texts:?}");
            }
        }
        // The statement the first call prepared, never prepared again.
        assert_eq!(prepared(&guest.db, "-- numbers").await, first_numbers);
        assert_eq!(prepared(&guest.db, "-- texts").await, first_texts);

        // Another kind is another statement, prepared once in its turn, and
        // the first is kept.
        let mut fraction = Vec::new();
        for i in 0..10 {
            assert_eq!(guest.execute(numbers, &json!([0.5, 7, true])).await, 1);
            let now = prepared(&guest.db, "-- numbers").await;
            assert_eq!(now.len(), 2, "{now:?}");
            assert!(now.contains(&first_numbers[0]), "{now:?}");
            if i == 0 {
                fraction = now;
            } else {
                assert_eq!(now, fraction);
            }
        }
    });
}
