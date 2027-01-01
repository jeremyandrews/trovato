#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `common::SiteLock`: a turn taken with `hold_while` is the turn of any code
//! that runs inside it, and the advisory lock is free again when it ends. A plugin's
//! status turn (`common::plugin_turns`) is such a lock, and puts the row back.
//!
//! `common::shared_type::SharedContentType`: the last user of a shared content
//! type removes it, and never while another process uses it.

mod common;

use common::shared_type::{SharedContentType, TRY_ADVISORY_SHARED, advisory_session};
use common::{SiteLock, run_test, shared_app};
use sqlx::Connection;

/// A lock of this test's own: a name no other test or process takes, so
/// whether its advisory key is free says what this test did.
fn own_lock() -> &'static SiteLock {
    let name: &'static str = Box::leak(common::owned_name("site_lock_test").into_boxed_str());
    Box::leak(Box::new(SiteLock::new(name)))
}

/// Whether another connection could take the lock's advisory key now; takes
/// it and lets it go again when it could.
async fn free_elsewhere(name: &str) -> bool {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut conn = sqlx::PgConnection::connect(&url).await.expect("connect");
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(name)
        .fetch_one(&mut conn)
        .await
        .expect("try the lock");
    if got {
        sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
            .bind(name)
            .execute(&mut conn)
            .await
            .expect("let the lock go");
    }
    conn.close().await.ok();
    got
}

#[test]
fn a_helper_taking_the_lock_inside_hold_while_runs_on_the_same_turn() {
    run_test(async {
        let lock = own_lock();
        let ran = lock
            .hold_while(async {
                assert!(
                    !free_elsewhere(lock.name()).await,
                    "hold_while holds the advisory lock while its body runs"
                );
                // A helper of the body that takes the same lock, both ways.
                let inner = lock.hold_while(async { "inner" }).await;
                lock.hold().await;
                inner
            })
            .await;
        assert_eq!(ran, "inner");
        assert!(
            free_elsewhere(lock.name()).await,
            "the advisory lock is free once hold_while returns"
        );
    });
}

#[test]
fn hold_after_hold_while_takes_a_turn_of_its_own() {
    run_test(async {
        let lock = own_lock();
        lock.hold_while(async {}).await;
        lock.hold().await;
        assert!(
            !free_elsewhere(lock.name()).await,
            "a hold after hold_while returned takes the advisory lock again"
        );
    });
}

#[test]
fn hold_shared_while_holds_the_key_shared_and_lets_it_go() {
    run_test(async {
        let lock = own_lock();
        let ran = lock
            .hold_shared_while(async {
                assert!(
                    !free_elsewhere(lock.name()).await,
                    "a reader holds the advisory key while its body runs"
                );
                // A nested read, and a nested hold of the same turn's mode.
                lock.hold_shared_while(async { "inner" }).await
            })
            .await;
        assert_eq!(ran, "inner");
        assert!(
            free_elsewhere(lock.name()).await,
            "the advisory key is free once the body returns"
        );
        // Taking it for writing afterwards works: the shared record is gone.
        lock.hold_while(async {}).await;
    });
}

#[test]
fn an_exclusive_request_inside_hold_shared_while_is_rejected_not_deadlocked() {
    run_test(async {
        let lock = own_lock();
        let nested = tokio::spawn(async move {
            lock.hold_shared_while(async {
                lock.hold_while(async {}).await;
            })
            .await;
        });
        let err = nested.await.expect_err("the upgrade panics");
        assert!(err.is_panic());
        // The record went with the unwind: the lock can be taken alone now.
        lock.hold_while(async {}).await;
        assert!(free_elsewhere(lock.name()).await);
    });
}

/// The stored status of `plugin`, `None` without a row.
async fn status_of(db: &sqlx::PgPool, plugin: &str) -> Option<i16> {
    sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
        .bind(plugin)
        .fetch_optional(db)
        .await
        .expect("read the plugin status")
}

