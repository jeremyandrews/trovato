#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B365: the kernel's tables are closed to plugins.
//!
//! A WAT probe calls the real `db` host functions under the policy the kernel
//! derives from a manifest, so what is tested is what a plugin gets. The
//! tables asked for are the ones a freshly migrated database holds, so a table
//! a later migration adds is covered the day it is added.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{TestApp, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::host;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginInfo, PluginState};
use trovato_kernel::tap::{RequestState, UserContext};
use trovato_sdk::host_errors::ERR_TABLE_NOT_DECLARED;
use wasmtime::{Engine, Linker, Module, Store};

const REFUSED: i64 = ERR_TABLE_NOT_DECLARED as i64;

/// A module that calls `trovato:kernel/db` `func` once with `args`, and with an
/// output buffer when the call has one.
fn probe_wat(func: &str, args: &[&str], out: bool) -> String {
    let (mut data, mut params, mut pushes) = (String::new(), String::new(), String::new());
    let mut offset = 0usize;
    for arg in args {
        let bytes: String = arg.bytes().map(|b| format!("\\{b:02x}")).collect();
        data.push_str(&format!("  (data (i32.const {offset}) \"{bytes}\")\n"));
        params.push_str(" i32 i32");
        pushes.push_str(&format!(" (i32.const {offset}) (i32.const {})", arg.len()));
        offset += arg.len();
    }
    let (result, widen) = if out {
        params.push_str(" i32 i32");
        pushes.push_str(" (i32.const 524288) (i32.const 262144)");
        ("i32", "i64.extend_i32_s ")
    } else {
        ("i64", "")
    };
    let call = format!("(call $f{pushes})");
    let body = if widen.is_empty() {
        call
    } else {
        format!("({widen}{call})")
    };
    format!(
        "(module\n  (import \"trovato:kernel/db\" \"{func}\" (func $f (param{params}) (result {result})))\n  \
         (memory (export \"memory\") 16)\n{data}  (func (export \"run\") (result i64) {body}))"
    )
}

/// What the host answered `func(args)` for a plugin holding `policy`.
async fn call(policy: &DbPolicy, func: &str, args: &[&str], out: bool) -> i64 {
    let app = shared_app().await;
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, probe_wat(func, args, out)).expect("compile probe");
    let state = PluginState::with_db_policy(
        RequestState::new(UserContext::anonymous(), app.state.tap_services().clone()),
        policy.plugin_name().to_string(),
        Arc::new(policy.clone()),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("the probe instantiates against the kernel linker");
    instance
        .get_typed_func::<(), i64>(&mut store, "run")
        .unwrap()
        .call_async(&mut store, ())
        .await
        .expect("run completes")
}

async fn query_raw(policy: &DbPolicy, sql: &str, params: &Value) -> i64 {
    call(policy, "query-raw", &[sql, &params.to_string()], true).await
}

async fn execute_raw(policy: &DbPolicy, sql: &str) -> i64 {
    call(policy, "execute-raw", &[sql, "[]"], false).await
}

/// A manifest of `name` that holds `db` and `raw_sql`, with `extra` lines under
/// `[capabilities]` and `rest` after it.
fn manifest(name: &str, extra: &str, rest: &str) -> anyhow::Result<PluginInfo> {
    PluginInfo::parse_str(
        &format!(
            "name = \"{name}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
             [capabilities]\nhost_interfaces = [\"db\"]\nraw_sql = true\n{extra}\n{rest}\n"
        ),
        Path::new("probe.info.toml"),
    )
}

/// The policy of a plugin with raw SQL, under `name`.
fn raw_policy(name: &str) -> DbPolicy {
    DbPolicy::derive(
        &manifest(name, "", "").expect("the manifest parses"),
        Path::new("/nonexistent"),
    )
}

/// The policy of a plugin shipped in `plugins/`, from its own manifest.
fn shipped_policy(plugin: &str) -> DbPolicy {
    let dir = common::project_root().join("plugins").join(plugin);
    let info = PluginInfo::parse(&dir.join(format!("{plugin}.info.toml")))
        .unwrap_or_else(|e| panic!("{plugin}'s manifest: {e:#}"));
    DbPolicy::derive(&info, &dir)
}

/// Every table, partition, view, stored view and foreign table a database with
/// the kernel's migrations and nothing else holds.
async fn fresh_relations() -> Vec<String> {
    let db = common::migrated_db::migrated_scratch_db("kernel_tables").await;
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') \
           AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
           AND n.nspname NOT LIKE 'pg\\_%' \
           AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = c.oid AND d.deptype = 'e') \
         ORDER BY 1",
    )
    .fetch_all(db.pool())
    .await
    .expect("list the relations")
}

