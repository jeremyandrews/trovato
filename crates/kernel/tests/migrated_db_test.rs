#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The databases of `common::migrated_db` are gone once their process is, and
//! those of a killed process once the next one starts.
//!
//! What is under test happens as a process exits, so the test runs its own
//! binary again as the process under test ([`as_child`]) and reads the
//! server's list of databases from outside it. Requires Postgres.

mod common;

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};

use sqlx::{AssertSqlSafe, Connection, PgConnection};

/// Set for a child, to how it ends.
const ROLE: &str = "TROVATO_MIGRATED_DB_TEST_ROLE";
/// What a child prints before the name of its database.
const MARK: &str = "scratch database: ";

/// How many copies a child hands over to be dropped as it exits: more than the
/// four the exit drops at once, so that a thread there takes a second one.
const EXIT_COPIES: i64 = 6;

/// Take a database, and [`EXIT_COPIES`] copied file by file that are dropped
/// only as the process exits (the kind `config_import_test` takes), say the
/// first one's name, and end as `role` says.
async fn as_child(role: &str) {
    let db = common::migrated_db::migrated_scratch_db("child").await;
    for _ in 0..EXIT_COPIES {
        common::migrated_db::migrated_scratch_file_copy("childexit")
            .await
            .drop_at_exit();
    }
    println!("\n{MARK}{}", db.name());
    assert_ne!(role, "fail", "this child fails on purpose");
    // Until the parent closes the pipe, or kills this process.
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

/// A child running this file's one test, and the tag of its run once it has
/// its database.
fn start(role: &str) -> (Child, String) {
    let path = module_path!();
    // Without the crate's own name: the test's name in this target is bare,
    // and has this file's name before it in CI's bundle of targets.
    let test = match path.split_once("::") {
        Some((_, module)) => format!("{module}::no_run_leaves_a_database_behind"),
        None => "no_run_leaves_a_database_behind".to_string(),
    };
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(ROLE, role)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run this binary again");
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let name = out
        .by_ref()
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix(MARK).map(str::to_string))
        .unwrap_or_else(|| panic!("the {role} child ended without a database"));
    // Keep reading, so that the child never writes to a closed pipe.
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    let tag = name.split('_').nth(1).unwrap().to_string();
    (child, tag)
}

/// How many databases the run `tag` has on the server.
async fn count(admin: &mut PgConnection, tag: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM pg_database WHERE starts_with(datname, $1)")
        .bind(format!("trovato_{tag}_"))
        .fetch_one(admin)
        .await
        .unwrap()
}

#[tokio::test]
async fn no_run_leaves_a_database_behind() {
    if let Ok(role) = std::env::var(ROLE) {
        return as_child(&role).await;
    }
    let mut admin = PgConnection::connect(&trovato_test_utils::env::database_url())
        .await
        .unwrap();

    // The template the operator command line tests used to leave, as an old
    // run made it: the id says 2024.
    let former = format!(
        "trovato_cli_migrated_template_01900000{}",
        &uuid::Uuid::now_v7().simple().to_string()[8..]
    );
    sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {former}")))
        .execute(&mut admin)
        .await
        .unwrap();

    let (mut living, living_tag) = start("wait");
    let (mut killed, killed_tag) = start("wait");
    assert_eq!(
        count(&mut admin, &living_tag).await,
        2 + EXIT_COPIES,
        "template and copies"
    );
    assert_eq!(
        count(&mut admin, &killed_tag).await,
        2 + EXIT_COPIES,
        "template and copies"
    );
    killed.kill().unwrap();
    killed.wait().unwrap();
    // The server notices the closed connection in its own time, and until
    // then the killed run still counts as a living one.
    loop {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
             AND granted AND objid = hashtext($1)::oid)",
        )
        .bind(&killed_tag)
        .fetch_one(&mut admin)
        .await
        .unwrap();
        if !held {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // The next run, at once: it clears what the killed one left, leaves the
    // living one alone, and clears its own although it fails.
    let (mut failing, failing_tag) = start("fail");
    assert!(!failing.wait().unwrap().success(), "this child fails");
    assert_eq!(count(&mut admin, &killed_tag).await, 0, "the killed run");
    assert_eq!(count(&mut admin, &failing_tag).await, 0, "the failed run");
    assert_eq!(
        count(&mut admin, &living_tag).await,
        2 + EXIT_COPIES,
        "the living run"
    );
    let former_left: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(&former)
            .fetch_one(&mut admin)
            .await
            .unwrap();
    sqlx::query(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {former}")))
        .execute(&mut admin)
        .await
        .unwrap();
    assert!(!former_left, "a template of the former name");

    drop(living.stdin.take());
    assert!(living.wait().unwrap().success(), "this child passes");
    assert_eq!(count(&mut admin, &living_tag).await, 0, "the passed run");
}