/// Two apps built at once each enable a plugin and put its row back: whatever
/// the row was (absent, off or on), it is that again when both are done, and
/// neither build ever sees the plugin off after enabling it.
#[test]
fn builds_that_enable_a_plugin_at_once_leave_its_row_as_it_was() {
    run_test(async {
        let db = common::shared_app().await.db.clone();
        for was in [None, Some(0_i16), Some(1_i16)] {
            // A name of this test's own: no plugin has it, so nothing loads it.
            let plugin: &'static str =
                Box::leak(common::owned_name("plugin_turns_test").into_boxed_str());
            let cleanup = db.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(plugin)
                    .execute(&cleanup)
                    .await;
            });
            if let Some(status) = was {
                trovato_kernel::plugin::status::install_plugin(&db, plugin, "1.0.0")
                    .await
                    .unwrap();
                trovato_kernel::plugin::status::set_status(&db, plugin, status)
                    .await
                    .unwrap();
            }
            let builds: Vec<_> = (0..2)
                .map(|_| {
                    let (handle, db) = (common::shared_runtime_handle(), db.clone());
                    // As a target builds its app: on a thread of its own.
                    std::thread::spawn(move || {
                        handle.block_on(common::plugin_turns::in_plugin_status_turns_put_back(
                            &[plugin],
                            async {
                                trovato_kernel::plugin::status::install_plugin(
                                    &db, plugin, "1.0.0",
                                )
                                .await
                                .unwrap();
                                for _ in 0..20 {
                                    tokio::task::yield_now().await;
                                    assert_eq!(status_of(&db, plugin).await, Some(1));
                                }
                            },
                        ));
                    })
                })
                .collect();
            for build in builds {
                build.join().expect("a build saw its plugin off");
            }
            assert_eq!(status_of(&db, plugin).await, was, "the row as it was");
        }
    });
}

/// `boot_with_plugins_enabled` and the targets that take its lock themselves
/// (`plugin_turns::PLUGIN_BOOT_ADVISORY_KEY`) use one advisory key.
#[test]
fn the_boot_lock_has_one_key() {
    let fixture = include_str!("../../kernel-test-common/src/lib.rs");
    let literal = fixture
        .split("const BOOT_PLUGIN_LOCK: i64 = 0x")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .expect("the boot helper's key")
        .replace('_', "");
    assert_eq!(
        i64::from_str_radix(&literal, 16).expect("a hexadecimal key"),
        common::plugin_turns::PLUGIN_BOOT_ADVISORY_KEY
    );
}

/// Whether the database holds the content type `name`.
async fn type_is_stored(app: &common::TestApp, name: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item_type WHERE type = $1)")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("look for the type")
}

/// Another process's use of a shared type is a session that holds the type's
/// advisory lock shared, as this test's second session does.
#[test]
fn a_shared_content_type_goes_with_its_last_user_in_any_process() {
    run_test(async {
        let app = shared_app().await;
        // The column holds 32 characters.
        let name: &'static str =
            Box::leak(format!("b575cg_{}", &common::owned_name("")[13..]).into_boxed_str());
        let shared = SharedContentType::shared_type_named(name, "B575cg shared");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(name)
                .execute(&db)
                .await
                .expect("remove the type");
        });

        // Two users here: the first to go leaves the type to the second.
        shared.take_type(app).await;
        shared.take_type(app).await;
        assert!(type_is_stored(app, name).await, "the first user makes it");
        assert!(
            app.state.content_types().exists(name),
            "the app knows the type"
        );
        shared.give_type_back(&app.state).await;
        assert!(type_is_stored(app, name).await, "a user is left here");
        assert!(
            !free_elsewhere(name).await,
            "a process that uses the type holds its lock"
        );

        // Another process holds the type as the last user here goes.
        let mut other = advisory_session().await;
        let held: bool = sqlx::query_scalar(TRY_ADVISORY_SHARED)
            .bind(name)
            .fetch_one(&mut other)
            .await
            .expect("ask for the lock");
        assert!(held, "two processes use the type at once");
        shared.give_type_back(&app.state).await;
        assert!(
            type_is_stored(app, name).await,
            "the last user here leaves the type to the other process"
        );

        // It lets go, and the last user of a later test here removes the type.
        sqlx::query("SELECT pg_advisory_unlock_shared(hashtextextended($1, 0))")
            .bind(name)
            .execute(&mut other)
            .await
            .expect("let the lock go");
        shared.take_type(app).await;
        shared.give_type_back(&app.state).await;
        assert!(
            !type_is_stored(app, name).await,
            "nobody uses the type any more"
        );
        assert!(
            !app.state.content_types().exists(name),
            "the app no longer lists a type that is gone"
        );
        assert!(
            free_elsewhere(name).await,
            "and nobody holds its lock any more"
        );
        other.close().await.ok();
    });
}

