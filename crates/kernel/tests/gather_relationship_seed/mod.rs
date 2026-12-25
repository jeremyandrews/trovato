//! The data set and the four queries of the relationship gather benchmark and
//! its plan test (B379b), shared by `gather_relationship_bench_test` and
//! `gather_relationship_plan_test` through `#[path]`.
//!
//! Everything lives in one schema the caller names. It holds a copy of `item`
//! (the same columns and the same indexes as the migrated table, read from
//! `public.item` at seed time, so a migration that loses the composite index
//! loses it here too), the follow, term and mute tables, and the viewers.
//! A pool whose connections search that schema first runs the gather engine
//! unchanged: the builder writes `"item"`, the schema's copy answers. The
//! schema is dropped with `DROP SCHEMA ... CASCADE`.
//!
//! Every page of the seed is all visible, whatever else the server is doing:
//! see [`freeze`].
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sqlx::{AssertSqlSafe, PgConnection, PgPool, postgres::PgPoolOptions};
use trovato_kernel::gather::{
    CategoryService, DisplayFormat, GatherConfig, GatherExtensionRegistry, GatherQueryBuilder,
    GatherService, JoinableTable, PagerConfig, PagerStyle, QueryContext, QueryDefinition,
    QueryDisplay, register_joinable_table,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// How big a data set is.
#[derive(Clone, Copy)]
pub struct Scale {
    pub users: i64,
    pub items: i64,
    pub terms: i64,
    /// Viewers per cohort.
    pub viewers: i64,
}

pub const FOLLOWS: i64 = 500;
pub const FOLLOWED_TERMS: i64 = 50;
pub const MUTES: i64 = 20;

pub fn register_tables() {
    let unique = |cols: &[&str]| vec![cols.iter().map(|c| c.to_string()).collect::<Vec<_>>()];
    for (table, key) in [
        ("bench_follow", &["follower_id", "followed_id"][..]),
        ("bench_follow_term", &["follower_id", "term_id"][..]),
        ("bench_mute", &["muter_id", "muted_id"][..]),
        ("bench_item_term", &["item_id", "term_id"][..]),
    ] {
        register_joinable_table(JoinableTable {
            table: table.into(),
            columns: None,
            unique_keys: unique(key),
            row_scope: None,
        })
        .unwrap();
    }
}

/// A pool whose connections search `schema` first.
pub async fn scoped_pool(database_url: &str, schema: &str) -> PgPool {
    let path = format!("SET search_path TO {schema}, public");
    PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            let path = path.clone();
            Box::pin(async move {
                sqlx::raw_sql(AssertSqlSafe(path))
                    .execute(&mut *conn)
                    .await?;
                Ok(())
            })
        })
        .connect(database_url)
        .await
        .unwrap()
}

/// A schema name no other invocation uses.
pub fn unique_schema(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

pub async fn drop_schema(admin: &PgPool, schema: &str) {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE"
    )))
    .execute(admin)
    .await
    .unwrap();
}

pub async fn schema_exists(admin: &PgPool, schema: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname = $1)")
        .bind(schema)
        .fetch_one(admin)
        .await
        .unwrap()
}

/// The seeded tables a query of [`queries`] can read, and the viewers.
const TABLES: [&str; 6] = [
    "item",
    "bench_follow",
    "bench_follow_term",
    "bench_mute",
    "bench_item_term",
    "bench_viewer",
];