#[test]
fn raw_sql_reaches_no_relation_the_kernel_makes() {
    run_test(async {
        let policy = raw_policy("site_probe");
        let mut open = Vec::new();
        for table in fresh_relations().await {
            let read = format!("SELECT 1 AS n FROM {table} LIMIT 1");
            let write = format!("DELETE FROM {table} WHERE false");
            if query_raw(&policy, &read, &json!([])).await != REFUSED
                || execute_raw(&policy, &write).await != REFUSED
            {
                open.push(table);
            }
        }
        assert!(open.is_empty(), "open to a plugin's raw SQL: {open:?}");
    });
}

#[test]
fn no_manifest_may_name_a_relation_the_kernel_makes() {
    run_test(async {
        let mut accepted = Vec::new();
        for table in fresh_relations().await {
            let declared = [
                manifest("site_probe", &format!("db_tables = [\"{table}\"]"), ""),
                manifest(
                    "site_probe",
                    "",
                    &format!("[config]\ntables = [\"{table}\"]"),
                ),
            ];
            for refused in declared {
                match refused {
                    Ok(_) => accepted.push(table.clone()),
                    Err(e) => {
                        let e = format!("{e:#}");
                        assert!(
                            e.contains("site_probe") && e.contains(&table) && e.contains("Remove"),
                            "the error names the plugin, the table and what to do: {e}"
                        );
                    }
                }
            }
        }
        assert!(accepted.is_empty(), "manifests may name: {accepted:?}");
    });
}

#[test]
fn the_servers_own_tables_are_refused() {
    run_test(async {
        let policy = raw_policy("site_probe");
        for table in [
            "pg_class",
            "PG_Class",
            "pg_catalog.pg_class",
            "pg_stat_activity",
            "information_schema.tables",
            "\"information_schema\".\"columns\"",
            "_sqlx_migrations",
        ] {
            let sql = format!("SELECT count(*) AS n FROM {table}");
            assert_eq!(query_raw(&policy, &sql, &json!([])).await, REFUSED, "{sql}");
        }
        for table in ["pg_class", "_sqlx_other", "information_schema.tables"] {
            let declared = manifest("site_probe", &format!("db_tables = [\"{table}\"]"), "");
            assert!(declared.is_err(), "{table} may not be declared");
        }
    });
}