/// A shared type that the app's registry refuses, or whose row an item still
/// keeps, fails the test that asked rather than passing unnoticed.
#[test]
fn a_shared_content_type_says_what_it_could_not_do() {
    run_test(async {
        let app = shared_app().await;
        let name: &'static str =
            Box::leak(format!("b575cg_{}", &common::owned_name("")[13..]).into_boxed_str());
        let shared: &'static SharedContentType = Box::leak(Box::new(
            SharedContentType::shared_type_named(name, "B575cg refused"),
        ));
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            for remove in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                sqlx::query(remove)
                    .bind(name)
                    .execute(&db)
                    .await
                    .expect("remove what the test made");
            }
        });

        let refused = tokio::spawn(async move {
            shared
                .use_type_with_settings(app, serde_json::json!({ "fields": [], "rules": 1 }))
                .await;
        })
        .await;
        assert!(refused.is_err(), "the registry takes no such rules");
        shared.give_type_back(&app.state).await;
        assert!(!type_is_stored(app, name).await, "the last user is gone");

        shared.take_type(app).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed) \
             VALUES ($1, $2, 'left behind', $3, 1, 1, 1)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(name)
        .bind(uuid::Uuid::nil())
        .execute(&app.db)
        .await
        .expect("leave an item of the type");
        let kept = tokio::spawn(async move { shared.give_type_back(&app.state).await }).await;
        assert!(kept.is_err(), "an item keeps the row");
        assert!(type_is_stored(app, name).await, "the row is still there");
        assert!(free_elsewhere(name).await, "its lock is not");
    });
}

/// Set for the child of [`on_own_database`].
const ON_OWN_DATABASE: &str = "TROVATO_SITE_LOCK_TEST_ON_OWN_DATABASE";

/// Run the test `name` of this file again, as a child whose `DATABASE_URL` is a
/// migrated database no other process uses.
async fn on_own_database(name: &str) {
    let db = common::migrated_db::migrated_scratch_db("site_lock").await;
    // CI's bundle of targets has this file's name before the test's.
    let test = match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{name}"),
        None => name.to_string(),
    };
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env("DATABASE_URL", db.url())
        .env(ON_OWN_DATABASE, "1")
        .output()
        .expect("run this binary again");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(child.status.success(), "{said}");
    assert!(said.contains("1 passed"), "the child ran the test: {said}");
}

