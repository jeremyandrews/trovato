#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plans of a thread's reads, on a scratch database of their own with one
//! comment of 100,000 replies. Seeding it is slow, so it is a target of its own
//! beside `comment_items_test`.

mod common;

use common::run_test;
use serde_json::Value;
use trovato_kernel::content::comment_kind::{self, ThreadCursor, ThreadOrder};
use uuid::Uuid;

/// Every node of an `EXPLAIN (FORMAT JSON)` plan.
fn nodes(plan: &Value) -> Vec<Value> {
    let mut all = vec![plan[0]["Plan"].clone()];
    let mut i = 0;
    while i < all.len() {
        if let Some(children) = all[i]["Plans"].as_array().cloned() {
            all.extend(children);
        }
        i += 1;
    }
    all
}

/// The rows a scan node read over all its loops, those it dropped included.
fn rows_read(node: &Value) -> f64 {
    let of = |key: &str| node[key].as_f64().unwrap_or(0.0);
    (of("Actual Rows") + of("Rows Removed by Filter") + of("Rows Removed by Index Recheck"))
        * of("Actual Loops")
}

/// `EXPLAIN (ANALYZE)` of one page's statement, bound as `read_thread` binds it.
async fn explain(
    pool: &sqlx::PgPool,
    host: Uuid,
    order: ThreadOrder,
    after: Option<&ThreadCursor>,
    limit: i64,
) -> Value {
    let statement = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        comment_kind::thread_sql(order)
    );
    let query = sqlx::query_scalar(sqlx::AssertSqlSafe(statement)).bind(host);
    match comment_kind::start_of(order, after) {
        ThreadCursor::Key(key) => query.bind(key),
        ThreadCursor::Root { root, last } => query.bind(root).bind(last),
        ThreadCursor::Date { created, id } => query.bind(created).bind(id),
    }
    .bind(limit)
    .fetch_one(pool)
    .await
    .expect("explain the read")
}