/// Every place in a statement that can name a table, spelled every way that
/// PostgreSQL reads as `item`.
#[test]
fn a_kernel_table_is_found_wherever_a_statement_names_it() {
    run_test(async {
        let policy = raw_policy("site_probe");
        let mut through = Vec::new();
        for sql in [
            "SELECT 1 AS n FROM ITEM",
            "SELECT 1 AS n FROM \"item\"",
            "SELECT 1 AS n FROM public.item",
            "SELECT 1 AS n FROM (SELECT 1) x, item",
            "SELECT 1 AS n FROM (SELECT 1) x CROSS JOIN item",
            "SELECT 1 AS n FROM (SELECT 1) x LEFT JOIN LATERAL (SELECT 1 FROM item) y ON true",
            "SELECT (SELECT count(*) FROM item) AS n",
            "SELECT 1 AS n WHERE EXISTS (SELECT 1 FROM item)",
            "SELECT 1 AS n UNION ALL SELECT 1 FROM item",
            "WITH c AS (SELECT 1 FROM item) SELECT 1 AS n FROM c",
            "SELECT 1 AS n ORDER BY (SELECT count(*) FROM item)",
            "SELECT 1 AS n LIMIT (SELECT count(*) FROM item)",
            "SELECT 1 AS n FROM (TABLE item) x",
            "SELECT 1 AS n UNION ALL (TABLE item)",
            "WITH c AS (TABLE item) SELECT 1 AS n FROM c",
            "SELECT 1 AS n FROM ONLY item",
            "SELECT count(*) AS n FROM ONLY users",
            "SELECT 1 AS n FROM (SELECT 1) x JOIN ONLY item ON true",
            "SELECT 1 AS n FROM ONLY (item)",
            "SELECT 1 AS n FROM item *",
            "SELECT 1 AS n FROM (item CROSS JOIN (SELECT 1) x)",
            "SELECT 1 AS n FROM U&\"\\0069tem\"",
            "SELECT 1 AS n FROM item TABLESAMPLE SYSTEM (1)",
            "SELECT sum(1) OVER (ORDER BY (SELECT count(*) FROM item)) AS n",
            "SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM item)) AS n",
            "SELECT ARRAY(SELECT 1 FROM item) AS n",
            "VALUES ((SELECT count(*) FROM item))",
        ] {
            let code = query_raw(&policy, sql, &json!([])).await;
            if code != REFUSED && code != i64::from(trovato_sdk::host_errors::ERR_DDL_REJECTED) {
                through.push(format!("{sql} answered {code}"));
            }
        }
        for sql in [
            "UPDATE ONLY item SET title = title WHERE false",
            "UPDATE item AS i SET title = title WHERE false",
            "DELETE FROM ONLY item WHERE false",
            "DELETE FROM item AS i WHERE false",
            "INSERT INTO public.item (title) SELECT 'x' WHERE false",
            "INSERT INTO b365_none (id) SELECT 1 FROM item",
            "INSERT INTO b365_none (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = (SELECT 1 FROM item)",
            "INSERT INTO b365_none (id) VALUES (1) RETURNING (SELECT 1 FROM item)",
            "UPDATE b365_none SET id = 1 FROM item",
            "UPDATE b365_none SET id = (SELECT 1 FROM item)",
            "DELETE FROM b365_none USING item",
            "DELETE FROM b365_none WHERE id IN (TABLE item)",
            "WITH gone AS (DELETE FROM item RETURNING 1) DELETE FROM b365_none",
        ] {
            let code = execute_raw(&policy, sql).await;
            if code != REFUSED && code != i64::from(trovato_sdk::host_errors::ERR_DDL_REJECTED) {
                through.push(format!("{sql} answered {code}"));
            }
        }
        assert!(through.is_empty(), "{through:#?}");
    });
}

