#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The upkeep of field indexes beside other sessions: servers that reconcile at once, and
//! statistics that go while others read. They need no items, so each has an empty database;
//! what the indexes answer is in `field_index_test`.
//!
//! Requires Postgres.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool};
use trovato_kernel::content::ContentTypeRegistry;
use trovato_kernel::gather::{
    CategoryService, GatherConfig, GatherExtensionRegistry, GatherService, field_index,
};
use trovato_test_utils::scratch_db::ScratchDb;

const TYPE: &str = "fx_race";

struct Site {
    _db: ScratchDb,
    pool: PgPool,
    types: Arc<ContentTypeRegistry>,
    gather: Arc<GatherService>,
}

fn field(name: &str, kind: &str) -> serde_json::Value {
    json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
        "cardinality": 1, "settings": { "filterable": true } })
}

/// A database with one type of two filterable fields and no item.
async fn site(label: &str) -> Site {
    let db = common::migrated_db::migrated_scratch_db(label).await;
    let pool = db.pool().clone();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Fx race', '', true, 'Title', 'core', $2)",
    )
    .bind(TYPE)
    .bind(json!({ "fields": [field("price", "Integer"), field("day", "Date")] }))
    .execute(&pool)
    .await
    .unwrap();
    let ttl = Duration::from_secs(60);
    let types = Arc::new(ContentTypeRegistry::new(
        pool.clone(),
        ttl,
        Default::default(),
    ));
    types.reload_from_db().await.unwrap();
    let gather = GatherService::new(
        pool.clone(),
        CategoryService::new(pool.clone(), ttl, Default::default()),
        Arc::new(GatherExtensionRegistry::new()),
        GatherConfig {
            ttl,
            max_page_size: 100,
            access: Default::default(),
        },
        None,
        Default::default(),
    );
    gather.set_content_types(types.clone());
    Site {
        _db: db,
        pool,
        types,
        gather,
    }
}

