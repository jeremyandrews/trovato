#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The two migrations of B656, on data from before them.
//!
//! One gives the `owner` role of every hosted site the every permission
//! setting. The other puts `create {type} content` in the place of `create
//! content`. A scratch database is migrated to just before them and filled
//! with roles of the network and of two sites; then, for every role and every
//! type, whether its holder may create an item through the tools must be the
//! same after as before. The tables of before and after are printed
//! (`--nocapture`).
//!
//! Requires Postgres (a user allowed to create a database). Touches no other
//! database, and drops the scratch one when it ends.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use trovato_test_utils::scratch_db::ScratchDb;
use uuid::Uuid;

const OWNERS: i64 = 20261231213437;
const PER_TYPE: i64 = 20261231222425;
const NETWORK: &str = "0193a5a0-0001-7000-8000-000000000001";
const SITE_A: &str = "11111111-0000-7000-8000-0000000000a1";
const SITE_B: &str = "11111111-0000-7000-8000-0000000000b2";

async fn migrator_before(limit: i64) -> Migrator {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = Migrator::new(dir.as_path()).await.unwrap();
    migrator.migrations = Cow::Owned(
        migrator
            .migrations
            .iter()
            .filter(|m| m.version < limit)
            .cloned()
            .collect(),
    );
    migrator
}

async fn run_again(pool: &PgPool, version: i64) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let migrator = Migrator::new(dir.as_path()).await.unwrap();
    let sql = migrator
        .migrations
        .iter()
        .find(|m| m.version == version)
        .expect("the migration is there")
        .sql
        .clone();
    sqlx::raw_sql(sql)
        .execute(pool)
        .await
        .expect("a second run");
}

async fn exec(pool: &PgPool, sql: String) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("{e}: {sql}"));
}

/// `(site, machine name) -> permissions` of every role there is.
type Grants = BTreeMap<(String, String), BTreeSet<String>>;

async fn grants(pool: &PgPool) -> Grants {
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT COALESCE(r.tenant_id::text, 'network'), r.machine_name, rp.permission \
         FROM roles r LEFT JOIN role_permissions rp ON rp.role_id = r.id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut out = Grants::new();
    for (site, role, permission) in rows {
        out.entry((site, role)).or_default().extend(permission);
    }
    out
}

/// What each role may create through the tools: `general` is whether they
/// still take `create content`. The tools refuse a visitor who is not signed
/// in, whatever the `anonymous` role holds.
async fn creates(pool: &PgPool, general: bool) -> BTreeSet<(String, String, String)> {
    let network: Vec<String> =
        sqlx::query_scalar("SELECT type FROM item_type WHERE kind = 'content'")
            .fetch_all(pool)
            .await
            .unwrap();
    let own: Vec<(String, String)> =
        sqlx::query_as("SELECT tenant_id::text, type FROM site_item_type")
            .fetch_all(pool)
            .await
            .unwrap();
    let mut out = BTreeSet::new();
    for ((site, role), held) in grants(pool).await {
        if role == "anonymous" {
            continue;
        }
        let here = own.iter().filter(|(s, _)| *s == site).map(|(_, t)| t);
        for kind in network.iter().chain(here) {
            if held.contains(&format!("create {kind} content"))
                || (general && held.contains("create content"))
            {
                out.insert((site.clone(), role.clone(), kind.clone()));
            }
        }
    }
    out
}

async fn admins(pool: &PgPool) -> BTreeSet<(String, String)> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT COALESCE(tenant_id::text, 'network'), machine_name FROM roles WHERE is_admin",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// Add a role; `site` is `None` for the network's.
async fn role(pool: &PgPool, site: Option<&str>, machine: &str, label: &str, holds: &[&str]) {
    let id = Uuid::now_v7();
    let (key, tenant) = match site {
        Some(site) => (format!("{machine}@{site}"), format!("'{site}'")),
        None => (label.to_string(), "NULL".to_string()),
    };
    exec(
        pool,
        format!(
            "INSERT INTO roles (id, name, tenant_id, local_name, machine_name) \
             VALUES ('{id}', '{key}', {tenant}, {}, '{machine}')",
            site.map_or("NULL".to_string(), |_| format!("'{label}'"))
        ),
    )
    .await;
    for permission in holds {
        exec(
            pool,
            format!("INSERT INTO role_permissions VALUES ('{id}', '{permission}')"),
        )
        .await;
    }
}