/// Write `table` again as frozen rows, in the transaction that created it, so
/// its pages are all visible from the commit on.
///
/// The planner prices an index only scan by the share of the table's pages
/// that are all visible, and `VACUUM` marks a page so only when every snapshot
/// and every writing transaction still open in the database is newer than the
/// page's rows. While one is older (another test's, an autovacuum worker's
/// `ANALYZE`) it marks none, and at this seed's scale the follow feed's probe
/// of `(author_id, created DESC, id DESC)` then costs more than a bitmap scan
/// of `idx_item_author` and a sort. `COPY ... FREEZE` marks the pages itself,
/// and waits for nobody: no other session can have seen a table that is not
/// committed yet.
///
/// The rows pass through this process, one table in memory at a time: 25 MB
/// for the plan test's items, 256 MB for the benchmark's million.
async fn freeze(conn: &mut PgConnection, schema: &str, table: &str) {
    let mut rows = Vec::new();
    {
        let mut out = conn
            .copy_out_raw(&format!("COPY {schema}.{table} TO STDOUT"))
            .await
            .unwrap();
        while let Some(chunk) = std::future::poll_fn(|cx| out.as_mut().poll_next(cx)).await {
            rows.push(chunk.unwrap());
        }
    }
    // FREEZE is for a table created or truncated in this transaction.
    sqlx::raw_sql(AssertSqlSafe(format!("TRUNCATE {schema}.{table}")))
        .execute(&mut *conn)
        .await
        .unwrap();
    let mut copy = conn
        .copy_in_raw(&format!("COPY {schema}.{table} FROM STDIN WITH (FREEZE)"))
        .await
        .unwrap();
    for chunk in rows {
        copy.send(chunk).await.unwrap();
    }
    copy.finish().await.unwrap();
}

/// Fails, naming the state it found, unless the planner sees every page that
/// holds a row of a seeded table as all visible. `COPY` extends a table by
/// several pages at once, so a few empty ones can follow the last row until
/// `VACUUM` gets the lock to cut them off; those are not counted.
async fn assert_all_visible(admin: &PgPool, schema: &str) {
    for table in TABLES {
        let (filled, visible, pages): (i64, i64, i64) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT (SELECT count(DISTINCT (ctid::text::point)[0]) FROM {schema}.{table}), \
             relallvisible::bigint, relpages::bigint \
             FROM pg_class WHERE oid = '{schema}.{table}'::regclass"
        )))
        .fetch_one(admin)
        .await
        .unwrap();
        assert!(
            filled > 0 && visible >= filled,
            "the seed is not in the state its plans are read in: {filled} pages of \
             {schema}.{table} hold rows and {visible} are all visible \
             (pg_class.relallvisible, relpages {pages}), so the planner prices an index \
             only scan of it too high"
        );
    }
}

