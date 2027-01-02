#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The plans of the content listings beside five times as many items of other
//! kinds (BG11 part 5c), on a scratch database of their own with 100,000 content
//! items and 500,000 comments, media items, submissions and tags. Those are newer
//! than all content and their titles sort before it, so a listing that walks an
//! index they are in walks past every one of them first.
//!
//! What a listing reads is bounded by its page, never by the other kinds: each
//! plan is held to the rows and the database pages it read, never to a time. The
//! statements are the kernel's own, built by it or caught as it runs them.
//! Seeding is slow, so it is a target of its own.

mod common;
#[path = "gather_relationship_seed/mod.rs"]
mod follow_seed;

use std::sync::{Arc, Mutex};

use common::run_test;
use serde_json::{Value, json};
use sqlx::{Arguments, AssertSqlSafe, PgPool, postgres::PgArguments};
use tracing_subscriber::layer::SubscriberExt;
use trovato_kernel::cache::CacheLayer;
use trovato_kernel::gather::GatherQueryBuilder;
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::routes::sitemap::{ChunkStart, plain_statements};
use trovato_kernel::search::{SearchService, SearchVisibility};
use uuid::Uuid;

/// Content items, `n` from 1, of two types by 200 authors, one in ten a draft and
/// one in 50 promoted. One in 100 has the word searched for, and half of those are
/// drafts.
const CONTENT: i64 = 100_000;
const WITH_THE_WORD: i64 = CONTENT / 100;
const PUBLISHED: i64 = CONTENT / 10 * 9;
const WORD: &str = "harbour";

const CONTENT_ITEMS: &str = "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky, \
                       fields, search_vector, kind) \
     SELECT md5('content' || n)::uuid, CASE WHEN n % 4 = 0 THEN 'page' ELSE 'post' END, \
            'Story ' || n, md5('author' || n % 200)::uuid, (n % 10 <> 0)::int, n, n, \
            (n % 50 = 7)::int, (n % 5000 = 7)::int, '{}', \
            CASE WHEN n % 200 IN (7, 10) THEN '''harbour'':1 ''story'':2' ELSE '''story'':1' END::tsvector, 0 \
     FROM generate_series($1::bigint, $2::bigint) n";

/// No comment has the word: a post is found by its comments too, so a search
/// reads those that have it, by an index of their own.
const COMMENTS: &str = "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                       search_vector, kind, host_id, thread) \
     SELECT md5('comment' || n)::uuid, 'comment', '', md5('author' || n % 200)::uuid, 1, \
            200000 + n, 200000 + n, '{\"body\": {\"value\": \"seed\"}}', '''repli'':1'::tsvector, 1, \
            md5('content' || 1 + n % 100000)::uuid, lpad(n::text, 8, '0') \
     FROM generate_series($1::bigint, $2::bigint) n";

/// Media, submissions and tags: one in five has the word.
const OTHERS: &str = "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                       search_vector, kind) \
     SELECT md5('other' || n)::uuid, \
            CASE WHEN n % 20 < 12 THEN 'photo' WHEN n % 20 < 17 THEN 'contact' ELSE 'tag' END, \
            'Alpha ' || n, md5('author' || n % 200)::uuid, 1, 200000 + n, 200000 + n, '{}', \
            CASE WHEN n % 5 = 0 THEN '''alpha'':1 ''harbour'':2' ELSE '''alpha'':1' END::tsvector, \
            CASE WHEN n % 20 < 12 THEN 5 WHEN n % 20 < 17 THEN 3 ELSE 2 END \
     FROM generate_series($1::bigint, $2::bigint) n";