/// A CTE is the statement's own, whatever it is called; its name opens nothing
/// outside its reach.
#[test]
fn a_cte_named_like_a_kernel_table_is_not_one_and_hides_none() {
    run_test(async {
        let policy = raw_policy("site_probe");
        for own in [
            "WITH item AS (SELECT 1 AS n) SELECT n FROM item",
            "WITH Item AS (SELECT 1 AS n) SELECT n FROM \"item\"",
            "WITH vote AS (SELECT 1 AS n), menu AS (SELECT n FROM vote) SELECT n FROM menu",
            "WITH item AS (SELECT 1 AS n) SELECT n FROM (SELECT n FROM item) x",
            "WITH RECURSIVE item AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM item WHERE n < 3) \
             SELECT n FROM item",
            "WITH RECURSIVE menu AS (SELECT n FROM vote), vote AS (SELECT 1 AS n) SELECT n FROM menu",
        ] {
            let code = query_raw(&policy, own, &json!([])).await;
            assert!(code > 0, "{own} answered {code}");
        }
        for hidden in [
            // Its own body reads the real table.
            "WITH item AS (SELECT * FROM item) SELECT 1 AS n FROM item",
            // An earlier one reads the real table.
            "WITH a AS (SELECT * FROM item), item AS (SELECT 1 AS n) SELECT n FROM item",
            // Outside the subquery that has the CTE.
            "SELECT 1 AS n FROM (WITH item AS (SELECT 1 AS n) SELECT n FROM item) x, item",
            "SELECT (WITH item AS (SELECT 1 AS n) SELECT n FROM item) AS n FROM item",
            // Named with a schema.
            "WITH item AS (SELECT 1 AS n) SELECT 1 AS n FROM public.item",
            // Another spelling is another name.
            "WITH \"Item\" AS (SELECT 1 AS n) SELECT 1 AS n FROM item",
        ] {
            let code = query_raw(&policy, hidden, &json!([])).await;
            assert_eq!(code, REFUSED, "{hidden}");
        }
        // The target of a write is always the table itself.
        assert_eq!(
            execute_raw(
                &policy,
                "INSERT INTO vote_kind WITH vote_kind AS (SELECT 1 AS n) SELECT * FROM vote_kind"
            )
            .await,
            REFUSED
        );
    });
}

