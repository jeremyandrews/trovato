#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The migration that makes administrator a role (BG94), on a fixture.
//!
//! A scratch database is migrated to the release before it and filled with an
//! `is_admin` account, a second one, an ordinary account holding a role and one
//! holding nothing, plus a hosted network with one site and an account of that
//! site. It is then migrated on. Every account's effective permissions must be
//! the same before and after: the two administrators hold the `administrator`
//! role and the column is gone, everyone else holds exactly what they held,
//! and the two media permissions the files move (BG15f) gives a role that
//! writes content. The table of before and after is printed (`--nocapture`).
//!
//! Requires Postgres (a user allowed to create a database). Touches no other
//! database, and drops the scratch one when it ends.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::PathBuf;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

/// The version of the migration under test.
const MINE: i64 = 20261231003800;
const NETWORK: &str = "0193a5a0-0001-7000-8000-000000000001";
const SITE: &str = "11111111-0000-7000-8000-0000000000a1";

fn migrations_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations")
}

async fn migrator_before(limit: Option<i64>) -> Migrator {
    let mut migrator = Migrator::new(migrations_dir().as_path()).await.unwrap();
    if let Some(limit) = limit {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < limit)
                .cloned()
                .collect(),
        );
    }
    migrator
}

fn url_for(database: &str) -> String {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let (head, _) = url.rsplit_once('/').expect("a database url");
    format!("{head}/{database}")
}

#[tokio::test]
async fn every_is_admin_account_becomes_an_administrator_role_holder() {
    trovato_test_utils::env::load_dotenv();
    let admin = PgPool::connect(&url_for("postgres"))
        .await
        .expect("connect");
    let database = format!("bg94_mig_{}", Uuid::now_v7().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .expect("create the scratch database");
    let name = database.clone();
    let outcome = tokio::spawn(async move { run(&name, Existing::None).await }).await;
    let mut others = Vec::new();
    for existing in [Existing::Benign, Existing::Conflicting] {
        let other = format!("bg94_mig_{}", Uuid::now_v7().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {other}")))
            .execute(&admin)
            .await
            .expect("create a scratch database");
        let name = other.clone();
        others.push(tokio::spawn(async move { run(&name, existing).await }).await);
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {other} WITH (FORCE)"
        )))
        .execute(&admin)
        .await
        .ok();
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {database} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .ok();
    for outcome in std::iter::once(outcome).chain(others) {
        if let Err(error) = outcome {
            std::panic::resume_unwind(error.into_panic());
        }
    }
}

/// What an account may do, as the old and the new model each state it.
#[derive(Debug, PartialEq, Eq)]
struct Effective {
    everything: bool,
    from_roles: BTreeSet<String>,
}

async fn role_permissions(pool: &PgPool, user: &str) -> BTreeSet<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT rp.permission FROM users u JOIN user_roles ur ON ur.user_id = u.id \
         JOIN role_permissions rp ON rp.role_id = ur.role_id WHERE u.name = $1 \
         AND u.tenant_id = $2::uuid",
    )
    .bind(user)
    .bind(NETWORK)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// A role already named `administrator` before the migration.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Existing {
    /// None: the migration creates it.
    None,
    /// One whose only member is an administrator: reused, given the property.
    Benign,
    /// One with a member who is not an administrator: left alone, so nobody
    /// is promoted, and the administrators get a new role.
    Conflicting,
}