/// Seed `item`, whose constraints and indexes are dropped first and its own
/// indexes built again after: a row at a time through each of them takes minutes.
/// Two sorts are left out, since none of these statements can read them and they take
/// as long: one whose condition leaves content out, but for the comments' words, which search
/// reads, and the one that finds an item by the value of a field.
async fn seed(pool: &PgPool, reader: Uuid) {
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_indexdef(x.indexrelid) FROM pg_index x \
         JOIN pg_class i ON i.oid = x.indexrelid \
         WHERE x.indrelid = 'item'::regclass \
           AND pg_get_indexdef(x.indexrelid) NOT LIKE '%gin (fields)%' AND (i.relname = 'idx_item_comment_words' \
            OR COALESCE(pg_get_expr(x.indpred, x.indrelid), '') \
               !~ '(kind = [1-9]|(category_id|host_id|retention_days) IS NOT NULL)')",
    )
    .fetch_all(pool)
    .await
    .expect("read the indexes");
    sqlx::raw_sql(
        "CREATE TABLE bench_follow (follower_id uuid NOT NULL, followed_id uuid NOT NULL); \
         CREATE UNIQUE INDEX bench_follow_key ON bench_follow (follower_id, followed_id); \
         ALTER TABLE item SET (autovacuum_enabled = false); \
         ALTER TABLE item DISABLE TRIGGER USER; \
         DO $$ DECLARE c record; BEGIN \
           FOR c IN SELECT conrelid::regclass AS t, conname FROM pg_constraint \
                    WHERE contype = 'f' AND 'item'::regclass IN (conrelid, confrelid) \
           LOOP EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', c.t, c.conname); END LOOP; \
           ALTER TABLE item DROP CONSTRAINT item_pkey; \
           FOR c IN SELECT indexrelid::regclass AS i FROM pg_index \
                    WHERE indrelid = 'item'::regclass \
           LOOP EXECUTE format('DROP INDEX %s', c.i); END LOOP; END $$; \
         ALTER TABLE item SET UNLOGGED",
    )
    .execute(pool)
    .await
    .expect("bare the table");
    // The follow feed's reader follows 40 of the authors.
    sqlx::query(
        "INSERT INTO bench_follow SELECT $1, md5('author' || n)::uuid FROM generate_series(1, 40) n",
    )
    .bind(reader)
    .execute(pool)
    .await
    .expect("follow");
    let insert = async |sql: &'static str, from: i64, to: i64| {
        sqlx::query(sql)
            .bind(from)
            .bind(to)
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    // The content first, and the rest beside each other.
    insert(CONTENT_ITEMS, 1, CONTENT).await;
    tokio::join!(
        insert(COMMENTS, 1, 150_000),
        insert(COMMENTS, 150_001, 300_000),
        insert(OTHERS, 1, 200_000),
    );
    // A few at a time: the server has other tests to run.
    let waiting = Arc::new(Mutex::new(indexes));
    let build = async || {
        let mut conn = pool.acquire().await.expect("a connection to build with");
        sqlx::raw_sql("SET maintenance_work_mem = '256MB'")
            .execute(&mut *conn)
            .await
            .expect("sort in memory");
        loop {
            let Some(index) = waiting.lock().unwrap().pop() else {
                break;
            };
            sqlx::query(AssertSqlSafe(index.clone()))
                .execute(&mut *conn)
                .await
                .unwrap_or_else(|e| panic!("{index}: {e}"));
        }
    };
    tokio::join!(build(), build(), build());
    // So that an index only scan is one: nothing else has this database open.
    sqlx::query("VACUUM ANALYZE item, bench_follow")
        .execute(pool)
        .await
        .expect("vacuum");
}

/// The text of every statement that names `item` and was run while it listened.
#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Heard {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Text(Option<String>, Option<String>);
        impl tracing::field::Visit for Text {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                match field.name() {
                    "db.statement" if !value.trim().is_empty() => self.1 = Some(value.to_string()),
                    "summary" => self.0 = Some(value.to_string()),
                    _ => {}
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut text = Text(None, None);
        event.record(&mut text);
        // The whole statement where it is longer than its summary.
        if let Some(sql) = text.1.or(text.0)
            && sql.contains("FROM item")
        {
            self.0.lock().unwrap().push(sql);
        }
    }
}

/// The statements over `item` that `run` runs, and what it returns.
async fn statements_of<T>(run: impl Future<Output = T>) -> (Vec<String>, T) {
    let heard = Heard::default();
    let listening =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(heard.clone()));
    let returned = run.await;
    drop(listening);
    let statements = heard.0.lock().unwrap().clone();
    (statements, returned)
}

/// What a plan read.
#[derive(Debug, Default)]
struct Read {
    /// The rows of `item` and the entries of its indexes, over all loops, those
    /// dropped included.
    rows: f64,
    /// The pages of the whole statement, found in memory or not.
    buffers: f64,
    /// Each scan of `item`: its kind and its index.
    scans: Vec<(String, String)>,
    /// The rows an index only scan had to look up in the table.
    fetched: f64,
}

fn read_by(plan: &Value) -> Read {
    let root = &plan[0]["Plan"];
    let number = |node: &Value, key: &str| node[key].as_f64().unwrap_or(0.0);
    let mut read = Read {
        buffers: number(root, "Shared Hit Blocks") + number(root, "Shared Read Blocks"),
        ..Read::default()
    };
    let mut open = vec![root];
    while let Some(node) = open.pop() {
        open.extend(node["Plans"].as_array().into_iter().flatten());
        let index = node["Index Name"].as_str().unwrap_or_default();
        // A bitmap's index names no table.
        if node["Relation Name"] == "item" || index.starts_with("idx_item_") {
            read.rows += number(node, "Actual Loops")
                * (number(node, "Actual Rows")
                    + number(node, "Rows Removed by Filter")
                    + number(node, "Rows Removed by Index Recheck"));
            read.fetched += number(node, "Heap Fetches");
            let scan = node["Node Type"].as_str().unwrap_or_default();
            read.scans.push((scan.to_string(), index.to_string()));
        }
    }
    read
}

