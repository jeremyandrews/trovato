#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The repair of BG167a: a version, once, for every item whose words are not
//! its current version's, or that has no current version.
//!
//! A scratch database is migrated to the version before the repair and seeded
//! with what earlier config imports left. The rest of the migrations then run
//! as an upgrade runs them. Each test's database is its own.
//!
//! Requires Postgres (a user allowed to create a database).

mod common;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use trovato_kernel::models::Item;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// What the repair's file names hold, after the version.
const REPAIR: &str = "versions_for_item_words";
/// When the seeded versions were made.
const THEN: i64 = 1_700_000_000;

/// A database as the release before the repair left it.
async fn before_the_repair(label: &str) -> ScratchDb {
    trovato_test_utils::env::load_dotenv();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let first: i64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains(REPAIR))
        .map(|name| name.split('_').next().unwrap().parse().unwrap())
        .min()
        .expect("the repair's migrations");
    let mut migrator = Migrator::new(dir.as_path()).await.unwrap();
    migrator.migrations = Cow::Owned(
        migrator
            .migrations
            .iter()
            .filter(|m| m.version < first)
            .cloned()
            .collect(),
    );
    let db = ScratchDb::create(label).await;
    migrator.run(db.pool()).await.unwrap();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ('bg167a', 'bg167a', '', true, 'Title', 'core', $1)",
    )
    .bind(json!({ "moderation": true, "fields": [] }))
    .execute(db.pool())
    .await
    .unwrap();
    db
}

async fn system(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "SELECT id FROM users WHERE service_kind = 'system' \
         AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A published item whose row says `title`.
async fn item(pool: &PgPool, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           item_group_id, retention_days) \
         VALUES ($1, 'bg167a', $2, $3, 1, 1000, 2000, jsonb_build_object('note', $2::text), $1, 90000)",
    )
    .bind(id)
    .bind(title)
    .bind(system(pool).await)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// A version of `item` made at `created`, current when `current`.
