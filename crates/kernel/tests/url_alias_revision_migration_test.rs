#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The migration that makes an item's address a value of its revision
//! (BG15x), on a fixture.
//!
//! A scratch database is migrated to the release before it and filled as
//! that release leaves sites: items with an address, one with an extra
//! address and a translation's, an open stage holding a changed address, a
//! gather page's address, an address of an item that no longer exists, and
//! the conflict the migration must settle (a stage row and a Live row of two
//! items at one address). It is then migrated on. Every row stays as it was
//! and every address answers as it answered; rows of items name their item,
//! the current values name their revision, and the claims follow the rule in
//! `UPGRADING.md`: one per address an item holds, Live winning a conflict.
//!
//! Requires Postgres (a user allowed to create a database). Touches no other
//! database, and drops the scratch one when it ends.

use std::borrow::Cow;
use std::path::PathBuf;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use trovato_kernel::models::UrlAlias;
use trovato_kernel::models::stage::LIVE_STAGE_ID;

/// The version of the migration under test.
const MINE: i64 = 20270102015808;

const AUTHOR: &str = "aaaaaaaa-0000-7000-8000-0000000b0015";
const STAGE: &str = "cccccccc-0000-7000-8000-0000000b0015";
/// Item A: an address, an older extra address and a Spanish translation's.
const A: &str = "bbbbbbbb-0000-7000-8000-00000000000a";
/// Item B: an address, changed in the open stage.
const B: &str = "bbbbbbbb-0000-7000-8000-00000000000b";
/// Item C: on Live at `/c`.
const C: &str = "bbbbbbbb-0000-7000-8000-00000000000c";
/// Item D: the stage gave it `/c` too (the conflict).
const D: &str = "bbbbbbbb-0000-7000-8000-00000000000d";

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
async fn existing_addresses_become_revision_values() {
    trovato_test_utils::env::load_dotenv();
    let admin = PgPool::connect(&url_for("postgres"))
        .await
        .expect("connect");
    let database = format!("bg15x_mig_{}", Uuid::now_v7().simple());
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

/// Each row of `url_alias`, as the previous release wrote it.
type Row = (Uuid, String, String, String, Uuid);

async fn rows(pool: &PgPool) -> Vec<Row> {
    sqlx::query_as("SELECT id, source, alias, language, stage_id FROM url_alias ORDER BY id")
        .fetch_all(pool)
        .await
        .expect("read the aliases")
}

/// What each address answers, on Live and in the stage, in each language.
type Answers = Vec<(String, Uuid, String, Option<String>)>;

/// [`Answers`] as the previous release read them: one stage at a time, the
/// stage's rows and then Live's when the stage has none (its
/// `UrlAlias::resolve_path` and the middleware's fallback, verbatim).
async fn answers_before(pool: &PgPool, aliases: &[String]) -> Answers {
    let previous = |stage: Uuid, alias: String, language: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT a.source FROM url_alias a \
                 WHERE (a.alias = ANY($1) OR lower(a.alias) = lower($2)) AND a.stage_id = $4 \
                 ORDER BY (a.alias = ANY($1)) DESC, \
                          CASE WHEN a.language = $3 THEN 0 WHEN a.language = 'en' THEN 1 ELSE 2 END, \
                          a.created DESC, a.id DESC LIMIT 1",
            )
            .bind(vec![alias.clone()])
            .bind(&alias)
            .bind(language)
            .bind(stage)
            .fetch_optional(&pool)
            .await
            .expect("resolve as the previous release did")
        }
    };
    let stage = Uuid::parse_str(STAGE).unwrap();
    let mut out = Vec::new();
    for alias in aliases {
        for on in [LIVE_STAGE_ID, stage] {
            for language in ["en", "es"] {
                let mut found = previous(on, alias.clone(), language).await;
                if found.is_none() && on != LIVE_STAGE_ID {
                    found = previous(LIVE_STAGE_ID, alias.clone(), language).await;
                }
                out.push((alias.clone(), on, language.to_string(), found));
            }
        }
    }
    out
}