/// The values bound to a statement, in order.
macro_rules! args {
    ($($value:expr),* $(,)?) => {{
        let mut args = PgArguments::default();
        $(args.add($value).unwrap();)*
        args
    }};
}

/// The plans read so far, and what is wrong with them.
struct Plans<'a> {
    pool: &'a PgPool,
    wrong: Vec<String>,
}

impl Plans<'_> {
    /// Run `sql` with `args`, and hold what it reads to `rows` rows and
    /// index entries and `buffers` pages. With `index_only`, to index only scans
    /// that look up no row.
    async fn hold(
        &mut self,
        what: &str,
        sql: &str,
        args: PgArguments,
        (rows, buffers): (i64, i64),
        index_only: bool,
    ) {
        let explain = format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}");
        let plan: Value = sqlx::query_scalar_with(AssertSqlSafe(explain), args)
            .fetch_one(self.pool)
            .await
            .unwrap_or_else(|e| panic!("{what}: {e}\n{sql}"));
        let read = read_by(&plan);
        println!(
            "{what}: {} rows, {} buffers, {:?}",
            read.rows, read.buffers, read.scans
        );
        let mut wrong = Vec::new();
        if read.scans.is_empty() {
            wrong.push("no scan of item found in the plan".to_string());
        }
        if read.scans.iter().any(|(scan, _)| scan == "Seq Scan") {
            wrong.push("reads item in sequence".to_string());
        }
        if read.rows > rows as f64 {
            wrong.push(format!("{} rows for {rows}", read.rows));
        }
        if read.buffers > buffers as f64 {
            wrong.push(format!("{} buffers for {buffers}", read.buffers));
        }
        if index_only
            && (read.fetched > 0.0 || read.scans.iter().any(|(s, _)| s != "Index Only Scan"))
        {
            wrong.push(format!(
                "not from an index alone: {:?}, {} rows looked up",
                read.scans, read.fetched
            ));
        }
        if !wrong.is_empty() {
            println!("{sql}\n{plan:#}");
            self.wrong.push(format!("{what}: {}", wrong.join("; ")));
        }
    }
}

/// A page statement of the gather `definition`, 10 to a page, and its count.
fn gather(definition: Value) -> (String, String) {
    let builder =
        GatherQueryBuilder::new(serde_json::from_value(definition).unwrap(), LIVE_STAGE_ID)
            .with_tenant(DEFAULT_TENANT_ID);
    (builder.build(1, 10), builder.build_count())
}