async fn version(
    pool: &PgPool,
    item: Uuid,
    title: &str,
    created: i64,
    state: &str,
    current: bool,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
                                    moderation_state) \
         VALUES ($1, $2, $3, $4, CASE WHEN $6 = 'published' THEN 1 ELSE 0 END, \
                 jsonb_build_object('note', $4::text), $5, 'seeded', $6)",
    )
    .bind(id)
    .bind(item)
    .bind(system(pool).await)
    .bind(title)
    .bind(created)
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
    if current {
        sqlx::query("UPDATE item SET current_revision_id = $2 WHERE id = $1")
            .bind(item)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

/// How many versions each item has,
/// the tiles aside, which a later migration of the same run makes items of.
async fn counts(pool: &PgPool) -> BTreeMap<Uuid, i64> {
    sqlx::query_as::<_, (Uuid, i64)>(
        "SELECT i.id, count(r.id) FROM item i LEFT JOIN item_revision r ON r.item_id = i.id \
         WHERE i.kind <> 6 GROUP BY i.id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// Every item's row but its pointer, and what is queued for the search index.
///
/// Without the columns and the tiles later migrations of the same run add.
async fn rows(pool: &PgPool) -> (Value, Value) {
    sqlx::query_as(
        "SELECT (SELECT jsonb_agg(to_jsonb(i) - 'current_revision_id' - 'menu_name' - 'category_id' \
                                  ORDER BY i.id) FROM item i WHERE i.kind <> 6), \
                (SELECT COALESCE(jsonb_agg(to_jsonb(q) ORDER BY to_jsonb(q)::text), '[]') \
                 FROM search_index_queue q)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The current version's title, and the latest one's id.
async fn standing(pool: &PgPool, item: Uuid) -> (String, Uuid) {
    let title = sqlx::query_scalar(
        "SELECT r.title FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
         WHERE i.id = $1 AND r.item_id = i.id AND r.fields = i.fields AND r.status = i.status",
    )
    .bind(item)
    .fetch_one(pool)
    .await
    .unwrap();
    let latest = Item::latest_revision(pool, item).await.unwrap().unwrap();
    (title, latest.id)
}

async fn current_id(pool: &PgPool, item: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
        .bind(item)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_item_whose_words_have_no_version_gets_one() {
    let db = before_the_repair("bg167a_repair").await;
    let pool = db.pool();

    let bare = item(pool, "Never kept").await;
    let differs = item(pool, "Imported").await;
    version(pool, differs, "Written", THEN, "archived", true).await;
    let correct = item(pool, "Kept").await;
    let kept = version(pool, correct, "Kept", THEN, "published", true).await;
    let drafted = item(pool, "Published").await;
    version(pool, drafted, "Published", THEN, "published", true).await;
    let draft = version(pool, drafted, "Draft", THEN + 9, "draft", false).await;

    // With a draft ahead of words that have no version.
    let both = item(pool, "Imported").await;
    version(pool, both, "Written", THEN, "published", true).await;
    let first_draft = version(pool, both, "First draft", THEN, "draft", false).await;
    let second_draft = version(pool, both, "Second draft", THEN + 9, "draft", false).await;
    // A draft of an item an import made, which has no current version.
    let only_draft = item(pool, "Imported").await;
    let its_draft = version(pool, only_draft, "Draft", THEN, "draft", false).await;
    // A current version dated in the future, which must not pass for a draft.
    let future = item(pool, "Imported").await;
    version(pool, future, "Written", 4_000_000_000, "published", true).await;
    // A current version that a stage made long ago and published after a draft
    // that was then left behind.
    let staged = item(pool, "Imported").await;
    version(pool, staged, "Left behind", THEN + 5, "draft", false).await;
    let published = Uuid::now_v7();
    sqlx::query(
        "WITH r AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                               created, moderation_state, stage_id) \
             VALUES ($1, $2, $3, 'From a stage', 1, '{}', $4, 'published', gen_random_uuid()) \
             RETURNING id), \
         p AS (INSERT INTO stage_published_revision (revision_id, item_id, published_at, publish_order) \
             SELECT id, $2, $4 + 20, $1 FROM r) \
         UPDATE item SET current_revision_id = $1 WHERE id = $2",
    )
    .bind(published)
    .bind(staged)
    .bind(system(pool).await)
    .bind(THEN)
    .execute(pool)
    .await
    .unwrap();
    let after_publish = version(pool, staged, "Draft", THEN + 30, "draft", false).await;
    // Two items one publish made current, by a server whose clock was ahead:
    // they share the publish's order, and its time is still to come.
    let publish = Uuid::from_u128(u128::MAX - 0xffff);
    let mut together = Vec::new();
    for _ in 0..2 {
        let id = item(pool, "Imported").await;
        let revision = version(pool, id, "From a stage", THEN, "published", true).await;
        sqlx::query(
            "INSERT INTO stage_published_revision (revision_id, item_id, published_at, publish_order) \
             VALUES ($1, $2, 4000000000, $3)",
        )
        .bind(revision)
        .bind(id)
        .bind(publish)
        .execute(pool)
        .await
        .unwrap();
        together.push(id);
    }

    let was = counts(pool).await;
    let rows_before = rows(pool).await;
    let started = chrono::Utc::now().timestamp();
    trovato_kernel::db::run_migrations(pool).await.unwrap();

    let mut wanted = was.clone();
    for repaired in [
        bare,
        differs,
        both,
        only_draft,
        future,
        staged,
        together[0],
        together[1],
    ] {
        *wanted.get_mut(&repaired).unwrap() += 1;
    }
    let now = counts(pool).await;
    assert_eq!(now, wanted);
    assert_eq!(rows(pool).await, rows_before, "only the pointer moves");

    for (id, title) in [
        (bare, "Never kept"),
        (differs, "Imported"),
        (future, "Imported"),
        (together[0], "Imported"),
        (together[1], "Imported"),
    ] {
        let (current, latest) = standing(pool, id).await;
        assert_eq!(current, title);
        assert_eq!(latest, current_id(pool, id).await, "no draft appears");
    }
    assert_eq!(standing(pool, correct).await, ("Kept".to_string(), kept));
    assert_eq!(
        standing(pool, drafted).await,
        ("Published".to_string(), draft)
    );
    for (id, waiting) in [
        (both, second_draft),
        (only_draft, its_draft),
        (staged, after_publish),
    ] {
        assert_eq!(
            standing(pool, id).await,
            ("Imported".to_string(), waiting),
            "the draft still waits"
        );
    }
    // Every draft that was ahead still is.
    assert!(
        Item::delete_revision(pool, both, second_draft)
            .await
            .unwrap()
    );
    assert_eq!(standing(pool, both).await.1, first_draft);
    // And with none left, the version they were ahead of, made in the same
    // second as the first of them, does not pass for one.
    assert!(
        Item::delete_revision(pool, both, first_draft)
            .await
            .unwrap()
    );
    assert_eq!(
        standing(pool, both).await.1,
        current_id(pool, both).await,
        "no draft appears"
    );

    // Dated by the migration, saying what it is, in the state the item was in.
    let (created, log, state, days, author): (i64, String, Option<String>, Option<i32>, Uuid) =
        sqlx::query_as(
            "SELECT created, log, moderation_state, retention_days, author_id \
             FROM item_revision WHERE id = $1",
        )
        .bind(current_id(pool, differs).await)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(created >= started, "{created} is not the migration's time");
    assert!(log.contains("had no version"), "{log}");
    assert_eq!(state.as_deref(), Some("archived"));
    assert_eq!(days, Some(90000));
    assert_eq!(author, system(pool).await);

    // Again, in small batches: nothing.
    let now = counts(pool).await;
    sqlx::raw_sql("CALL versions_for_item_words(2)")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(counts(pool).await, now);
}

/// A run that stopped part way goes on where it stopped, and its batches are
/// committed one by one.
#[tokio::test(flavor = "multi_thread")]
async fn the_repair_goes_on_where_it_stopped() {
    let db = before_the_repair("bg167a_resume").await;
    let pool = db.pool();
    let mut items = Vec::new();
    for _ in 0..5 {
        items.push(item(pool, "Imported").await);
    }
    items.sort();
    // The last item cannot take a version yet: the run fails on it.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION bg167a_stop() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN IF NEW.item_id = '{}' THEN RAISE EXCEPTION 'stopped here'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER bg167a_stop BEFORE INSERT ON item_revision \
         FOR EACH ROW EXECUTE FUNCTION bg167a_stop();",
        items[4]
    )))
    .execute(pool)
    .await
    .unwrap();
    trovato_kernel::db::run_migrations(pool)
        .await
        .expect_err("the upgrade stops");
    // The five were one batch, which left nothing half done.
    assert!(counts(pool).await.values().all(|n| *n == 0));

    // In batches of two, the two batches before the one it stops on are kept.
    sqlx::raw_sql("CALL versions_for_item_words(2)")
        .execute(pool)
        .await
        .expect_err("the last batch stops");
    let kept = counts(pool).await;
    assert_eq!(
        items.iter().map(|i| kept[i]).collect::<Vec<_>>(),
        [1, 1, 1, 1, 0]
    );

    sqlx::raw_sql("DROP TRIGGER bg167a_stop ON item_revision; DROP FUNCTION bg167a_stop();")
        .execute(pool)
        .await
        .unwrap();
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    assert!(counts(pool).await.values().all(|n| *n == 1));
}