async fn run(database: &str, existing: Existing) {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url_for(database))
        .await
        .expect("connect to the scratch database");
    migrator_before(Some(MINE))
        .await
        .run(&pool)
        .await
        .expect("the earlier migrations");

    for sql in [
        format!(
            "INSERT INTO tenant (id, name, machine_name, status, created, data) VALUES \
             ('{SITE}', 'site', 'site', TRUE, 0, '{{}}')"
        ),
        "INSERT INTO users (id, name, pass, mail, is_admin) VALUES \
         ('aaaaaaaa-0000-7000-8000-000000000001', 'boss', 'x', 'boss@x.test', TRUE), \
         ('aaaaaaaa-0000-7000-8000-000000000002', 'deputy', 'x', 'deputy@x.test', TRUE), \
         ('aaaaaaaa-0000-7000-8000-000000000003', 'editor', 'x', 'editor@x.test', FALSE), \
         ('aaaaaaaa-0000-7000-8000-000000000004', 'plain', 'x', 'plain@x.test', FALSE)"
            .to_string(),
        format!(
            "INSERT INTO users (id, name, pass, mail, is_admin, tenant_id) VALUES \
             ('aaaaaaaa-0000-7000-8000-000000000005', 'siteger', 'x', 'siteger@x.test', FALSE, '{SITE}'), \
             ('aaaaaaaa-0000-7000-8000-000000000006', 'siteadmin', 'x', 'siteadmin@x.test', TRUE, '{SITE}')"
        ),
        "INSERT INTO roles (id, name) VALUES ('cccccccc-0000-7000-8000-000000000001', 'editor role')"
            .to_string(),
        "INSERT INTO role_permissions (role_id, permission) VALUES \
         ('cccccccc-0000-7000-8000-000000000001', 'edit any content')"
            .to_string(),
        "INSERT INTO user_roles (user_id, role_id) VALUES \
         ('aaaaaaaa-0000-7000-8000-000000000003', 'cccccccc-0000-7000-8000-000000000001')"
            .to_string(),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .expect("seed");
    }
    if existing != Existing::None {
        // A role already named `administrator`, not an administrator role,
        // holding one grant and one member.
        // The benign case is held by `deputy` (an administrator), the
        // conflicting one by `plain` (not).
        let member = if existing == Existing::Benign { 2 } else { 4 };
        for sql in [
            "INSERT INTO roles (id, name) VALUES ('dddddddd-0000-7000-8000-000000000001', 'administrator')".to_string(),
            "INSERT INTO role_permissions (role_id, permission) VALUES \
             ('dddddddd-0000-7000-8000-000000000001', 'access content')".to_string(),
            format!("INSERT INTO user_roles (user_id, role_id) VALUES \
             ('aaaaaaaa-0000-7000-8000-00000000000{member}', 'dddddddd-0000-7000-8000-000000000001')"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&pool)
                .await
                .expect("seed the existing role");
        }
    }

    // Before: the flag says everything; a role says what it grants.
    let mut before = Vec::new();
    for name in ["boss", "deputy", "editor", "plain"] {
        let everything: bool = sqlx::query_scalar(
            "SELECT is_admin FROM users WHERE name = $1 AND tenant_id = $2::uuid",
        )
        .bind(name)
        .bind(NETWORK)
        .fetch_one(&pool)
        .await
        .unwrap();
        before.push((
            name,
            Effective {
                everything,
                from_roles: role_permissions(&pool, name).await,
            },
        ));
    }

    migrator_before(None)
        .await
        .run(&pool)
        .await
        .expect("the migration under test");

    let column: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_name = 'users' AND column_name = 'is_admin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(column, 0, "users.is_admin is dropped");

    let admin_roles: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM roles WHERE is_admin ORDER BY name")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        admin_roles.len(),
        1,
        "exactly one role gives every permission"
    );
    let (admin_role_id, admin_role_name) = admin_roles[0].clone();
    let existing_id = Uuid::parse_str("dddddddd-0000-7000-8000-000000000001").unwrap();
    match existing {
        Existing::None => assert_eq!(admin_role_name, "administrator"),
        Existing::Benign => {
            assert_eq!(admin_role_name, "administrator");
            assert_eq!(admin_role_id, existing_id, "the existing role is reused");
        }
        Existing::Conflicting => {
            assert_eq!(admin_role_name, "site administrator");
            let old_is_admin: bool = sqlx::query_scalar("SELECT is_admin FROM roles WHERE id = $1")
                .bind(existing_id)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert!(
                !old_is_admin,
                "the old role is left as it was, nobody promoted"
            );
        }
    }

    println!("\n{database}: effective permissions, before (main) and after (this branch)");
    println!("{:<8} {:<34} {:<34} equal", "user", "before", "after");
    for (name, was) in &before {
        let holds: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM users u JOIN user_roles ur ON ur.user_id = u.id \
             JOIN roles r ON r.id = ur.role_id WHERE u.name = $1 AND u.tenant_id = $2::uuid \
             AND r.is_admin AND r.tenant_id IS NULL)",
        )
        .bind(*name)
        .bind(NETWORK)
        .fetch_one(&pool)
        .await
        .unwrap();
        let now = Effective {
            everything: holds,
            from_roles: role_permissions(&pool, name)
                .await
                .into_iter()
                // The administrator role grants nothing by listing; what a
                // reused role listed is kept as it was.
                .collect(),
        };
        // An administrator holds everything, so what a role lists on top of that
        // (a reused role's own grant) changes nothing for them.
        let mut expected = was.from_roles.clone();
        if expected.contains("edit any content") {
            expected.extend(["create media", "edit own media"].map(String::from));
        }
        let equal =
            now.everything == was.everything && (now.everything || now.from_roles == expected);
        println!(
            "{:<8} {:<34} {:<34} {}",
            name,
            format!("all={} roles={:?}", was.everything, was.from_roles),
            format!("all={} roles={:?}", now.everything, now.from_roles),
            equal
        );
        assert!(equal, "{name}: {was:?} became {now:?}");
    }

    // The network's administrators hold the role; the site's account holds
    // nothing it did not, and no network administrator role reaches the site.
    let holders: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM user_roles ur JOIN roles r ON r.id = ur.role_id \
         WHERE r.is_admin",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(holders, 2, "boss and deputy, and nobody else");
    let siteger_roles: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM user_roles WHERE user_id = 'aaaaaaaa-0000-7000-8000-000000000005'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(siteger_roles, 0, "a site's account gets no network role");
    let siteadmin_roles: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM user_roles WHERE user_id = 'aaaaaaaa-0000-7000-8000-000000000006'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        siteadmin_roles, 0,
        "a site account that carried the flag is given no network role (it is noted)"
    );

    // Running the file again changes nothing: it is idempotent.
    let again = std::fs::read_to_string(
        migrations_dir().join("20261231003800_incompatible_administrator_role.sql"),
    )
    .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(again))
        .execute(&pool)
        .await
        .expect("the migration runs again without error");
    let holders_again: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM user_roles ur JOIN roles r ON r.id = ur.role_id WHERE r.is_admin",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(holders_again, 2, "a replay changes nothing");

    pool.close().await;
}