#[tokio::test]
async fn an_upgrade_makes_owners_administrators_and_takes_no_type_from_anyone() {
    trovato_test_utils::env::load_dotenv();
    let db = ScratchDb::create("b656_mig").await;
    let pool = db.pool();
    migrator_before(OWNERS)
        .await
        .run(pool)
        .await
        .expect("the earlier migrations");

    for (id, name) in [(SITE_A, "sitea"), (SITE_B, "siteb")] {
        exec(
            pool,
            format!(
                "INSERT INTO tenant (id, name, machine_name, status, created, data) \
                 VALUES ('{id}', '{name}', '{name}', TRUE, 0, '{{}}')"
            ),
        )
        .await;
    }
    exec(
        pool,
        "INSERT INTO item_type (type, label, plugin, settings, kind) VALUES \
         ('b656_news', 'News', 'core', '{}', 'content'), \
         ('b656_photo', 'Photo', 'core', '{}', 'media')"
            .to_string(),
    )
    .await;
    for (site, kind) in [(SITE_A, "recipe"), (SITE_B, "recipe"), (SITE_B, "review")] {
        exec(
            pool,
            format!(
                "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                 VALUES ('{site}', '{kind}', '{kind}', '{{}}')"
            ),
        )
        .await;
    }
    let general = &["create content", "access content"][..];
    role(pool, None, "editor", "Editor", general).await;
    role(
        pool,
        None,
        "reporter",
        "Reporter",
        &["create b656_news content"],
    )
    .await;
    role(pool, None, "reader", "Reader", &["access content"]).await;
    // A network role that happens to have the name is no site's owner.
    role(pool, None, "owner", "owner", general).await;
    for site in [SITE_A, SITE_B] {
        // The label is the site's to change; the machine name is not.
        role(pool, Some(site), "owner", "Proprietario", general).await;
        role(pool, Some(site), "author", "author", general).await;
        role(pool, Some(site), "desk", "owner", &["create page content"]).await;
    }
    // Every signed in account and every visitor of A, and visitors of the network.
    exec(
        pool,
        format!(
            "INSERT INTO role_permissions SELECT id, 'create content' FROM roles \
             WHERE (tenant_id = '{SITE_A}' AND machine_name IN ('anonymous', 'authenticated')) \
                OR (tenant_id IS NULL AND machine_name = 'anonymous') ON CONFLICT DO NOTHING"
        ),
    )
    .await;

    let could = creates(pool, true).await;
    let held = grants(pool).await;
    let were_admins = admins(pool).await;
    for (role, kind) in [
        ("owner", "recipe"),
        ("author", "b656_news"),
        ("system", "recipe"),
    ] {
        assert!(
            could.contains(&(SITE_A.into(), role.into(), kind.into())),
            "the fixture's {role} creates {kind}: {could:?}"
        );
    }

    trovato_kernel::db::run_migrations(pool)
        .await
        .expect("the upgrade");

    let can = creates(pool, false).await;
    println!("may create through the tools, before:");
    could.iter().for_each(|row| println!("  {row:?}"));
    println!("after:");
    can.iter().for_each(|row| println!("  {row:?}"));
    assert_eq!(can, could);

    // Every other grant is as it was, and `create content` is gone. The
    // `anonymous` roles gain nothing, and nobody gains a media type.
    let after = grants(pool).await;
    for (role, now) in &after {
        assert!(!now.contains("create content"), "{role:?}");
        for kind in ["b656_photo", "comment"] {
            let permission = format!("create {kind} content");
            assert_eq!(
                now.contains(&permission),
                held[role].contains(&permission),
                "{role:?} {permission}"
            );
        }
        let mut before = held[role].clone();
        let general = before.remove("create content");
        assert!(now.is_superset(&before), "{role:?} lost a grant");
        if role.1 == "anonymous" || !general {
            assert_eq!(now, &before, "{role:?}");
        }
    }

    // The owner roles of the two sites, under any label, and no other role.
    let mut expected = were_admins;
    for site in [SITE_A, SITE_B] {
        expected.insert((site.to_string(), "owner".to_string()));
    }
    assert_eq!(admins(pool).await, expected);
    assert!(!expected.iter().any(|(site, _)| site == NETWORK));

    // A second run of either changes nothing.
    for version in [OWNERS, PER_TYPE] {
        run_again(pool, version).await;
    }
    assert_eq!(grants(pool).await, after);
    assert_eq!(admins(pool).await, expected);
}