/// [`Answers`] as this release reads them: one lookup, which in a stage
/// reads the stage's rows and Live's as the stage sees them, as the
/// middleware now does (no second lookup).
async fn answers_after(pool: &PgPool, aliases: &[String]) -> Answers {
    let stage = Uuid::parse_str(STAGE).unwrap();
    let mut out = Vec::new();
    for alias in aliases {
        for on in [LIVE_STAGE_ID, stage] {
            for language in ["en", "es"] {
                let found = UrlAlias::resolve_path(pool, &[alias.as_str()], on, language)
                    .await
                    .expect("resolve");
                out.push((
                    alias.clone(),
                    on,
                    language.to_string(),
                    found.map(|f| f.alias.source),
                ));
            }
        }
    }
    out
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

    let seed = [
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('es', 'Spanish', 1, false, 'ltr') ON CONFLICT (id) DO NOTHING"
            .to_string(),
        format!(
            "INSERT INTO users (id, name, pass, mail) VALUES ('{AUTHOR}', 'bg15x', '', 'bg15x@x.test')"
        ),
        format!(
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
             VALUES ('{STAGE}', 'stages', 'BG15x', 0, 0, 0)"
        ),
        format!(
            "INSERT INTO item (id, type, title, author_id, status, created, changed) VALUES \
             ('{A}', 'page', 'a', '{AUTHOR}', 1, 0, 0), ('{B}', 'page', 'b', '{AUTHOR}', 1, 0, 0), \
             ('{C}', 'page', 'c', '{AUTHOR}', 1, 0, 0), ('{D}', 'page', 'd', '{AUTHOR}', 1, 0, 0)"
        ),
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
         SELECT gen_random_uuid(), id, author_id, title, status, '{}', 0, 'first' FROM item \
         WHERE type = 'page' AND title IN ('a', 'b', 'c', 'd')"
            .to_string(),
        "UPDATE item i SET current_revision_id = r.id FROM item_revision r \
         WHERE r.item_id = i.id AND i.title IN ('a', 'b', 'c', 'd')"
            .to_string(),
        // B's and D's pending revisions in the stage.
        format!(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
             VALUES ('dddddddd-0000-7000-8000-00000000000b', '{B}', '{AUTHOR}', 'b staged', 1, '{{}}', 1, 'stage'), \
                    ('dddddddd-0000-7000-8000-00000000000d', '{D}', '{AUTHOR}', 'd staged', 1, '{{}}', 1, 'stage')"
        ),
        format!(
            "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) VALUES \
             ('{STAGE}', '{B}', 'dddddddd-0000-7000-8000-00000000000b', 1), \
             ('{STAGE}', '{D}', 'dddddddd-0000-7000-8000-00000000000d', 1)"
        ),
        format!(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) VALUES \
             ('eeeeeeee-0000-7000-8000-000000000001', '/item/{A}', '/a', 'en', '{LIVE_STAGE_ID}', 10, 10), \
             ('eeeeeeee-0000-7000-8000-000000000002', '/item/{A}', '/a-extra', 'en', '{LIVE_STAGE_ID}', 5, 5), \
             ('eeeeeeee-0000-7000-8000-000000000003', '/item/{A}', '/a-es', 'es', '{LIVE_STAGE_ID}', 10, 10), \
             ('eeeeeeee-0000-7000-8000-000000000004', '/item/{B}', '/b', 'en', '{LIVE_STAGE_ID}', 10, 10), \
             ('eeeeeeee-0000-7000-8000-000000000005', '/item/{B}', '/b-new', 'en', '{STAGE}', 20, 20), \
             ('eeeeeeee-0000-7000-8000-000000000006', '/item/{C}', '/c', 'en', '{LIVE_STAGE_ID}', 10, 10), \
             ('eeeeeeee-0000-7000-8000-000000000007', '/item/{D}', '/c', 'en', '{STAGE}', 20, 20), \
             ('eeeeeeee-0000-7000-8000-000000000008', '/gather/bg15x', '/bg15x-list', 'en', '{LIVE_STAGE_ID}', 10, 10), \
             ('eeeeeeee-0000-7000-8000-000000000009', '/item/{}', '/gone', 'en', '{LIVE_STAGE_ID}', 10, 10)",
            Uuid::nil()
        ),
        // The stage removes A's extra address (a deletion record of its
        // Live row, as the stage screens made before this part).
        format!(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ('{STAGE}', 'url_alias', 'eeeeeeee-0000-7000-8000-000000000002', 30)"
        ),
    ];
    for sql in &seed {
        sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("seed {sql}: {e}"));
    }

    let before = rows(&pool).await;
    // Each row's version as a stage's deletion record or a publish record
    // took it (`stage::undo`), before the new columns.
    let versions = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (Uuid, String)>(sql)
                .fetch_all(&pool)
                .await
                .expect("read the versions")
        }
    };
    let versions_before = versions(
        "SELECT t.id, md5((to_jsonb(t) - 'stage_id' - 'changed' - 'created')::text) \
         FROM url_alias t ORDER BY t.id",
    )
    .await;
    let aliases: Vec<String> = before.iter().map(|r| r.2.clone()).collect();
    let answered = answers_before(&pool, &aliases).await;

    migrator_before(None)
        .await
        .run(&pool)
        .await
        .expect("this migration and the rest");

    assert_eq!(rows(&pool).await, before, "no row is changed or lost");
    assert_eq!(
        versions(
            "SELECT t.id, md5((to_jsonb(t) - 'stage_id' - 'changed' - 'created' - 'item_id' \
             - 'revision_id')::text) FROM url_alias t ORDER BY t.id",
        )
        .await,
        versions_before,
        "a row's version is what a record made before the upgrade holds"
    );
    // Every address answers as it did, but one: in the stage, the Live
    // address the stage removed no longer answers there (it answered
    // before only because a stage miss fell back to Live). On Live it
    // answers as it did.
    let expected: Answers = answered
        .iter()
        .cloned()
        .map(|(alias, on, language, found)| {
            let removed = alias == "/a-extra" && on != LIVE_STAGE_ID;
            (alias, on, language, if removed { None } else { found })
        })
        .collect();
    assert_ne!(expected, answered, "the fixture has the removal");
    assert_eq!(
        answers_after(&pool, &aliases).await,
        expected,
        "every address answers as it did"
    );

    // Rows of items name them; the gather page's and the gone item's do not.
    let owners: Vec<(String, Option<Uuid>)> =
        sqlx::query_as("SELECT alias || '@' || stage_id::text, item_id FROM url_alias ORDER BY id")
            .fetch_all(&pool)
            .await
            .expect("read the owners");
    let owner = |id: &str| Some(Uuid::parse_str(id).unwrap());
    let stage = STAGE;
    assert_eq!(
        owners,
        vec![
            (format!("/a@{LIVE_STAGE_ID}"), owner(A)),
            (format!("/a-extra@{LIVE_STAGE_ID}"), owner(A)),
            (format!("/a-es@{LIVE_STAGE_ID}"), owner(A)),
            (format!("/b@{LIVE_STAGE_ID}"), owner(B)),
            (format!("/b-new@{stage}"), owner(B)),
            (format!("/c@{LIVE_STAGE_ID}"), owner(C)),
            (format!("/c@{stage}"), owner(D)),
            (format!("/bg15x-list@{LIVE_STAGE_ID}"), None),
            (format!("/gone@{LIVE_STAGE_ID}"), None),
        ]
    );

    // The current values name the revision they belong to: the canonical
    // Live row in the item's language names its current revision, a stage
    // row names the stage's pending revision; the extra and the
    // translation's name none.
    let revisions: Vec<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT a.alias || '@' || a.stage_id::text, a.revision_id FROM url_alias a ORDER BY a.id",
    )
    .fetch_all(&pool)
    .await
    .expect("read the revisions");
    let current = |item: &str| {
        let pool = pool.clone();
        let item = Uuid::parse_str(item).unwrap();
        async move {
            sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT current_revision_id FROM item WHERE id = $1",
            )
            .bind(item)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let pending = |id: &str| Some(Uuid::parse_str(id).unwrap());
    assert_eq!(
        revisions,
        vec![
            (format!("/a@{LIVE_STAGE_ID}"), current(A).await),
            (format!("/a-extra@{LIVE_STAGE_ID}"), None),
            (format!("/a-es@{LIVE_STAGE_ID}"), None),
            (format!("/b@{LIVE_STAGE_ID}"), current(B).await),
            (
                format!("/b-new@{stage}"),
                pending("dddddddd-0000-7000-8000-00000000000b")
            ),
            (format!("/c@{LIVE_STAGE_ID}"), current(C).await),
            (
                format!("/c@{stage}"),
                pending("dddddddd-0000-7000-8000-00000000000d")
            ),
            (format!("/bg15x-list@{LIVE_STAGE_ID}"), None),
            (format!("/gone@{LIVE_STAGE_ID}"), None),
        ]
    );

    // One claim per address an item holds; Live won `/c`.
    let claims: Vec<(String, String, Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT field, value_key, item_id, stage_id FROM item_unique WHERE item_type = '*' \
         ORDER BY field, value_key",
    )
    .fetch_all(&pool)
    .await
    .expect("read the claims");
    let id = |s: &str| Uuid::parse_str(s).unwrap();
    assert_eq!(
        claims,
        vec![
            ("alias:en".to_string(), "v:/a".to_string(), id(A), None),
            (
                "alias:en".to_string(),
                "v:/a-extra".to_string(),
                id(A),
                None
            ),
            ("alias:en".to_string(), "v:/b".to_string(), id(B), None),
            (
                "alias:en".to_string(),
                "v:/b-new".to_string(),
                id(B),
                Some(id(STAGE))
            ),
            ("alias:en".to_string(), "v:/c".to_string(), id(C), None),
            ("alias:es".to_string(), "v:/a-es".to_string(), id(A), None),
        ]
    );

    // No stored revision was rewritten: none records an address.
    let recorded: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM item_revision WHERE alias IS NOT NULL")
            .fetch_one(&pool)
            .await
            .expect("count recorded addresses");
    assert_eq!(recorded, 0);

    // From now on the claim refuses what the unique index alone did not: a
    // Live address of another item at the stage's `/b-new`.
    let taken = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
         VALUES (gen_random_uuid(), '/item/{C}', '/b-new', 'en', '{LIVE_STAGE_ID}', 30, 30)"
    )))
    .execute(&pool)
    .await;
    assert!(taken.is_err(), "the stage's address is claimed");

    // When Live's holder of the conflict's `/c` moves off it, the stage's row
    // of D takes the claim over: the address stays held, and no third item
    // takes it on Live meanwhile.
    sqlx::query(
        "UPDATE url_alias SET alias = '/c-moved' WHERE id = 'eeeeeeee-0000-7000-8000-000000000006'",
    )
    .execute(&pool)
    .await
    .expect("C moves off /c");
    let holder: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT item_id, stage_id FROM item_unique WHERE item_type = '*' \
         AND field = 'alias:en' AND value_key = 'v:/c'",
    )
    .fetch_all(&pool)
    .await
    .expect("read the claim of /c");
    assert_eq!(holder, vec![(id(D), Some(id(STAGE)))]);
    let third = sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
         VALUES (gen_random_uuid(), '/item/{B}', '/c', 'en', '{LIVE_STAGE_ID}', 40, 40)"
    )))
    .execute(&pool)
    .await;
    assert!(third.is_err(), "the stage's /c stays claimed");
}