#[test]
fn a_content_listing_reads_past_no_other_kind() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p5c_plans").await;
        let pool = db.pool();
        let reader = Uuid::now_v7();
        seed(pool, reader).await;
        let mut plans = Plans {
            pool,
            wrong: Vec::new(),
        };
        let unbound = PgArguments::default;

        // Gathers: newest first over every type and over one, an author's posts and
        // the count of a listing.
        let status = json!({ "field": "status", "operator": "equals", "value": 1 });
        let author: Uuid = sqlx::query_scalar("SELECT md5('author7')::uuid")
            .fetch_one(pool)
            .await
            .unwrap();
        let newest = |more: Value| {
            let mut definition = json!({ "base_table": "item", "filters": [status],
                "sorts": [{ "field": "created", "direction": "desc" }] });
            for (key, value) in more.as_object().unwrap() {
                definition[key] = value.clone();
            }
            definition
        };
        let (page, count) = gather(newest(json!({})));
        plans
            .hold("newest first", &page, unbound(), (30, 30), false)
            .await;
        plans
            .hold(
                "the count of a listing",
                &count,
                unbound(),
                (PUBLISHED, 300),
                true,
            )
            .await;
        let (page, _) = gather(newest(json!({ "item_type": "page" })));
        plans
            .hold(
                "newest first of one type",
                &page,
                unbound(),
                (200, 60),
                false,
            )
            .await;
        let (page, _) = gather(newest(json!({ "filters": [status,
            { "field": "author_id", "operator": "equals", "value": author }] })));
        plans
            .hold("an author's posts", &page, unbound(), (20, 60), false)
            .await;

        // The follow feed: one probe for each of the 40 authors followed.
        follow_seed::register_tables();
        let feed = follow_seed::page_sql(&follow_seed::follow_feed(), reader, 1);
        plans
            .hold(
                "the follow feed",
                &feed,
                unbound(),
                (40 * 20 + 20, 2_000),
                false,
            )
            .await;

        // The front page, as it asks: three times the ten it shows.
        let (front, promoted) = statements_of(Item::list_promoted(pool, 30, 0)).await;
        let promoted = promoted.unwrap();
        assert_eq!(promoted.len(), 30);
        assert!(
            promoted[..20].iter().all(Item::is_sticky) && !promoted[20].is_sticky(),
            "the sticky ones come first"
        );
        let [front] = front.as_slice() else {
            panic!("one statement: {front:#?}")
        };
        plans
            .hold(
                "the promoted front page",
                front,
                args!(LIVE_STAGE_ID, 30_i64, 0_i64),
                // And each item's stored count of comments, by its key.
                (60, 200),
                false,
            )
            .await;

        // The sitemap: a chunk of 2,000 from the top, one further down, and the walk.
        const CHUNK: usize = 2_000;
        let (walk, first) = plain_statements(None, None, CHUNK);
        let starts: Vec<(i64, Uuid)> = sqlx::query_as(AssertSqlSafe(walk.clone()))
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(starts.len() as i64, PUBLISHED / CHUNK as i64);
        let key = |n: usize| ChunkStart {
            changed: starts[n].0,
            id: starts[n].1,
        };
        let (_, tenth) = plain_statements(Some(&key(9)), Some(&key(10)), CHUNK);
        for (what, chunk) in [
            ("a sitemap chunk", first),
            ("the tenth sitemap chunk", tenth),
        ] {
            plans
                .hold(what, &chunk, unbound(), (CHUNK as i64 + 1, 60), true)
                .await;
        }
        plans
            .hold(
                "the sitemap walk",
                &walk,
                unbound(),
                (PUBLISHED, 1_500),
                true,
            )
            .await;

        // The admin content list by each of its orders, and its count.
        for (what, order) in [
            ("the admin list by date", "changed DESC"),
            (
                "the admin list by title",
                "lower(title) COLLATE trovato_natural ASC",
            ),
            (
                "the admin list by title, backwards",
                "lower(title) COLLATE trovato_natural DESC",
            ),
        ] {
            let (ran, listed) = statements_of(Item::admin_page(
                pool, None, None, None, None, false, None, order, 50, 0,
            ))
            .await;
            assert_eq!(listed.unwrap().1, CONTENT, "{what}");
            let [list, count] = ran.as_slice() else {
                panic!("a list and its count: {ran:#?}")
            };
            plans
                .hold(what, list, args!(50_i64, 0_i64), (60, 100), false)
                .await;
            if order.starts_with("changed") {
                plans
                    .hold(
                        "the admin list's count",
                        count,
                        unbound(),
                        (CONTENT, 300),
                        true,
                    )
                    .await;
            }
        }

        // A word search, for a visitor and for an administrator, who finds drafts
        // too. It reads what holds the word, and each item of the page by its key.
        let redis = std::env::var("REDIS_URL").expect("REDIS_URL");
        let cache = CacheLayer::new(redis::Client::open(redis).unwrap(), Default::default());
        let search = SearchService::new(pool.clone(), cache);
        let visitor = SearchVisibility::public([LIVE_STAGE_ID]);
        let mut administrator = visitor.clone();
        administrator.admin_bypass = true;
        for (what, viewer, total) in [
            ("a visitor's search", visitor, WITH_THE_WORD / 2),
            ("an administrator's search", administrator, WITH_THE_WORD),
        ] {
            let (ran, found) = statements_of(search.search_unrecorded(WORD, &viewer, 10, 0)).await;
            assert_eq!(found.unwrap().total, total, "{what}");
            let [sql] = ran.as_slice() else {
                panic!("one statement: {ran:#?}")
            };
            // The query's own texts: the whole, its one word, what it asks for, and
            // what it leaves out.
            let word = format!("'{WORD}':*");
            let texts = vec![word.clone(), word.clone(), word, String::new()];
            let none: Vec<String> = Vec::new();
            plans
                .hold(
                    what,
                    sql,
                    args!(
                        texts,
                        vec![LIVE_STAGE_ID],
                        None::<Uuid>,
                        10_i64,
                        0_i64,
                        none.clone(),
                        Vec::<f32>::new(),
                        none,
                        None::<Vec<Uuid>>
                    ),
                    // The index's entries and the rows, each row twice more by its
                    // key (the words with the comments', and its own alone), and the
                    // page. Nothing of the 40,000 others that hold the word.
                    (WITH_THE_WORD * 4 + 10, WITH_THE_WORD * 10),
                    false,
                )
                .await;
        }

        assert!(plans.wrong.is_empty(), "{:#?}", plans.wrong);
    });
}