/// An exception to read is not one to write, in raw SQL and in structured
/// calls, and it is one plugin's.
#[test]
fn an_exception_is_one_plugins_and_a_read_is_not_a_write() {
    run_test(async {
        let book = shipped_policy("trovato_book");
        let read = "SELECT count(*) AS n FROM item WHERE false";
        let write = "UPDATE item SET title = title WHERE false";
        let where_none = r#"{"id":"00000000-0000-0000-0000-000000000000"}"#;
        let select = r#"{"table":"item","columns":["id"],"where":{"id":"00000000-0000-0000-0000-000000000000"}}"#;

        assert!(query_raw(&book, read, &json!([])).await > 0);
        assert!(call(&book, "select", &[select], true).await > 0);
        assert_eq!(execute_raw(&book, write).await, REFUSED);
        assert_eq!(
            call(
                &book,
                "update",
                &["item", r#"{"title":"x"}"#, where_none],
                false
            )
            .await,
            REFUSED
        );
        assert_eq!(
            call(&book, "delete", &["item", where_none], false).await,
            REFUSED
        );
        assert_eq!(
            call(&book, "insert", &["item", r#"{"title":"x"}"#], true).await,
            REFUSED
        );
        let batch = json!([{"op": "delete", "table": "item",
                            "where": {"id": "00000000-0000-0000-0000-000000000000"}}]);
        assert_eq!(
            call(&book, "batch", &[&batch.to_string()], true).await,
            REFUSED
        );
        // Its exception is for `item`, and reading it while writing its own.
        assert_eq!(
            execute_raw(
                &book,
                "DELETE FROM book_page WHERE false AND item_id IN (SELECT source_id FROM item_reference)"
            )
            .await,
            REFUSED
        );

        let publishing = shipped_policy("trovato_scheduled_publishing");
        assert_eq!(execute_raw(&publishing, write).await, 0);
        assert_eq!(
            query_raw(&raw_policy("site_probe"), read, &json!([])).await,
            REFUSED
        );
        // No exception opens a table that holds secrets.
        for sql in ["SELECT 1 AS n FROM users", "SELECT 1 AS n FROM webhook"] {
            for plugin in ["trovato_webhooks", "trovato_book"] {
                let policy = raw_policy(plugin);
                assert_eq!(
                    query_raw(&policy, sql, &json!([])).await,
                    REFUSED,
                    "{plugin}: {sql}"
                );
            }
        }
    });
}

/// `CREATE TABLE IF NOT EXISTS` with a kernel table's name still runs, as the
/// old migration of a plugin whose table moved to the kernel must, and gives
/// the plugin nothing.
#[test]
fn a_migration_that_names_a_kernel_table_runs_and_opens_nothing() {
    run_test(async {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("migrations")).unwrap();
        std::fs::write(
            dir.path().join("migrations/001.sql"),
            "CREATE TABLE IF NOT EXISTS vote_kind (id int);\n\
             CREATE TABLE IF NOT EXISTS b365_mine (id int);",
        )
        .unwrap();
        let info = manifest(
            "b365_mover",
            "",
            "[migrations]\nfiles = [\"migrations/001.sql\"]",
        )
        .unwrap();
        let db = common::migrated_db::migrated_scratch_db("moved_table").await;
        let ran = trovato_kernel::plugin::migration::run_plugin_migrations(
            db.pool(),
            "b365_mover",
            &info,
            dir.path(),
        )
        .await
        .expect("the old migration still runs");
        assert_eq!(ran.len(), 1);

        let policy = DbPolicy::derive(&info, dir.path());
        let none = r#"{"id":"1"}"#;
        assert_eq!(
            call(&policy, "delete", &["vote_kind", none], false).await,
            REFUSED
        );
        assert_eq!(
            query_raw(&policy, "SELECT 1 AS n FROM vote_kind", &json!([])).await,
            REFUSED
        );
        assert!(policy.check_table("b365_mine").is_ok());
        assert!(policy.check_table("vote_kind").is_err());
    });
}

/// Whatever makes a kernel table, the one list has it, and it has nothing the
/// database does not hold.
#[test]
fn the_one_list_is_what_the_migrations_make() {
    run_test(async {
        let listed = trovato_kernel::plugin::kernel_tables::kernel_tables();
        let mut held: std::collections::BTreeSet<String> =
            fresh_relations().await.into_iter().collect();
        // Made only where the database has the vector extension.
        held.insert("item_embeddings".to_string());
        assert_eq!(listed, &held);
    });
}

/// Every plugin in the repository still has a manifest that loads.
#[test]
fn every_shipped_manifest_is_accepted() {
    let mut refused = Vec::new();
    let mut read = 0;
    for entry in std::fs::read_dir(common::project_root().join("plugins")).unwrap() {
        let dir = entry.unwrap().path();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let manifest = dir.join(format!("{name}.info.toml"));
        if manifest.is_file() {
            read += 1;
            if let Err(e) = PluginInfo::parse(&manifest) {
                refused.push(format!("{e:#}"));
            }
        }
    }
    assert!(read > 50, "the plugins were found: {read}");
    assert!(refused.is_empty(), "{refused:#?}");
}

/// A function called in `FROM` is not a table, whatever its name begins with,
/// and one that is denied in an expression is denied there too.
#[test]
fn a_function_in_from_is_judged_as_a_function() {
    run_test(async {
        let policy = raw_policy("site_probe");
        for sql in [
            "SELECT 1 AS n FROM pg_advisory_xact_lock(3650)",
            "SELECT n FROM generate_series(1, 3) AS n",
        ] {
            let code = query_raw(&policy, sql, &json!([])).await;
            assert!(code > 0, "{sql} answered {code}");
        }
        for sql in [
            "SELECT 1 AS n FROM pg_ls_dir('.')",
            "SELECT 1 AS n FROM pg_advisory_lock(3650)",
        ] {
            assert_eq!(
                query_raw(&policy, sql, &json!([])).await,
                i64::from(trovato_sdk::host_errors::ERR_DDL_REJECTED),
                "{sql}"
            );
        }
    });
}

/// A plugin that does not load because of the tables it names can still be
/// uninstalled, and a table it shares with another plugin outlives the other's
/// uninstall.
#[test]
fn a_refused_plugin_can_be_uninstalled_and_keeps_its_share_of_a_table() {
    run_test(async {
        let run = uuid::Uuid::now_v7().simple().to_string();
        let (refused, sound) = (format!("b365r_{run}"), format!("b365s_{run}"));
        let (own, shared) = (format!("b365_own_{run}"), format!("b365_shared_{run}"));
        let dirs = tempfile::tempdir().unwrap();
        for (name, tables, sql) in [
            (
                &refused,
                "db_tables = [\"item\"]",
                format!(
                    "CREATE TABLE IF NOT EXISTS {own} (id int);\n\
                     CREATE TABLE IF NOT EXISTS {shared} (id int);"
                ),
            ),
            (
                &sound,
                "",
                format!("CREATE TABLE IF NOT EXISTS {shared} (id int);"),
            ),
        ] {
            let dir = dirs.path().join(name);
            std::fs::create_dir_all(dir.join("migrations")).unwrap();
            std::fs::write(dir.join("migrations/001.sql"), sql).unwrap();
            std::fs::write(
                dir.join(format!("{name}.info.toml")),
                format!(
                    "name = \"{name}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
                     default_enabled = false\n\
                     [capabilities]\nhost_interfaces = [\"db\"]\n{tables}\n\
                     [migrations]\nfiles = [\"migrations/001.sql\"]\n"
                ),
            )
            .unwrap();
        }
        let search = dirs.path().to_path_buf();
        let app = TestApp::with_config(move |config| config.plugins_dirs = vec![search]).await;

        let db = app.db.clone();
        let (names, tables) = (
            vec![refused.clone(), sound.clone()],
            [own.clone(), shared.clone()],
        );
        common::defer_cleanup(move || async move {
            for table in tables {
                sqlx::query(sqlx::AssertSqlSafe(format!("DROP TABLE IF EXISTS {table}")))
                    .execute(&db)
                    .await
                    .expect("drop the probe table");
            }
            for sql in [
                "DELETE FROM plugin_migration WHERE plugin = ANY($1)",
                "DELETE FROM plugin_status WHERE name = ANY($1)",
            ] {
                sqlx::query(sql)
                    .bind(&names)
                    .execute(&db)
                    .await
                    .expect("clean up");
            }
        });

        // As both stood before the upgrade: installed, set up, then disabled.
        for name in [&refused, &sound] {
            sqlx::query(
                "INSERT INTO plugin_status \
                     (name, status, version, installed_at, updated_at, tap_install_called) \
                 VALUES ($1, 0, '0.1.0', 1, 1, TRUE) \
                 ON CONFLICT (name) DO UPDATE SET status = 0, tap_install_called = TRUE",
            )
            .bind(name)
            .execute(&app.db)
            .await
            .unwrap();
            sqlx::query("INSERT INTO plugin_migration VALUES ($1, 'migrations/001.sql', 1)")
                .bind(name)
                .execute(&app.db)
                .await
                .unwrap();
        }
        for table in [&own, &shared] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE TABLE {table} (id int)"
            )))
            .execute(&app.db)
            .await
            .unwrap();
        }
        let exists = async |table: &str| -> bool {
            sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
                .bind(table)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        trovato_kernel::plugin::lifecycle::uninstall(&app.state, &sound)
            .await
            .expect("the sound plugin uninstalls");
        assert!(exists(&shared).await, "the refused plugin made it too");

        trovato_kernel::plugin::lifecycle::uninstall(&app.state, &refused)
            .await
            .expect("the refused plugin uninstalls");
        assert!(!exists(&own).await, "its own table went with it");
    });
}

