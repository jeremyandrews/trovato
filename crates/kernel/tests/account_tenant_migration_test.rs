#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The migration that gives every account a tenant (BG56), on a fixture.
//!
//! A scratch database is migrated to the release before it, filled with an
//! operator, a network only account, an account on one blog and an account on
//! two blogs with content on both, then migrated on. The counts and owners
//! must follow the rule in `UPGRADING.md`, every reference must resolve, and
//! one query must find no account referenced from another tenant.
//!
//! Requires Postgres (a user allowed to create a database). Touches no other
//! database, and drops the scratch one when it ends.

use std::borrow::Cow;
use std::path::PathBuf;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

/// The version of the migration under test.
const MINE: i64 = 20261231002300;
const NETWORK: &str = "0193a5a0-0001-7000-8000-000000000001";
const ONE: &str = "11111111-0000-7000-8000-0000000000a1";
const TWO: &str = "22222222-0000-7000-8000-0000000000a2";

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
async fn existing_accounts_get_one_tenant_each() {
    trovato_test_utils::env::load_dotenv();
    let admin = PgPool::connect(&url_for("postgres"))
        .await
        .expect("connect");
    let database = format!("bg56_mig_{}", Uuid::now_v7().simple());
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

async fn run(database: &str) {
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
             ('{ONE}', 'one', 'one', TRUE, 0, '{{}}'), ('{TWO}', 'two', 'two', TRUE, 0, '{{}}')"
        ),
        "INSERT INTO users (id, name, pass, mail, is_admin) VALUES \
         ('aaaaaaaa-0000-7000-8000-000000000001', 'operator', '', 'op@x.test', TRUE), \
         ('aaaaaaaa-0000-7000-8000-000000000002', 'netonly', '', 'n@x.test', FALSE), \
         ('aaaaaaaa-0000-7000-8000-000000000003', 'oneblog', 'secret', 'o@x.test', FALSE), \
         ('aaaaaaaa-0000-7000-8000-000000000004', 'twoblogs', 'secret', 't@x.test', FALSE), \
         ('aaaaaaaa-0000-7000-8000-000000000005', 'both', '', 'b@x.test', FALSE)"
            .to_string(),
        // The seeded default membership of every account, and the blogs'.
        format!(
            "INSERT INTO user_tenant (user_id, tenant_id) \
             SELECT id, '{NETWORK}' FROM users WHERE id <> '00000000-0000-0000-0000-000000000000' \
             ON CONFLICT DO NOTHING"
        ),
        format!(
            "INSERT INTO user_tenant (user_id, tenant_id) VALUES \
             ('aaaaaaaa-0000-7000-8000-000000000003', '{ONE}'), \
             ('aaaaaaaa-0000-7000-8000-000000000004', '{ONE}'), \
             ('aaaaaaaa-0000-7000-8000-000000000004', '{TWO}'), \
             ('aaaaaaaa-0000-7000-8000-000000000005', '{TWO}')"
        ),
        // `twoblogs` authors one item on blog one and two on blog two; `both`
        // authors one on the network and is a member of blog two.
        format!(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id) VALUES \
             ('bbbbbbbb-0000-7000-8000-000000000001', 'page', 'a', 'aaaaaaaa-0000-7000-8000-000000000004', 1, 0, 0, '{ONE}'), \
             ('bbbbbbbb-0000-7000-8000-000000000002', 'page', 'b', 'aaaaaaaa-0000-7000-8000-000000000004', 1, 0, 0, '{TWO}'), \
             ('bbbbbbbb-0000-7000-8000-000000000003', 'page', 'c', 'aaaaaaaa-0000-7000-8000-000000000004', 1, 0, 0, '{TWO}'), \
             ('bbbbbbbb-0000-7000-8000-000000000004', 'page', 'd', 'aaaaaaaa-0000-7000-8000-000000000005', 1, 0, 0, '{NETWORK}')"
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .expect("the fixture");
    }

    migrator_before(None)
        .await
        .run(&pool)
        .await
        .expect("the migration");

    let tenant_of = |name: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT tenant_id FROM users WHERE name = $1 ORDER BY created, id",
            )
            .bind(name)
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let net = Uuid::parse_str(NETWORK).unwrap();
    let (one, two) = (Uuid::parse_str(ONE).unwrap(), Uuid::parse_str(TWO).unwrap());
    assert_eq!(
        tenant_of("operator").await,
        vec![net],
        "an operator is kept"
    );
    assert_eq!(
        tenant_of("netonly").await,
        vec![net],
        "an account no blog references is kept"
    );
    assert_eq!(
        tenant_of("oneblog").await,
        vec![one],
        "an account on one blog moves to it"
    );
    let mut both = tenant_of("both").await;
    both.sort();
    let mut expected = vec![net, two];
    expected.sort();
    assert_eq!(
        both, expected,
        "referenced on the network and on blog two, it stays on the network and blog two gets a copy"
    );
    let mut split = tenant_of("twoblogs").await;
    split.sort();
    assert_eq!(
        split,
        vec![one, two],
        "an account on two blogs has one copy per blog"
    );

    // The copy holds no password; the account that kept its id keeps it.
    let kept: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE name = 'twoblogs' AND pass <> ''")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kept, 1, "the copy has no password");
    let owner_of_c: String = sqlx::query_scalar(
        "SELECT u.name || ':' || u.tenant_id::text FROM item i JOIN users u ON u.id = i.author_id \
         WHERE i.id = 'bbbbbbbb-0000-7000-8000-000000000003'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        owner_of_c,
        format!("twoblogs:{TWO}"),
        "the blog's content names the blog's account"
    );

    // Every reference resolves, and none crosses tenants.
    let dangling: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM item i LEFT JOIN users u ON u.id = i.author_id WHERE u.id IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(dangling, 0);
    let crossing: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT 'item', i.id FROM item i JOIN users u ON u.id = i.author_id \
           WHERE u.tenant_id <> i.tenant_id AND u.id <> '00000000-0000-0000-0000-000000000000' \
         UNION ALL SELECT 'comment', c.id FROM comment c JOIN users u ON u.id = c.author_id \
           WHERE u.tenant_id <> c.tenant_id AND u.id <> '00000000-0000-0000-0000-000000000000' \
         UNION ALL SELECT 'revision', r.id FROM item_revision r \
           JOIN item i ON i.id = r.item_id JOIN users u ON u.id = r.author_id \
           WHERE u.tenant_id <> i.tenant_id AND u.id <> '00000000-0000-0000-0000-000000000000' \
         UNION ALL SELECT 'membership', ut.user_id FROM user_tenant ut \
           JOIN users u ON u.id = ut.user_id WHERE u.tenant_id <> ut.tenant_id \
         UNION ALL SELECT 'blog role', utr.user_id FROM user_tenant_role utr \
           JOIN users u ON u.id = utr.user_id WHERE u.tenant_id <> utr.tenant_id \
         UNION ALL SELECT 'network role', ur.user_id FROM user_roles ur \
           JOIN users u ON u.id = ur.user_id WHERE u.tenant_id <> '0193a5a0-0001-7000-8000-000000000001'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        crossing.is_empty(),
        "an account is referenced from another tenant: {crossing:?}"
    );

    // The per tenant keys: the same name and address on two blogs are fine,
    // on one blog they are not.
    for tenant in [ONE, TWO] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO users (id, name, pass, mail, tenant_id) \
             VALUES (gen_random_uuid(), 'alice', '', 'alice@x.test', '{tenant}')"
        )))
        .execute(&pool)
        .await
        .expect("alice on each blog");
    }
    let twice = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO users (id, name, pass, mail, tenant_id) \
         VALUES (gen_random_uuid(), 'ALICE', '', '', '{ONE}')"
    )))
    .execute(&pool)
    .await;
    assert!(twice.is_err(), "a name is unique within a blog");
    pool.close().await;
}