/// Create `schema` and seed it. The schema must not exist: `CREATE SCHEMA` fails
/// on a name another run owns, so a seed never drops what it did not create.
pub async fn seed(admin: &PgPool, schema: &str, s: Scale) {
    let p = s.users / 10; // prolific authors: the first tenth
    let t = s.users - p; // everyone else
    let script = format!(
        r#"
CREATE SCHEMA {schema};
SET LOCAL search_path TO {schema}, public;

CREATE TABLE item (LIKE public.item INCLUDING DEFAULTS INCLUDING GENERATED);
CREATE TABLE bench_follow (follower_id uuid NOT NULL, followed_id uuid NOT NULL, created bigint NOT NULL);
CREATE TABLE bench_follow_term (follower_id uuid NOT NULL, term_id uuid NOT NULL);
CREATE TABLE bench_mute (muter_id uuid NOT NULL, muted_id uuid NOT NULL);
CREATE TABLE bench_item_term (item_id uuid NOT NULL, term_id uuid NOT NULL);
CREATE TABLE bench_viewer (n bigint PRIMARY KEY, id uuid NOT NULL, cohort text NOT NULL, idx int NOT NULL);
CREATE UNIQUE INDEX bench_follow_key ON bench_follow (follower_id, followed_id);
CREATE UNIQUE INDEX bench_follow_term_key ON bench_follow_term (follower_id, term_id);
CREATE UNIQUE INDEX bench_mute_key ON bench_mute (muter_id, muted_id);
CREATE UNIQUE INDEX bench_item_term_key ON bench_item_term (item_id, term_id);
-- A link table keeps both directions: the OR feed (Q3) finds the items of a followed term by term.
CREATE INDEX bench_item_term_by_term ON bench_item_term (term_id, item_id);

-- 10% of users write 80% of the items; created spreads over two years.
INSERT INTO item (id, type, title, author_id, status, created, changed, fields)
SELECT gen_random_uuid(), 'bench', 'item ' || i,
       md5('u' || a::text)::uuid, 1,
       c, c, '{{}}'::jsonb
FROM (SELECT i,
             CASE WHEN random() < 0.8
                  THEN 1 + floor(random() * {p})::bigint
                  ELSE {p} + 1 + floor(random() * {t})::bigint END AS a,
             (extract(epoch FROM now())::bigint - 63072000
              + floor(random() * 63072000)::bigint) AS c
      FROM generate_series(1, {items}) AS i) AS x;

INSERT INTO bench_item_term (item_id, term_id)
SELECT id, md5('t' || (1 + (row_number() OVER ()) * 2654435761 % {terms})::text)::uuid FROM item;

-- Viewers: tail users, half active and half sparse.
INSERT INTO bench_viewer (n, id, cohort, idx)
SELECT {p} + 1 + (j * 37) % {t}, md5('u' || ({p} + 1 + (j * 37) % {t})::text)::uuid,
       CASE WHEN j % 2 = 0 THEN 'active' ELSE 'sparse' END, (j / 2)::int
FROM generate_series(0, {viewers2} - 1) AS j;

-- Active: 450 prolific authors and 50 others.
INSERT INTO bench_follow (follower_id, followed_id, created)
SELECT v.id, md5('u' || (CASE WHEN k <= 450
                             THEN 1 + (v.n * 131 + k * 977) % {p}
                             ELSE {p} + 1 + (v.n * 17 + k * 991) % {t} END)::text)::uuid, 0
FROM bench_viewer v, generate_series(1, {follows}) AS k
WHERE v.cohort = 'active'
ON CONFLICT DO NOTHING;

-- Sparse: authors with one to three items.
CREATE TABLE bench_sparse_pool AS
SELECT author_id, row_number() OVER (ORDER BY author_id) AS rn
FROM (SELECT author_id FROM item GROUP BY author_id HAVING count(*) <= 3) q;
INSERT INTO bench_follow (follower_id, followed_id, created)
SELECT v.id, pool.author_id, 0
FROM bench_viewer v, generate_series(1, {follows}) AS k,
     LATERAL (SELECT count(*) AS m FROM bench_sparse_pool) cnt,
     bench_sparse_pool pool
WHERE v.cohort = 'sparse' AND pool.rn = 1 + (v.n * 131 + k) % cnt.m
ON CONFLICT DO NOTHING;

INSERT INTO bench_follow_term (follower_id, term_id)
SELECT v.id, md5('t' || (1 + (v.n * 37 + k * 101) % {terms})::text)::uuid
FROM bench_viewer v, generate_series(1, {fterms}) AS k
ON CONFLICT DO NOTHING;

INSERT INTO bench_mute (muter_id, muted_id)
SELECT v.id, md5('u' || (1 + (v.n * 53 + k * 211) % {p})::text)::uuid
FROM bench_viewer v, generate_series(1, {mutes}) AS k
ON CONFLICT DO NOTHING;
"#,
        items = s.items,
        terms = s.terms,
        viewers2 = s.viewers * 2,
        follows = FOLLOWS,
        fterms = FOLLOWED_TERMS,
        mutes = MUTES,
    );
    let mut tx = admin.begin().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(script))
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in TABLES {
        freeze(&mut tx, schema, table).await;
    }
    // The item indexes are the migrated table's own (the GIN and the
    // collation expression indexes serve no query here and cost minutes).
    let defs: Vec<(String,)> = sqlx::query_as(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = 'public' AND tablename = 'item' \
         AND indexdef NOT ILIKE '%gin%' AND indexdef NOT ILIKE '%trovato_natural%' \
         AND indexname <> 'item_pkey'",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET LOCAL search_path TO {schema}, public; ALTER TABLE item ADD PRIMARY KEY (id)"
    )))
    .execute(&mut *tx)
    .await
    .unwrap();
    for (def,) in defs {
        let def = def.replace(" ON public.item ", &format!(" ON {schema}.item "));
        sqlx::raw_sql(AssertSqlSafe(def))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    // Statistics, and `pg_class.relallvisible` from the pages frozen above.
    for table in TABLES {
        sqlx::raw_sql(AssertSqlSafe(format!("VACUUM ANALYZE {schema}.{table}")))
            .execute(admin)
            .await
            .unwrap();
    }
    assert_all_visible(admin, schema).await;
}

