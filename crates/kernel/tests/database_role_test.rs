#![allow(clippy::unwrap_used, clippy::expect_used)]
//! In CI the tests connect as a production kernel does: as a role that is no
//! superuser and cannot become one, and whose temporary files have a limit.
//!
//! A superuser passes every privilege check, so a kernel or a test that needs
//! one works in CI and fails on a real site. `docker/postgres/init` makes the
//! role; `scripts/ci-database-role.sh` runs it in CI and checks every job.

use sqlx::{Connection, PgConnection};

/// Outside CI the answer is printed and nothing fails: a database that
/// `docker-compose.yml` made before the role was split still connects as a
/// superuser, and keeps working (`UPGRADING.md`).
#[tokio::test]
async fn ci_connects_as_a_role_that_is_no_superuser() {
    let mut conn = PgConnection::connect(&trovato_test_utils::env::database_url())
        .await
        .expect("connect as the role of DATABASE_URL");
    // The role that logged in may be another than the one it acts as
    // (`ALTER ROLE ... SET role`), and a member of a superuser can become it. So can
    // a role that makes roles, or one that may run programs on the server; the others
    // here see or do more than an owner. Every owner of a database is a member of
    // pg_database_owner.
    let (session, current, superusers): (String, String, Vec<String>) = sqlx::query_as(
        "SELECT session_user::text, current_user::text, \
                ARRAY(SELECT rolname::text FROM pg_roles \
                      WHERE (rolsuper OR rolcreaterole OR rolreplication OR rolbypassrls \
                             OR (rolname ^@ 'pg_' AND rolname <> 'pg_database_owner')) \
                      AND (pg_has_role(session_user, oid, 'MEMBER') \
                           OR pg_has_role(current_user, oid, 'MEMBER')))",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    let temp_file_limit: String = sqlx::query_scalar("SHOW temp_file_limit")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    println!(
        "logged in as {session}, acting as {current}; superusers and server roles it can act as: {superusers:?}; \
         temp_file_limit {temp_file_limit}"
    );
    if std::env::var_os("CI").is_none() {
        return;
    }
    assert!(
        superusers.is_empty(),
        "{session}, acting as {current}, can act as the superusers or server roles {superusers:?}: \
         run scripts/ci-database-role.sh in this job and connect as the role it makes"
    );
    assert_ne!(
        temp_file_limit, "-1",
        "{session} has no temp_file_limit: run scripts/ci-database-role.sh in this job"
    );
}

/// A scratch database goes with its test also while something is still connected
/// to it. The role the tests act as may not end that session, only the one that
/// logged in may, and the drop is silent about a refusal: every such test left its
/// database on the server.
#[tokio::test(flavor = "multi_thread")]
async fn a_scratch_database_in_use_is_dropped() {
    let db = trovato_test_utils::ScratchDb::create("role_in_use").await;
    let name = db.name().to_string();
    let mut open = PgConnection::connect(&db.url()).await.unwrap();
    drop(db);
    let mut conn = PgConnection::connect(&trovato_test_utils::env::database_url())
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(&name)
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(left, 0, "{name} is still there");
    assert!(open.ping().await.is_err(), "its session was ended");
}