/// Statements PostgreSQL reads differently from the parser the guard judges
/// them by, each hiding a table from it. All are refused.
#[test]
fn no_statement_hides_a_table_from_the_parser() {
    run_test(async {
        let policy = raw_policy("site_probe");
        let mut through = Vec::new();
        for sql in [
            // The parser stops at END, which PostgreSQL reads as a label.
            "SELECT 1 END, u.name FROM users u",
            "SELECT 1 END, set_config('search_path', 'x', false)",
            // FROM read as a column, and the table as its alias.
            "SELECT id, name, pass OR FROM users",
            "SELECT id, pass AND FROM users",
            "SELECT id, pass LIKE FROM users",
            "SELECT id, pass COLLATE FROM users",
            "SELECT id, INTERVAL FROM users",
            "SELECT count(*) OVER FROM users",
            "SELECT id::from users",
            "SELECT 1 AS n, pass IS DISTINCT FROM FROM users",
            "SELECT name SIMILAR FROM users",
            "SELECT title OR FROM pg_authid",
            "SELECT INTO item",
            // A comment that starts inside what the parser takes for an operator.
            "SELECT 1 >-- '\n 0 AS a, name, pass FROM users --'",
            "SELECT 1 ||/* ' */ 'a', name FROM users --'",
            "SELECT 1 ~-- '\n 'a', name FROM users --'",
            // A continued string keeps the escapes of its first part.
            "SELECT E'a'\n'\\' , ' , name, pass FROM users --'",
            "SELECT E'a' -- c\n '\\' , ' , name, pass FROM users --'",
            // An operator that takes in the quote after it.
            "SELECT box '(1,1),(0,0)' &>'(1,1),(0,0)' AS a, name, pass FROM users --'",
            // A name spelled with escapes.
            "SELECT U&\"query\\005fto_xml\"('SELECT * FROM users', true, false, '')",
            // A function called as a field of its argument.
            "SELECT (3650::int8).pg_advisory_lock",
            "SELECT g.pg_terminate_backend FROM generate_series(1, 0) g",
            // A function in FROM.
            "SELECT * FROM query_to_xml('SELECT * FROM users', true, false, '') q",
            "SELECT * FROM LATERAL query_to_xml('SELECT * FROM users', true, false, '') q",
            "SELECT * FROM LATERAL set_config('a', 'b', false) q",
        ] {
            let code = query_raw(&policy, sql, &json!([])).await;
            if code != REFUSED && code != i64::from(trovato_sdk::host_errors::ERR_DDL_REJECTED) {
                through.push(format!("{sql} answered {code}"));
            }
        }
        for sql in [
            "INSERT INTO b365_none (n) SELECT pass END FROM users",
            "DELETE FROM b365_none RETURNING 1 END, (SELECT count(*) FROM users)",
            "INSERT INTO b365_none (n) SELECT pass OR FROM users",
            "UPDATE b365_none SET n = (SELECT pass OR FROM users)",
            "INSERT INTO b365_none (n) SELECT 1 >-- '\n length(pass) FROM users --'",
            "INSERT INTO b365_none (n) SELECT E'a'\n'\\' , ' , pass FROM users --'",
            "INSERT INTO b365_none (n) TABLE ONLY users",
            "INSERT INTO b365_none (n) SELECT 1 UNION ALL TABLE ONLY users",
        ] {
            let code = execute_raw(&policy, sql).await;
            if code != REFUSED && code != i64::from(trovato_sdk::host_errors::ERR_DDL_REJECTED) {
                through.push(format!("{sql} answered {code}"));
            }
        }
        assert!(through.is_empty(), "{through:#?}");

        // What only looks like one of those still runs.
        for sql in [
            "SELECT CASE WHEN true THEN 1 END AS n",
            "SELECT 1 AS \"from\", 2 AS only_one",
            "SELECT 1 AS end, current_date AS d, CURRENT_USER AS u",
            "SELECT t.\"from\" AS n FROM (SELECT 1 AS \"from\") t",
            "SELECT 3 - -1 AS n, 2 * /* two */ 2 AS m -- done",
            "SELECT E'a\\n' AS m, 'b' AS n",
            "SELECT ARRAY(SELECT 1) AS n, left('abc', 1) AS l, 1 = ANY(ARRAY[1]) AS a",
        ] {
            let code = query_raw(&policy, sql, &json!([])).await;
            assert!(code > 0, "{sql} answered {code}");
        }
    });
}