/// A viewer of a cohort.
#[derive(Clone)]
pub struct Viewer {
    pub id: Uuid,
}

pub async fn viewers(pool: &PgPool, cohort: &str) -> Vec<Viewer> {
    let rows: Vec<(Uuid,)> =
        sqlx::query_as("SELECT id FROM bench_viewer WHERE cohort = $1 ORDER BY idx")
            .bind(cohort)
            .fetch_all(pool)
            .await
            .unwrap();
    rows.into_iter().map(|(id,)| Viewer { id }).collect()
}

fn def(json: serde_json::Value) -> QueryDefinition {
    serde_json::from_value(json).expect("definition parses")
}

const FOLLOW: &str = r#"{"name": "f", "target_table": "bench_follow", "mode": "exists",
    "local_field": "author_id", "foreign_field": "followed_id",
    "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]}"#;

/// Q1: published items whose author the viewer follows, newest first.
pub fn follow_feed() -> QueryDefinition {
    def(serde_json::json!({
        "base_table": "item",
        "stage_aware": false,
        "filters": [{"field": "status", "operator": "equals", "value": 1}],
        "relationships": [serde_json::from_str::<serde_json::Value>(FOLLOW).unwrap()],
        "sorts": [{"field": "created", "direction": "desc"}]
    }))
}

/// Q3: followed author, or carrying a followed term, excluding muted authors.
pub fn or_feed() -> QueryDefinition {
    def(serde_json::json!({
        "base_table": "item",
        "stage_aware": false,
        "filters": [
            {"field": "status", "operator": "equals", "value": 1},
            {"field": "mu", "operator": "not_exists"}
        ],
        "relationships": [
            serde_json::from_str::<serde_json::Value>(FOLLOW).unwrap(),
            {"name": "it", "target_table": "bench_item_term", "mode": "exists",
             "local_field": "id", "foreign_field": "item_id"},
            {"name": "ft", "target_table": "bench_follow_term", "mode": "exists",
             "local_table": "it", "local_field": "term_id", "foreign_field": "term_id",
             "conditions": [{"field": "follower_id", "operator": "equals", "value": "current_user"}]},
            {"name": "mu", "target_table": "bench_mute", "mode": "exists",
             "local_field": "author_id", "foreign_field": "muted_id",
             "conditions": [{"field": "muter_id", "operator": "equals", "value": "current_user"}]}
        ],
        "filter_groups": [{"conjunction": "or", "filters": [
            {"field": "f", "operator": "exists"},
            {"field": "it", "operator": "exists"}
        ]}],
        "sorts": [{"field": "created", "direction": "desc"}]
    }))
}

/// `definition` with `current_user` replaced by `viewer`.
fn for_viewer(definition: &QueryDefinition, viewer: Uuid) -> QueryDefinition {
    let json = serde_json::to_string(definition)
        .unwrap()
        .replace("current_user", &viewer.to_string());
    serde_json::from_str(&json).unwrap()
}

fn builder(definition: &QueryDefinition, viewer: Uuid) -> GatherQueryBuilder {
    GatherQueryBuilder::new(for_viewer(definition, viewer), LIVE_STAGE_ID).with_viewer(Some(
        UserContext::authenticated(viewer, vec!["access content".to_string()]),
    ))
}

