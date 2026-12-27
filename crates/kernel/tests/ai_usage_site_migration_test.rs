#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The migration that gives AI usage its site (B607), on data older than it.
//!
//! A scratch database is migrated to the release before it and filled with a
//! network that has AI settings, a hosted site, and calls of accounts,
//! visitors, plugins and the kernel. It is then migrated on. Old calls take a
//! site only where the account says it, a site role's dead AI grants go, and
//! nothing of the network's (a standalone site's) settings, grants or usage
//! changes. Running it again changes nothing, an owner's new grant included.
//!
//! Requires Postgres (a user allowed to create a database).

use std::borrow::Cow;
use std::path::PathBuf;

use serde_json::Value;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use trovato_test_utils::ScratchDb;

/// The version of the migration under test.
const MINE: i64 = 20261231230207;
const NETWORK: &str = "0193a5a0-0001-7000-8000-000000000001";
const SITE: &str = "11111111-0000-7000-8000-00000000b607";
/// An account, a role and a visitor of the network, and the same of the site.
const NETWORK_USER: &str = "22222222-0000-7000-8000-00000000b607";
const SITE_USER: &str = "33333333-0000-7000-8000-00000000b607";
const NOBODY: &str = "00000000-0000-0000-0000-000000000000";

fn migrations() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations")
}

async fn run(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Every row `query` selects, as JSON, in a fixed order.
async fn rows(pool: &PgPool, query: &str) -> Vec<Value> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT to_jsonb(q) FROM ({query}) q ORDER BY to_jsonb(q)::text"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

/// What a standalone install or the network has: its settings, its roles'
/// permissions and its usage, but for the new column.
async fn standalone(pool: &PgPool) -> [Vec<Value>; 3] {
    [
        rows(
            pool,
            &format!("SELECT * FROM site_config WHERE tenant_id = '{NETWORK}'"),
        )
        .await,
        rows(
            pool,
            &format!(
                "SELECT r.machine_name, p.permission FROM role_permissions p \
                 JOIN roles r ON r.id = p.role_id \
                 WHERE COALESCE(r.tenant_id, '{NETWORK}') = '{NETWORK}'"
            ),
        )
        .await,
        rows(
            pool,
            "SELECT id, user_id, plugin_name, provider_id, total_tokens, created \
             FROM ai_usage_log",
        )
        .await,
    ]
}

/// `(source, site)` of every recorded call.
async fn sites(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT plugin_name, tenant_id::text FROM ai_usage_log ORDER BY plugin_name")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// The site's `author` role's permissions.
async fn author(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT p.permission FROM role_permissions p JOIN roles r ON r.id = p.role_id \
         WHERE r.tenant_id = '{SITE}' AND r.machine_name = 'author' ORDER BY 1"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn old_calls_take_a_site_only_where_one_is_certain_and_nothing_else_changes() {
    trovato_test_utils::env::load_dotenv();
    let db = ScratchDb::create("b607_usage_site").await;
    let pool = db.pool();
    let all = Migrator::new(migrations().as_path()).await.unwrap();
    let mut before = Migrator::new(migrations().as_path()).await.unwrap();
    before.migrations = Cow::Owned(
        all.migrations
            .iter()
            .filter(|m| m.version < MINE)
            .cloned()
            .collect(),
    );
    before.run(pool).await.expect("the earlier migrations");

    run(
        pool,
        &format!(
            "INSERT INTO tenant (id, name, machine_name) VALUES ('{SITE}', 'Site', 'b607'); \
             INSERT INTO users (id, name, mail, pass, tenant_id) VALUES \
               ('{NETWORK_USER}', 'net', 'net@example.invalid', '', '{NETWORK}'), \
               ('{SITE_USER}', 'site', 'site@example.invalid', '', '{SITE}'); \
             INSERT INTO site_config (tenant_id, key, value) VALUES \
               ('{NETWORK}', 'ai_providers', '[{{\"id\": \"p\", \"api_key_env\": \"OPENAI_API_KEY\"}}]'), \
               ('{NETWORK}', 'ai_token_budgets', '{{\"period\": \"monthly\"}}'); \
             INSERT INTO roles (id, name, machine_name, tenant_id) \
               SELECT gen_random_uuid(), 'Author', 'author', '{SITE}' \
               WHERE NOT EXISTS (SELECT 1 FROM roles WHERE tenant_id = '{SITE}' AND machine_name = 'author'); \
             INSERT INTO role_permissions (role_id, permission) \
               SELECT r.id, p FROM roles r, UNNEST(ARRAY['use ai', 'view ai usage', 'post comments']) p \
               WHERE r.tenant_id = '{SITE}' AND r.machine_name = 'author' ON CONFLICT DO NOTHING; \
             INSERT INTO ai_usage_log (user_id, plugin_name, provider_id, operation, model, total_tokens, created) VALUES \
               ('{NETWORK_USER}', 'a_network_account', 'p', 'Chat', 'm', 1, 1), \
               ('{SITE_USER}', 'b_site_account', 'p', 'Chat', 'm', 2, 2), \
               ('{NOBODY}', 'c_visitor', 'p', 'Chat', 'm', 3, 3), \
               (NULL, 'd_plugin', 'p', 'Chat', 'm', 4, 4);"
        ),
    )
    .await;
    let held = author(pool).await;
    assert!(held.contains(&"use ai".to_string()), "premise: {held:?}");
    let old = standalone(pool).await;
    assert!(old.iter().all(|part| !part.is_empty()), "premise");

    let mut mine = Migrator::new(migrations().as_path()).await.unwrap();
    mine.migrations = Cow::Owned(
        all.migrations
            .iter()
            .filter(|m| m.version <= MINE)
            .cloned()
            .collect(),
    );
    mine.run(pool).await.expect("the migration under test");
    assert_eq!(standalone(pool).await, old);
    let expected: Vec<(String, String)> = [
        ("a_network_account", NETWORK),
        ("b_site_account", SITE),
        ("c_visitor", NETWORK),
        ("d_plugin", NETWORK),
    ]
    .map(|(source, site)| (source.to_string(), site.to_string()))
    .to_vec();
    assert_eq!(sites(pool).await, expected);
    let left: Vec<String> = held
        .into_iter()
        .filter(|p| !["use ai", "configure ai", "view ai usage"].contains(&p.as_str()))
        .collect();
    assert_eq!(author(pool).await, left);

    // The owner grants one since; a second run takes nothing back.
    run(
        pool,
        &format!(
            "INSERT INTO role_permissions (role_id, permission) SELECT id, 'use ai' FROM roles \
             WHERE tenant_id = '{SITE}' AND machine_name = 'author'"
        ),
    )
    .await;
    let granted = author(pool).await;
    let again = std::fs::read_to_string(migrations().join(format!("{MINE}_ai_usage_log_site.sql")))
        .unwrap();
    run(pool, &again).await;
    mine.run(pool).await.expect("nothing left to run");
    assert_eq!(standalone(pool).await, old);
    assert_eq!(sites(pool).await, expected);
    assert_eq!(author(pool).await, granted);
}
