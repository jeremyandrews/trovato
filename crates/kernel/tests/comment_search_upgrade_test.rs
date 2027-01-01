#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The upgrade that gives each comment a search entry of its own (BG11 part 11), file by
//! file, while the release before it still serves and posts comments: what it finds, and
//! what the new one finds, in between.
//!
//! Requires Postgres (a user allowed to create a database).

mod common;

use std::collections::BTreeSet;

use serde_json::json;
use sqlx::PgPool;
use trovato_kernel::cache::CacheLayer;
use trovato_kernel::search::{SearchService, SearchVisibility};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// The files of the upgrade, in their order, by what follows their version.
const FILES: [&str; 8] = [
    "search_index_without_comments",
    "drop_idx_item_listed_search",
    "comment_search_entries",
    "comment_search_entries_run",
    "comment_search_index",
    "comment_search_switch",
    "comment_search_hosts_run",
    "comment_search_done",
];

/// Run the migrations up to and with the one named `last`.
async fn migrate_to(pool: &PgPool, last: &str) {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
    let limit = migrator
        .iter()
        .find(|m| m.description.replace(' ', "_") == last)
        .unwrap_or_else(|| panic!("no migration is named {last}"))
        .version;
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version <= limit)
        .cloned()
        .collect();
    migrator
        .run(pool)
        .await
        .unwrap_or_else(|e| panic!("{last}: {e}"));
}

/// An item named `title`, or on `host` at `thread` a comment that says it.
async fn item(pool: &PgPool, on: Option<(Uuid, &str, i16)>, words: &str) -> Uuid {
    let id = Uuid::now_v7();
    let (host, thread, status) = match on {
        Some((host, thread, status)) => (Some(host), Some(thread), status),
        None => (None, None, 1),
    };
    let (item_type, title, fields) = match host {
        Some(_) => (
            "comment",
            "",
            json!({ "body": { "value": words, "format": "plain_text" } }),
        ),
        None => ("page", words, json!({})),
    };
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                           item_group_id, host_id, thread) \
         VALUES ($1, $2, $3, $4, $5, 1, 1, $6, $1, $7, $8)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(Uuid::nil())
    .bind(status)
    .bind(fields)
    .bind(host)
    .bind(thread)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// What the release before finds for `word`: it reads the items' own vectors.
async fn old_finds(pool: &PgPool, word: &str) -> BTreeSet<Uuid> {
    let found: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM item WHERE search_vector @@ to_tsquery('english', $1) \
         AND kind = 0 AND status = 1",
    )
    .bind(format!("'{word}':*"))
    .fetch_all(pool)
    .await
    .unwrap();
    found.into_iter().collect()
}

async fn new_finds(search: &SearchService, word: &str) -> BTreeSet<Uuid> {
    let live = trovato_kernel::models::stage::LIVE_STAGE_ID;
    let found = search
        .search_unrecorded(word, &SearchVisibility::public([live]), 50, 0)
        .await
        .unwrap_or_else(|e| panic!("{word}: {e:#}"));
    assert_eq!(found.total, found.results.len() as i64, "{word}");
    found.results.into_iter().map(|r| r.id).collect()
}