/// The three reads on a comment with 100,000 replies: each uses its partial
/// index, sorts nothing and reads one page of comment rows, a newest first
/// page one root key more per root it starts; and the next page resumes
/// inside the comment the first stopped in.
#[test]
fn a_page_of_a_hundred_thousand_replies_reads_one_page() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p8_plans").await;
        let pool = db.pool();
        for sql in [
            "ALTER TABLE item DISABLE TRIGGER USER",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
        let tenant: Uuid = sqlx::query_scalar("SELECT id FROM tenant ORDER BY created LIMIT 1")
            .fetch_one(pool)
            .await
            .unwrap();
        let (busy, quiet) = (Uuid::now_v7(), Uuid::now_v7());
        // Two hosts, so an index led by anything but the host reads too much.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind) \
             SELECT id, 'page', 'host', $2, 1, 1, 1, 0, 0, '{}', 'en', $3, 0 \
             FROM unnest($1::uuid[]) id",
        )
        .bind(vec![busy, quiet])
        .bind(Uuid::nil())
        .bind(tenant)
        .execute(pool)
        .await
        .expect("seed the hosts");
        // Three roots; the newest has the replies.
        let mut keys: Vec<String> = (1..=3).map(comment_kind::segment).collect();
        let replied = keys[2].clone();
        keys.extend((1..=100_000).map(|n| format!("{replied}.{}", comment_kind::segment(n))));
        let quiet_keys: Vec<String> = (1..=20_000).map(comment_kind::segment).collect();
        for (host, keys) in [(busy, &keys), (quiet, &quiet_keys)] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, \
                                   promote, sticky, fields, language, tenant_id, host_id, \
                                   thread, kind) \
                 SELECT md5($1::text || k)::uuid, 'comment', '', $3, 1, n, n, 0, 0, \
                        '{\"body\": {\"value\": \"seed\", \"format\": \"filtered_html\"}}', \
                        'en', $4, $1, k, 1 \
                 FROM unnest($2::text[]) WITH ORDINALITY AS t(k, n)",
            )
            .bind(host)
            .bind(keys)
            .bind(Uuid::nil())
            .bind(tenant)
            .execute(pool)
            .await
            .expect("seed the thread");
        }
        sqlx::query("ANALYZE item").execute(pool).await.unwrap();

        const PAGE: usize = 50;
        let deep = format!("{replied}.{}", comment_kind::segment(90_000));
        let newest = ThreadOrder::NewestFirst;
        for (what, order, cursor, index, extra) in [
            (
                "oldest first",
                ThreadOrder::OldestFirst,
                Some(ThreadCursor::Key(deep.clone())),
                "idx_item_comment_thread",
                0.0,
            ),
            ("newest first", newest, None, "idx_item_comment_thread", 1.0),
            (
                "newest first, inside a root",
                newest,
                Some(ThreadCursor::Root {
                    root: replied.clone(),
                    last: deep.clone(),
                }),
                "idx_item_comment_thread",
                0.0,
            ),
            (
                "flat",
                ThreadOrder::Flat { newest_first: true },
                Some(ThreadCursor::Date {
                    created: 90_000,
                    id: Uuid::max(),
                }),
                "idx_item_comment_flat",
                0.0,
            ),
        ] {
            let plan = explain(pool, busy, order, cursor.as_ref(), PAGE as i64).await;
            let all = nodes(&plan);
            println!("{what}: {plan:#}");
            assert!(
                !all.iter()
                    .any(|n| n["Node Type"] == "Seq Scan" || n["Node Type"] == "Bitmap Heap Scan"),
                "{what}: {plan:#}"
            );
            assert!(
                all.iter()
                    .filter(|n| n["Node Type"] == "Sort")
                    .all(|n| n["Actual Rows"].as_f64().unwrap() <= PAGE as f64),
                "{what} sorts no more than the page: {plan:#}"
            );
            let scans: Vec<&Value> = all
                .iter()
                .filter(|n| n["Relation Name"] == "item")
                .collect();
            assert!(
                scans.iter().any(|n| n["Index Name"] == index),
                "{what} reads {index}: {plan:#}"
            );
            let read: f64 = scans.iter().map(|n| rows_read(n)).sum();
            assert!(
                read <= PAGE as f64 + extra,
                "{what} read {read} rows: {plan:#}"
            );
        }
        // The walk to the next root uses the roots' own index.
        let end = ThreadCursor::Root {
            root: replied.clone(),
            last: format!("{replied}/"),
        };
        let plan = explain(pool, busy, newest, Some(&end), PAGE as i64).await;
        println!("newest first, the next roots: {plan:#}");
        assert!(
            nodes(&plan)
                .iter()
                .any(|n| n["Index Name"] == "idx_item_comment_roots"),
            "{plan:#}"
        );

        // The pages themselves: the root, then its replies, and on.
        let first = comment_kind::read_thread(pool, busy, newest, None, PAGE)
            .await
            .unwrap();
        assert_eq!(first.comments.len(), PAGE);
        assert_eq!(first.comments[0].thread, replied);
        assert_eq!(
            first.comments[49].thread,
            format!("{replied}.{}", comment_kind::segment(49))
        );
        let second = comment_kind::read_thread(pool, busy, newest, first.next.as_ref(), PAGE)
            .await
            .unwrap();
        assert_eq!(
            second.comments[0].thread,
            format!("{replied}.{}", comment_kind::segment(50))
        );
        assert_eq!(second.comments.len(), PAGE);

        // Comments held back are left out by the database: a page returns the
        // ones a visitor sees, however many are not.
        sqlx::query("UPDATE item SET status = 2 WHERE host_id = $1 AND thread <> ALL($2)")
            .bind(quiet)
            .bind(&quiet_keys[..3])
            .execute(pool)
            .await
            .expect("hold the others back");
        for order in [
            ThreadOrder::OldestFirst,
            newest,
            ThreadOrder::Flat { newest_first: true },
        ] {
            let plan = explain(pool, quiet, order, None, PAGE as i64).await;
            assert_eq!(plan[0]["Plan"]["Actual Rows"], 3.0, "{order:?}: {plan:#}");
        }
    });
}

/// Writing many items on a site that had none reads each by its key: the search
/// words of an item, its comments' among them, never cost a scan of `item`,
/// whose plan the session would keep as the table grows.
#[test]
fn the_search_words_of_an_item_never_scan_the_items() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p9_bulk").await;
        let mut tx = db.pool().begin().await.unwrap();
        for sql in [
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
             sticky, fields, language) \
             SELECT gen_random_uuid(), 'page', 'item ' || n, \
             '00000000-0000-0000-0000-000000000000', 1, n, n, 0, 0, '{}', 'en' \
             FROM generate_series(1, 500) n",
            "UPDATE item SET title = title || ' again' WHERE id = (SELECT min(id::text)::uuid FROM item)",
        ] {
            sqlx::query(sql).execute(&mut *tx).await.expect(sql);
        }
        let read: i64 = sqlx::query_scalar(
            "SELECT seq_tup_read FROM pg_stat_xact_user_tables WHERE relname = 'item'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        // The update's own statement reads the table twice at most.
        assert!(read <= 1_000, "{read} rows of item were read by scans");
    });
}