/// The page statement for `viewer`: 20 items a page.
pub fn page_sql(definition: &QueryDefinition, viewer: Uuid, page: u32) -> String {
    builder(definition, viewer).build(page, 20)
}

/// The pager's count statement.
pub fn count_sql(definition: &QueryDefinition, viewer: Uuid) -> String {
    builder(definition, viewer).build_count()
}

/// The names of the four queries and their statements for one viewer.
pub fn queries(viewer: Uuid) -> Vec<(&'static str, String)> {
    let q1 = follow_feed();
    let q3 = or_feed();
    vec![
        ("Q1 follow feed, page 1", page_sql(&q1, viewer, 1)),
        ("Q2 follow feed, page 10", page_sql(&q1, viewer, 10)),
        ("Q3 or feed, page 1", page_sql(&q3, viewer, 1)),
        ("Q4 count of Q1", count_sql(&q1, viewer)),
    ]
}

/// A gather service on `pool` (the scoped one), with an `ItemService` bound so
/// `execute_definition` runs the item access pass (candidate scan, per row
/// decision, backfill) and the access filtered count, as the running site does.
pub fn gather_service(pool: PgPool) -> Arc<GatherService> {
    use trovato_kernel::content::ItemService;
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry};

    let runtime = Arc::new(PluginRuntime::new(&PluginConfig::default()).unwrap());
    let dispatcher = Arc::new(TapDispatcher::new(
        Arc::clone(&runtime),
        Arc::new(TapRegistry::from_plugins(&runtime)),
    ));
    let services =
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));
    let items = Arc::new(ItemService::new(
        pool.clone(),
        dispatcher,
        services,
        Duration::from_secs(60),
        Default::default(),
    ));
    let categories =
        CategoryService::new(pool.clone(), Duration::from_secs(60), Default::default());
    let gather = GatherService::new(
        pool,
        categories,
        Arc::new(GatherExtensionRegistry::new()),
        GatherConfig {
            ttl: Duration::from_secs(60),
            max_page_size: 100,
            access: trovato_kernel::gather::GatherAccessConfig::default(),
        },
        None,
        Default::default(),
    );
    gather.set_item_service(items);
    gather
}

pub fn display() -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(20),
        pager: PagerConfig {
            enabled: true,
            style: PagerStyle::Full,
            show_count: true,
            zero_based: false,
        },
        ..QueryDisplay::default()
    }
}

/// Run Q1 page 1 through `GatherService::execute_definition`, as the viewer.
pub async fn execute_q1(gather: &GatherService, viewer: Uuid) -> usize {
    let ctx = QueryContext {
        current_user_id: Some(viewer),
        viewer: Some(UserContext::authenticated(
            viewer,
            vec!["access content".to_string()],
        )),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    gather
        .execute_definition(
            &follow_feed(),
            &display(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes")
        .items
        .len()
}

/// `EXPLAIN (FORMAT JSON)` of `sql`, no execution.
pub async fn explain_json(pool: &PgPool, sql: &str) -> serde_json::Value {
    let row = sqlx::raw_sql(AssertSqlSafe(format!("EXPLAIN (FORMAT JSON) {sql}")))
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::Row::get(&row, 0)
}

/// Every scan node of a plan: (node type, relation, index).
pub fn scans(plan: &serde_json::Value, out: &mut Vec<(String, Option<String>, Option<String>)>) {
    if let Some(kind) = plan["Node Type"].as_str()
        && kind.contains("Scan")
    {
        out.push((
            kind.to_string(),
            plan["Relation Name"].as_str().map(str::to_string),
            plan["Index Name"].as_str().map(str::to_string),
        ));
    }
    for key in ["Plan", "Plans"] {
        match &plan[key] {
            serde_json::Value::Array(children) => children.iter().for_each(|c| scans(c, out)),
            child @ serde_json::Value::Object(_) => scans(child, out),
            _ => {}
        }
    }
}