/// The comments of `host` whose entry has words.
async fn entries(pool: &PgPool, host: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT thread FROM item WHERE host_id = $1 AND kind = 1 \
         AND COALESCE(search_vector, '') <> ''::tsvector ORDER BY thread",
    )
    .bind(host)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn vector(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT search_vector::text FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// No comment stops being found between the files: the release before finds an item by
/// the words in its own vector until the switch, and this one by the entries from the
/// switch on. A comment that is hidden meanwhile is found by neither.
#[test]
fn no_comment_is_lost_between_the_files() {
    common::run_test(async {
        let db: ScratchDb =
            common::migrated_db::scratch_db_migrated_before("p11up", FILES[0]).await;
        let pool = db.pool();
        let redis = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
        let cache = CacheLayer::new(redis::Client::open(redis).unwrap(), Default::default());
        let search = SearchService::new(pool.clone(), cache);

        let (first, second, alone) = (
            item(pool, None, "first post").await,
            item(pool, None, "second post").await,
            item(pool, None, "alone").await,
        );
        item(pool, Some((first, "1", 1)), "harbour").await;
        item(pool, Some((first, "1.1", 1)), "lantern").await;
        item(pool, Some((first, "2", 0)), "unseen").await;
        item(pool, Some((first, "2.1", 1)), "below unseen").await;
        let other = item(pool, Some((second, "1", 1)), "harbour and beacon").await;
        let gone = item(pool, Some((second, "2", 1)), "regret").await;
        let (both, one) = (BTreeSet::from([first, second]), BTreeSet::from([first]));
        let nobody = BTreeSet::new();
        for (word, by) in [("harbour", &both), ("lantern", &one), ("unseen", &nobody)] {
            assert_eq!(&old_finds(pool, word).await, by, "before, {word}");
        }

        // Whoever writes a comment now writes its entry, and its item's vector as well.
        for file in &FILES[..3] {
            migrate_to(pool, file).await;
            assert_eq!(old_finds(pool, "harbour").await, both, "{file}");
        }
        assert!(
            entries(pool, first).await.is_empty(),
            "made by the next file"
        );
        item(pool, Some((first, "3", 1)), "meanwhile").await;
        assert_eq!(old_finds(pool, "meanwhile").await, one);
        assert_eq!(entries(pool, first).await, ["3"]);

        // In batches, whose bounds fall inside a thread and between two.
        sqlx::query("CALL comment_search_entries(2)")
            .execute(pool)
            .await
            .expect("the entries");
        assert_eq!(entries(pool, first).await, ["1", "1.1", "3"]);
        assert_eq!(entries(pool, second).await, ["1", "2"]);
        for file in &FILES[3..6] {
            migrate_to(pool, file).await;
            assert_eq!(old_finds(pool, "harbour").await, both, "{file}");
            assert_eq!(old_finds(pool, "meanwhile").await, one, "{file}");
        }

        // The switch: this release finds every comment, one written since too.
        for (word, by) in [
            ("harbour", &both),
            ("lantern", &one),
            ("meanwhile", &one),
            ("unseen", &nobody),
        ] {
            assert_eq!(
                &new_finds(&search, word).await,
                by,
                "after the switch, {word}"
            );
        }
        item(pool, Some((alone, "1", 1)), "late").await;
        assert_eq!(new_finds(&search, "late").await, BTreeSet::from([alone]));
        // Hidden now, and in the item's vector until then.
        sqlx::query("UPDATE item SET status = 3 WHERE id = $1")
            .bind(gone)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(new_finds(&search, "regret").await, nobody);
        assert_eq!(old_finds(pool, "regret").await, nobody);
        assert_eq!(new_finds(&search, "beacon").await, BTreeSet::from([second]));
        assert_eq!(old_finds(pool, "harbour").await, one, "the second is done");

        sqlx::query("CALL comment_search_hosts(1)")
            .execute(pool)
            .await
            .expect("the items");
        for file in &FILES[6..] {
            migrate_to(pool, file).await;
        }
        assert_eq!(vector(pool, first).await, "'first':1A 'post':2A");
        assert_eq!(vector(pool, second).await, "'post':2A 'second':1A");
        for (word, by) in [
            ("harbour", &both),
            ("lantern", &one),
            ("meanwhile", &one),
            ("unseen", &nobody),
            ("regret", &nobody),
        ] {
            assert_eq!(&new_finds(&search, word).await, by, "at the end, {word}");
        }
        // Nothing of the move stays, and a write still works.
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM pg_proc WHERE proname IN \
                       ('comment_words', 'comment_search_entries', 'comment_search_hosts')) \
                  + (SELECT count(*) FROM pg_class WHERE relname = 'comment_search_host_left')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(left, 0);
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(other)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(new_finds(&search, "harbour").await, one);
    });
}
