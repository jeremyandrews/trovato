#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The migration that gives every role a machine name (BG96), on a fixture.
//!
//! A scratch database is migrated to the release before it and filled with
//! roles whose labels collide once slugged, a role named like a built in one,
//! a site with its own roles, and every stored reference to a role by its
//! label. After the migration each role has a machine name, the duplicate
//! built in role is merged, each reference names a machine name, and no
//! account holds a permission it did not hold before, but for the media
//! permissions the files move (BG15f) gives a role that writes content or
//! holds `access files`.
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
const MINE: i64 = 20261231003401;
const SITE: &str = "11111111-0000-7000-8000-0000000000b1";
const ACCOUNT: &str = "0193a5a0-0001-7000-8000-000000000001";

fn migrations_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations")
}

async fn migrator(limit: Option<i64>) -> Migrator {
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
async fn existing_roles_get_machine_names_and_references_follow() {
    trovato_test_utils::env::load_dotenv();
    let admin = PgPool::connect(&url_for("postgres"))
        .await
        .expect("connect");
    let database = format!("bg96_mig_{}", Uuid::now_v7().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .expect("create the scratch database");
    let name = database.clone();
    let outcome = tokio::spawn(async move { run(&name).await }).await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {database} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .ok();
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

async fn permissions(pool: &PgPool) -> BTreeSet<(String, String)> {
    // What each account holds, off a site and on one: its roles' grants, and the
    // built in authenticated role's (on a site, only its network only ones).
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT u.name, rp.permission FROM users u \
           JOIN user_roles ur ON ur.user_id = u.id \
           JOIN role_permissions rp ON rp.role_id = ur.role_id \
         UNION \
         SELECT u.name, rp.permission FROM users u, role_permissions rp \
          WHERE rp.role_id = '00000000-0000-0000-0000-000000000002' \
            AND u.id <> '00000000-0000-0000-0000-000000000000' \
         UNION \
         SELECT u.name || '@site', rp.permission FROM users u \
           JOIN user_roles ur ON ur.user_id = u.id \
           JOIN role_permissions rp ON rp.role_id = ur.role_id \
         UNION \
         SELECT u.name || '@site', rp.permission FROM users u, role_permissions rp \
          WHERE rp.role_id = '00000000-0000-0000-0000-000000000002' \
            AND NOT site_implicit_role_may_hold(rp.permission) \
            AND u.id <> '00000000-0000-0000-0000-000000000000'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter().collect()
}

async fn run(database: &str) {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url_for(database))
        .await
        .expect("connect to the scratch database");
    migrator(Some(MINE))
        .await
        .run(&pool)
        .await
        .expect("the earlier migrations");

    for sql in [
        format!(
            "INSERT INTO tenant (id, name, machine_name) VALUES ('{SITE}', 'Site', 'bg96_site')"
        ),
        "INSERT INTO roles (id, name, created) VALUES \
         ('22222222-0000-0000-0000-000000000001', 'Content Editor', now() - interval '2 day'), \
         ('22222222-0000-0000-0000-000000000002', 'content-editor', now() - interval '1 day'), \
         ('22222222-0000-0000-0000-000000000003', 'authenticated', now()), \
         ('22222222-0000-0000-0000-000000000004', 'Authenticated User', now()), \
         ('22222222-0000-0000-0000-000000000005', 'Anonymous', now()), \
         ('22222222-0000-0000-0000-000000000006', 'authenticated-user', now()), \
         ('22222222-0000-0000-0000-000000000007', 'authenticated  user', now()), \
         ('22222222-0000-0000-0000-000000000008', 'authenticated.user', now()), \
         ('22222222-0000-0000-0000-000000000009', 'anonymous', now()), \
         ('22222222-0000-0000-0000-00000000000a', 'System', now() - interval '3 day')"
            .to_string(),
        "INSERT INTO role_permissions (role_id, permission) VALUES \
         ('22222222-0000-0000-0000-000000000001', 'edit any content'), \
         ('22222222-0000-0000-0000-000000000002', 'create content'), \
         ('22222222-0000-0000-0000-000000000003', 'access content'), \
         ('22222222-0000-0000-0000-000000000004', 'administer site'), \
         ('00000000-0000-0000-0000-000000000001', 'bg96 anonymous only'), \
         ('22222222-0000-0000-0000-000000000005', 'bg96 anonymous only'), \
         ('22222222-0000-0000-0000-000000000006', 'access content'), \
         ('22222222-0000-0000-0000-000000000007', 'access content'), \
         ('22222222-0000-0000-0000-000000000008', 'access content'), \
         ('22222222-0000-0000-0000-000000000009', 'bg96 extra')"
            .to_string(),
        format!(
            "INSERT INTO users (id, name, pass, mail, tenant_id) VALUES \
             ('33333333-0000-0000-0000-000000000001', 'alice', 'x', 'a@x.test', '{ACCOUNT}'), \
             ('33333333-0000-0000-0000-000000000002', 'bob', 'x', 'b@x.test', '{ACCOUNT}'), \
             ('33333333-0000-0000-0000-000000000003', 'carol', 'x', 'c@x.test', '{SITE}')"
        ),
        "INSERT INTO user_roles (user_id, role_id) VALUES \
         ('33333333-0000-0000-0000-000000000001', '22222222-0000-0000-0000-000000000001'), \
         ('33333333-0000-0000-0000-000000000002', '22222222-0000-0000-0000-000000000004'), \
         ('33333333-0000-0000-0000-000000000002', '22222222-0000-0000-0000-000000000005'), \
         ('33333333-0000-0000-0000-000000000001', '22222222-0000-0000-0000-000000000008')"
            .to_string(),
        "INSERT INTO site_config (key, value) VALUES \
         ('rate_limit.api.content_editor', '7'), \
         ('rate_limit.api.authenticated_user', '9')"
            .to_string(),
        "INSERT INTO group_type (machine_name, label, config, created, changed) VALUES \
         ('club', 'Club', '{\"roles\":[{\"name\":\"member\",\"label\":\"M\",\"scope\":\"insider\",\
          \"site_roles\":[\"authenticated user\",\"authenticated-user\",\"Content Editor\"]}]}', 0, 0), \
         ('solo', 'Solo', '{\"roles\":[{\"name\":\"only\",\"label\":\"O\",\"scope\":\"insider\",\"site_roles\":[\"authenticated  user\"]},{\"name\":\"anon\",\"label\":\"A\",\"scope\":\"outsider\",\"site_roles\":[\"anonymous\"]}]}', 0, 0)"
            .to_string(),
        "INSERT INTO site_config (key, value) VALUES \
         ('upload_limits', '{\"default\":5,\"roles\":{\"Content Editor\":80,\"authenticated user\":20}}'), \
         ('ai_token_budgets', '{\"defaults\":{\"p\":{\"authenticated user\":5000,\"authenticated\":10000,\
          \"anonymous user\":100}}}')"
            .to_string(),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .expect("seed the fixture");
    }
    let before = permissions(&pool).await;

    migrator(None)
        .await
        .run(&pool)
        .await
        .expect("the migration");

    let names: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, machine_name FROM roles WHERE tenant_id IS NULL ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let machine = |label: &str| {
        names
            .iter()
            .find(|(l, _)| l == label)
            .unwrap_or_else(|| panic!("{label} in {names:?}"))
            .1
            .clone()
    };
    assert_eq!(machine("anonymous user"), "anonymous");
    assert_eq!(machine("authenticated user"), "authenticated");
    assert_eq!(machine("Content Editor"), "content_editor");
    assert_eq!(
        machine("content-editor"),
        "content_editor_2",
        "collisions get a suffix"
    );
    assert_eq!(machine("Authenticated User"), "authenticated_user");
    assert!(
        !names
            .iter()
            .any(|(l, _)| l == "authenticated" || l == "authenticated-user"),
        "a role named like a built in one with nothing extra is merged: {names:?}"
    );
    // A role that would hand its signed in holders the anonymous role's grants
    // (or take theirs) is kept, under a suffixed name.
    assert_eq!(machine("Anonymous"), "anonymous_2");
    // A role a group role is mapped from alone, and one assigned on a site, are
    // kept: merging them would widen who a mapping matches, or drop a grant its holders have on a site.
    assert_eq!(machine("authenticated  user"), "authenticated_user_2");
    assert_eq!(machine("authenticated.user"), "authenticated_user_3");
    assert_eq!(machine("anonymous"), "anonymous_3");
    let solo: serde_json::Value =
        sqlx::query_scalar("SELECT config -> 'roles' FROM group_type WHERE machine_name = 'solo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        solo[0]["site_roles"],
        serde_json::json!(["authenticated_user_2"])
    );
    assert_eq!(
        solo[1]["site_roles"],
        serde_json::json!(["anonymous_3"]),
        "a role labelled anonymous keeps its own audience, not the public's"
    );
    let rates: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT key, value FROM site_config WHERE key LIKE 'rate\\_limit.%' ORDER BY key",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let rate = |key: &str| rates.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    assert_eq!(
        rate("rate_limit.api.content_editor"),
        Some(serde_json::json!(7))
    );
    assert_eq!(
        rate("rate_limit.api.content_editor_2"),
        Some(serde_json::json!(7)),
        "both roles an old key matched keep its count"
    );
    assert_eq!(
        rate("rate_limit.api.authenticated"),
        Some(serde_json::json!(9))
    );
    let site: Vec<String> = sqlx::query_scalar(
        "SELECT machine_name FROM roles WHERE tenant_id = $1 ORDER BY machine_name",
    )
    .bind(Uuid::parse_str(SITE).unwrap())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(site, ["anonymous", "authenticated", "system"]);

    // The kernel's `system` role keeps the machine name background work finds
    // it by, even beside an older role whose label slugs the same, and keeps
    // the guards it had: no rename, no delete.
    assert_eq!(machine("system"), "system");
    assert_eq!(machine("System"), "system_2");
    assert!(
        sqlx::query(
            "UPDATE roles SET name = 'Background work' WHERE machine_name = 'system' \
             AND tenant_id IS NULL"
        )
        .execute(&pool)
        .await
        .is_err(),
        "the system role is not renamed"
    );
    let system_holder: Option<String> = sqlx::query_scalar(
        "SELECT u.service_kind FROM user_roles ur JOIN users u ON u.id = ur.user_id \
           JOIN roles r ON r.id = ur.role_id \
          WHERE r.machine_name = 'system' AND r.tenant_id IS NULL",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(system_holder.as_deref(), Some("system"));
    assert!(
        sqlx::query("DELETE FROM roles WHERE machine_name = 'system' AND tenant_id IS NULL")
            .execute(&pool)
            .await
            .is_err(),
        "the system role cannot be deleted"
    );

    let site_roles: serde_json::Value =
        sqlx::query_scalar("SELECT config -> 'roles' -> 0 -> 'site_roles' FROM group_type")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        site_roles,
        serde_json::json!(["authenticated", "content_editor"])
    );
    let limits: serde_json::Value =
        sqlx::query_scalar("SELECT value -> 'roles' FROM site_config WHERE key = 'upload_limits'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        limits,
        serde_json::json!({"content_editor": 80, "authenticated": 20})
    );
    let budget: serde_json::Value = sqlx::query_scalar(
        "SELECT value -> 'defaults' -> 'p' FROM site_config WHERE key = 'ai_token_budgets'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        budget,
        serde_json::json!({"authenticated": 10000, "anonymous": 100}),
        "one authenticated entry, the more generous"
    );

    let mut expected = before;
    for (held, given) in [
        ("administer site", &["administer menus"][..]),
        ("edit any content", &["create media", "edit own media"][..]),
        (
            "access files",
            &[
                "access media overview",
                "create media",
                "edit own media",
                "delete own media",
            ],
        ),
    ] {
        let holders: Vec<String> = expected
            .iter()
            .filter(|(_, p)| p == held)
            .map(|(who, _)| who.clone())
            .collect();
        for who in holders {
            expected.extend(given.iter().map(|p| (who.clone(), (*p).to_string())));
        }
    }
    // A later migration put `create {type} content` in the place of `create
    // content`; `system` held both.
    expected.retain(|(_, p)| p != "create content");
    assert_eq!(
        expected,
        permissions(&pool).await,
        "nobody gained or lost any other permission"
    );
}