/// The state of the fixture's session once it has asked, after `since`, for the
/// advisory lock that `holder` has: `idle` between two asks, `idle in
/// transaction` when they share one, `active` when it waits in a statement.
///
/// A session that asked last and has no advisory lock was refused. On a database
/// of the test's own only `holder` has one to refuse it.
async fn state_of_waiter(
    watcher: &mut sqlx::PgConnection,
    holder: i32,
    since: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>,
) -> String {
    // Only a fixture that never asks comes near the limit.
    for _ in 0..1200 {
        let state = sqlx::query_scalar(
            "SELECT state FROM pg_stat_activity \
             WHERE datname = current_database() AND pid NOT IN (pg_backend_pid(), $1) \
               AND query LIKE 'SELECT pg\\_%advisory%lock($1)' AND query_start > $2 \
               AND (state LIKE 'idle%' OR wait_event = 'advisory') \
               AND NOT EXISTS (SELECT FROM pg_locks l WHERE l.pid = pg_stat_activity.pid \
                               AND l.locktype = 'advisory' AND l.granted)",
        )
        .bind(holder)
        .bind(since)
        .fetch_optional(&mut *watcher)
        .await
        .unwrap();
        if let Some(state) = state {
            return state;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the fixture never asked for its lock");
}

/// What to say of an index build that ended in `error` while `what` waited, when
/// `in_the_way` were the last sessions seen blocking it. It was held up only if
/// it ran out of time and some session was: a statement can be cancelled, or be
/// slow, with nothing in its way.
fn build_failure(what: &str, error: &sqlx::Error, in_the_way: &[String]) -> String {
    // query_canceled, which the statement timeout raises.
    let cancelled = error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "57014");
    let how = if cancelled && !in_the_way.is_empty() {
        "was held up"
    } else {
        "failed"
    };
    format!("the index build {how} while {what} waited: {error}; last in its way: {in_the_way:?}")
}

/// A build that runs out of time with nothing in its way, or fails in another
/// way, is not said to have been held up.
#[test]
fn a_build_is_held_up_only_by_a_session_in_its_way() {
    run_test(async {
        let mut session = advisory_session().await;
        sqlx::query("SET statement_timeout = '50ms'")
            .execute(&mut session)
            .await
            .unwrap();
        let timed_out = sqlx::query("SELECT pg_sleep(600)")
            .execute(&mut session)
            .await
            .unwrap_err();
        let other = sqlx::query("SELECT 1 / 0")
            .execute(&mut session)
            .await
            .unwrap_err();
        session.close().await.ok();
        let blocker = ["pid 1, idle in transaction".to_string()];

        assert!(build_failure("it", &timed_out, &blocker).contains("held up"));
        for said in [
            build_failure("it", &timed_out, &[]),
            build_failure("it", &other, &blocker),
        ] {
            assert!(!said.contains("held up"), "{said}");
        }
        assert!(build_failure("it", &other, &[]).contains("division by zero"));
    });
}

/// Whoever waits for a lock that is held while an app boots, or while a
/// plugin's tables are made, holds no snapshot: the audit log plugin builds its
/// index with `CREATE INDEX CONCURRENTLY`, which waits for every older one, and
/// two copies of one target on a fresh database would wait for each other.
///
/// The build waits for an older snapshot of any session in its database, so the
/// test runs again as a child on a database of its own, where only the fixtures
/// can have one.
#[test]
fn a_waiting_fixture_does_not_hold_up_an_index() {
    if std::env::var_os(ON_OWN_DATABASE).is_none() {
        run_test(on_own_database(
            "a_waiting_fixture_does_not_hold_up_an_index",
        ));
        return;
    }
    run_test(async {
        let app = shared_app().await;
        let name = common::owned_name("s26_fixture_lock");
        let table = common::owned_name("s26_lock").replace('-', "_");
        let named: i64 = sqlx::query_scalar("SELECT hashtextextended($1, 0)")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let (db, dropped) = (app.db.clone(), table.clone());
        common::defer_cleanup(move || async move {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP TABLE IF EXISTS {dropped}"
            )))
            .execute(&db)
            .await
            .expect("drop the table");
        });
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE TABLE {table} (x INT)")))
            .execute(&app.db)
            .await
            .unwrap();
        type Wait = Box<dyn FnOnce() + Send>;
        let runtime = common::shared_runtime_handle();
        let boots = runtime.clone();
        let db = app.db.clone();
        let waits: [(&str, i64, Wait); 3] = [
            (
                "hold_across_processes",
                named,
                Box::new(move || runtime.block_on(common::hold_across_processes(&db, &name))),
            ),
            (
                "ensure_plugin_tables",
                common::TRANSLATION_MIGRATION_LOCK,
                Box::new(move || common::ensure_plugin_tables(app, "trovato_audit_log")),
            ),
            (
                "boot_with_plugins_enabled",
                common::plugin_turns::PLUGIN_BOOT_ADVISORY_KEY,
                Box::new(move || {
                    boots.block_on(common::boot_with_plugins_enabled(&[], |_| {}));
                }),
            ),
        ];
        let mut watcher = trovato_test_utils::login_role::activity_watcher(&app.db).await;
        let mut failures = Vec::new();
        for (n, (what, key, wait)) in waits.into_iter().enumerate() {
            let mut holder = advisory_session().await;
            common::wait_for_key(&mut holder, key).await;
            let (holder_pid, since) = sqlx::query_as("SELECT pg_backend_pid(), clock_timestamp()")
                .fetch_one(&mut holder)
                .await
                .unwrap();
            let waiter = std::thread::spawn(wait);
            // A build is held up only when it meets the snapshot of one ask, so
            // a transaction around the asks is a fault whether this one is or not.
            let state = state_of_waiter(&mut watcher, holder_pid, since).await;
            if state.starts_with("idle in transaction") {
                failures.push(format!("{what} waits in an open transaction"));
            }
            let mut builder = advisory_session().await;
            // The server ends the build, so a red run leaves none waiting.
            sqlx::query("SET statement_timeout = '10s'")
                .execute(&mut builder)
                .await
                .unwrap();
            let builder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut builder)
                .await
                .unwrap();
            let mut in_the_way: Vec<String> = Vec::new();
            let built = {
                let build = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "CREATE INDEX CONCURRENTLY {table}_{n} ON {table} (x)"
                )))
                .execute(&mut builder);
                tokio::pin!(build);
                loop {
                    tokio::select! {
                        built = &mut build => break built,
                        () = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
                    }
                    let now: Vec<String> = sqlx::query_scalar(
                        "SELECT concat_ws(', ', 'pid ' || pid, state, \
                                          'in a transaction for ' || (clock_timestamp() - xact_start), \
                                          query) \
                         FROM unnest(pg_blocking_pids($1)) AS blocking (pid) \
                         JOIN pg_stat_activity USING (pid)",
                    )
                    .bind(builder_pid)
                    .fetch_all(&mut watcher)
                    .await
                    .unwrap();
                    if !now.is_empty() {
                        in_the_way = now;
                    }
                }
            };
            if let Err(error) = built {
                failures.push(build_failure(what, &error, &in_the_way));
            }
            holder.close().await.unwrap();
            builder.close().await.unwrap();
            waiter.join().expect("the waiter goes on");
        }
        watcher.close().await.ok();
        assert!(failures.is_empty(), "{failures:#?}");
    });
}