impl Site {
    /// The body of the copy trigger in place.
    async fn trigger(&self) -> String {
        sqlx::query_scalar(
            "SELECT prosrc FROM pg_proc WHERE proname = 'trovato_item_filter_values'",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Wait until a session of this database waits for the lock `of`.
    async fn until_one_waits(&self, of: &str) {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE {of} AND NOT granted AND database = \
             (SELECT oid FROM pg_database WHERE datname = current_database()))"
        );
        for _ in 0..600 {
            let waits: bool = sqlx::query_scalar(AssertSqlSafe(sql.clone()))
                .fetch_one(&self.pool)
                .await
                .unwrap();
            if waits {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("nobody waited for {of}");
    }

    /// Have `other` make the field `later` filterable, in the settings and with what `sql`
    /// does, while this server waits for its turn; then what this one's turn came to.
    async fn while_another_marks(&self, sql: Option<&str>) -> field_index::Reconciled {
        let mut other = self.pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(209, 1)")
            .execute(&mut *other)
            .await
            .unwrap();
        let (pool, types) = (self.pool.clone(), self.types.clone());
        let gather = self.gather.clone();
        let waiting =
            tokio::spawn(async move { field_index::reconcile(&pool, &types, &gather).await });
        self.until_one_waits("locktype = 'advisory' AND classid = 209 AND objid = 1")
            .await;
        sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(TYPE)
            .bind(json!({ "fields": [field("price", "Integer"), field("later", "Integer")] }))
            .execute(&mut *other)
            .await
            .unwrap();
        if let Some(sql) = sql {
            sqlx::query(AssertSqlSafe(sql.to_string()))
                .execute(&mut *other)
                .await
                .unwrap();
        }
        other.commit().await.unwrap();
        waiting.await.unwrap().unwrap()
    }
}

/// Servers that reconcile at once take turns to install the copy trigger. Before they did,
/// all but one failed with `tuple concurrently updated`.
#[tokio::test]
async fn reconciling_at_once_installs_the_trigger() {
    let site = site("field_index_trigger_together").await;
    let types = site.types.list();
    let used = HashSet::new();
    for round in 0..10 {
        sqlx::query(AssertSqlSafe(format!(
            "CREATE OR REPLACE FUNCTION trovato_item_filter_values() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END; /* {round} */ $$"
        )))
        .execute(&site.pool)
        .await
        .unwrap();
        let at_once = || field_index::reconcile_with(&site.pool, &types, &used);
        let (a, b, c, d) = tokio::join!(at_once(), at_once(), at_once(), at_once());
        let changed = [a, b, c, d].map(|r| r.unwrap().trigger_changed);
        let changed = changed.iter().filter(|changed| **changed).count();
        assert_eq!(changed, 1, "one server installs it, round {round}");
    }
}

/// A server reads the fields once it has its turn, so a field another one made filterable
/// meanwhile stays copied and keeps its index: when the other installed the trigger for it,
/// and when the trigger in place, from before the field was unmarked, copied it already.
#[tokio::test]
async fn a_field_made_filterable_meanwhile_stays_copied() {
    let site = site("field_index_field_meanwhile").await;
    let reconcile = || field_index::reconcile(&site.pool, &site.types, &site.gather);
    reconcile().await.unwrap();
    let row = "INSERT INTO item_field_index \
               (item_type, field_name, kind, index_name, state, requested) \
               VALUES ('fx_race', 'later', 'number', 'item_fx_fx_race__later', 'building', 0)";
    let state = async || -> String {
        sqlx::query_scalar("SELECT state FROM item_field_index WHERE field_name = 'later'")
            .fetch_one(&site.pool)
            .await
            .unwrap()
    };
    for (round, sql) in [Some(row), None, Some(row)].into_iter().enumerate() {
        site.while_another_marks(sql).await;
        let body = site.trigger().await;
        assert!(body.contains("later"), "round {round}: {body}");
        assert_ne!(state().await, "dropping", "round {round}");

        // Unmarked and its drop done: the trigger copies it until the next run.
        sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(TYPE)
            .bind(json!({ "fields": [field("price", "Integer")] }))
            .execute(&site.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item_field_index WHERE field_name = 'later'")
            .execute(&site.pool)
            .await
            .unwrap();
        assert!(site.trigger().await.contains("later"), "round {round}");
    }
}

/// A field's statistics are dropped while no other statement reads `item`. A statement being
/// planned holds no more than the table's weakest lock, which `DROP STATISTICS` does not
/// wait for, and it failed with `cache lookup failed for statistics object` when they went
/// between two of its steps. Waiting for it holds nobody else up for long.
#[tokio::test]
async fn statistics_are_dropped_beside_no_reader() {
    let site = site("field_index_stats_drop").await;
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();
    field_index::drain_with(&site.pool, 0).await.unwrap();
    let (field, index): (String, String) = sqlx::query_as(
        "SELECT field_name, index_name FROM item_field_index f WHERE item_type = $1 \
         AND EXISTS (SELECT 1 FROM pg_statistic_ext WHERE stxname = \
         replace(f.index_name, 'item_fx_', 'item_fs_')) ORDER BY field_name LIMIT 1",
    )
    .bind(TYPE)
    .fetch_one(&site.pool)
    .await
    .unwrap();
    let there = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM pg_statistic_ext WHERE stxname = $1")
            .bind(index.replace("item_fx_", "item_fs_"))
            .fetch_one(&site.pool)
            .await
            .unwrap()
    };
    assert_eq!(there().await, 1);
    // The index's own drop waits for the reader below by itself, so it is gone before.
    sqlx::query(AssertSqlSafe(format!("DROP INDEX {index}")))
        .execute(&site.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE item_field_index SET state = 'dropping', requested = 0, started = NULL \
         WHERE item_type = $1 AND field_name = $2",
    )
    .bind(TYPE)
    .bind(&field)
    .execute(&site.pool)
    .await
    .unwrap();

    let mut reader = site.pool.begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM item WHERE false")
        .execute(&mut *reader)
        .await
        .unwrap();
    let pool = site.pool.clone();
    let drain = tokio::spawn(async move { field_index::drain_with(&pool, 0).await });
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < until {
        // Behind a lock that waited without limit it would wait for `reader`, for good.
        let page = sqlx::query("SELECT count(*) FROM item WHERE false").execute(&site.pool);
        let page = tokio::time::timeout(Duration::from_secs(10), page).await;
        page.expect("a page waits no longer than the drop does")
            .unwrap();
        assert_eq!(there().await, 1, "dropped beside a reader");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!drain.is_finished(), "it waits for the reader");
    reader.commit().await.unwrap();
    assert_eq!(drain.await.unwrap().unwrap(), 1);
    assert_eq!(there().await, 0);
}
