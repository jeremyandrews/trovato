//! Item field indexes (B207): every Gather filter, sort, exposed and
//! contextual filter and facet on a marked field is answered through that
//! field's index, and the "Filterable and sortable" setting builds and drops
//! the index.
//!
//! Each test seeds its own scratch database (never the shared test database)
//! with 12,000 items of one type, runs the real `GatherService`, captures the
//! statements it sends, and asks Postgres how it would run each one.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use trovato_kernel::content::ContentTypeRegistry;
use trovato_kernel::gather::field_index;
use trovato_kernel::gather::{
    CategoryService, FilterValue, GatherConfig, GatherExtensionRegistry, GatherService,
    QueryContext, QueryDefinition, QueryDisplay, QueryFilter,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_test_utils::scratch_db::ScratchDb;

const TYPE: &str = "fx_rec";
/// Enough items that an index beats reading the type for every shape, on
/// PostgreSQL 16 and 17, and few enough that each test, which seeds its own
/// database and fills and builds every index, stays well inside the CI budget.
const ITEMS: i64 = 12_000;

// ---------------------------------------------------------------------------
// Statement capture
// ---------------------------------------------------------------------------

tokio::task_local! {
    static CAPTURED: Arc<Mutex<Vec<String>>>;
}

struct Capture;

#[derive(Default)]
struct Text {
    summary: Option<String>,
    full: Option<String>,
}

impl Visit for Text {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "summary" => self.summary = Some(value.to_owned()),
            "db.statement" if !value.trim().is_empty() => self.full = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: LayerContext<'_, S>) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let _ = CAPTURED.try_with(|captured| {
            let mut text = Text::default();
            event.record(&mut text);
            captured
                .lock()
                .unwrap()
                .push(text.full.or(text.summary).unwrap_or_default());
        });
    }
}

fn install_capture() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let subscriber = tracing_subscriber::registry().with(
            Capture.with_filter(
                tracing_subscriber::filter::Targets::new()
                    .with_target("sqlx::query", tracing::Level::DEBUG),
            ),
        );
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

/// Run `f`, returning its output and every statement it sent.
async fn captured<T>(f: impl std::future::Future<Output = T>) -> (T, Vec<String>) {
    let statements = Arc::new(Mutex::new(Vec::new()));
    let out = CAPTURED.scope(statements.clone(), f).await;
    let list = statements.lock().unwrap().clone();
    (out, list)
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Site {
    _db: ScratchDb,
    pool: PgPool,
    types: Arc<ContentTypeRegistry>,
    gather: Arc<GatherService>,
}

fn field(name: &str, field_type: Value, cardinality: i32, filterable: Option<bool>) -> Value {
    let mut settings = serde_json::Map::new();
    if let Some(f) = filterable {
        settings.insert("filterable".into(), json!(f));
    }
    json!({
        "field_name": name, "field_type": field_type, "label": name,
        "required": false, "cardinality": cardinality, "settings": settings,
    })
}

fn fields_setting(note_filterable: Option<bool>) -> Value {
    json!({"fields": [
        field("city", json!({"Text": {"max_length": 255}}), 1, Some(true)),
        field("price", json!("Integer"), 1, Some(true)),
        field("published_on", json!("Date"), 1, Some(true)),
        field("tags", json!({"CategoryReference": "fx_topics"}), -1, Some(true)),
        field("owner", json!({"RecordReference": "item"}), 1, Some(true)),
        field("active", json!("Boolean"), 1, Some(true)),
        field("note", json!({"Text": {"max_length": 255}}), 1, note_filterable),
        field("body", json!("TextLong"), 1, Some(true)),
        field("scores", json!("Integer"), -1, Some(true)),
    ]})
}

/// The databases the tests copy. Each is made once per test binary, by the
/// first test that asks for it, and every copy starts with its rows, indexes and
/// planner statistics as they are.
#[derive(Clone, Copy)]
enum Fixture {
    /// [`ITEMS`] items and no field index yet.
    Plain,
    /// [`Fixture::Plain`] with every index of the marked fields built.
    Built,
    /// [`FEW_ITEMS`] items and no field index yet, for a test that looks at
    /// what the worker does and reads no plan.
    Few,
    /// [`Fixture::Few`] with every index of the marked fields built.
    FewBuilt,
}

/// Enough for more than one slice of a fill, and a tenth of the work.
const FEW_ITEMS: i64 = 1_200;

/// A copy of `fixture`, and the services on it.
async fn site(label: &str, fixture: Fixture) -> Site {
    install_capture();
    let db = ScratchDb::create_from_template(label, template(fixture).await).await;
    let site = on(db).await;
    if matches!(fixture, Fixture::Built | Fixture::FewBuilt) {
        site.gather.refresh_served().await;
    }
    site
}

/// The services on `db`, as one server runs them.
async fn on(db: ScratchDb) -> Site {
    let pool = db.pool().clone();
    let types = Arc::new(ContentTypeRegistry::new(
        pool.clone(),
        Duration::from_secs(60),
        Default::default(),
    ));
    types.reload_from_db().await.unwrap();
    let gather = gather_service(&pool, &types);
    Site {
        _db: db,
        pool,
        types,
        gather,
    }
}

/// The label of the seeded database the tests copy.
const TEMPLATE: &str = "field_index_template";

/// The name of the database a copy of `fixture` is made from, built on first
/// use.
///
/// Migrating and seeding 12,000 items took three to five seconds of each test's
/// nine (B396, measured locally, 2026-12-01), and filling the copies and building
/// the eight indexes most of the rest: ten tests each did it again before their
/// own first step (B686). Postgres copies a template by its files, so a copy is
/// the database a test would have built for itself.
///
/// Held in a `static`, so never dropped: the next run's
/// [`ScratchDb::drop_stale`] clears it, once it is five minutes old and
/// nobody is connected to it.
async fn template(fixture: Fixture) -> &'static str {
    type Name = tokio::sync::OnceCell<String>;
    static PLAIN: Name = Name::const_new();
    static BUILT: Name = Name::const_new();
    static FEW: Name = Name::const_new();
    static FEW_BUILT: Name = Name::const_new();
    async fn seeded(label: &str, items: i64) -> String {
        ScratchDb::drop_stale(label).await;
        let db = ScratchDb::create(label).await;
        seed(db.pool(), items).await;
        db.keep_as_template().await
    }
    async fn built(label: &str, seeded: &str) -> String {
        ScratchDb::drop_stale(label).await;
        let site = on(ScratchDb::create_from_template(label, seeded).await).await;
        site.build_indexes().await;
        site._db.keep_as_template().await
    }
    match fixture {
        Fixture::Plain => PLAIN.get_or_init(|| seeded(TEMPLATE, ITEMS)).await,
        Fixture::Few => {
            FEW.get_or_init(|| seeded("field_index_few", FEW_ITEMS))
                .await
        }
        Fixture::Built => {
            let plain = Box::pin(template(Fixture::Plain)).await;
            BUILT
                .get_or_init(|| built("field_index_built", plain))
                .await
        }
        Fixture::FewBuilt => {
            let few = Box::pin(template(Fixture::Few)).await;
            FEW_BUILT
                .get_or_init(|| built("field_index_few_built", few))
                .await
        }
    }
}

/// Migrate `pool`'s database and seed the fixture: the `fx_rec` type, its
/// tags, `items` items, some of them translated, and fresh statistics.
async fn seed(pool: &PgPool, items: i64) {
    trovato_kernel::db::run_migrations(pool).await.unwrap();

    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Fx record', '', true, 'Title', 'core', $2)",
    )
    .bind(TYPE)
    .bind(fields_setting(Some(false)))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO category (id, label, hierarchy) VALUES ('fx_topics', 'Fx topics', 0)")
        .execute(pool)
        .await
        .unwrap();
    // Fifty tag items (BG11 part 13), each with its revision: the foreign
    // keys between them are checked at the end of the statement.
    sqlx::query(
        "WITH rev AS ( \
           INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
           SELECT md5('tagrev' || n)::uuid, md5('tag' || n)::uuid, \
                  '00000000-0000-0000-0000-000000000000', 'T' || n, 1, \
                  jsonb_build_object('weight', 0, 'slug', 'fx-t-' || n), 0, 'seeded' \
           FROM generate_series(1, 50) n) \
         INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
                           changed, fields, language, item_group_id, category_id) \
         SELECT md5('tag' || n)::uuid, md5('tagrev' || n)::uuid, 'tag', 'T' || n, \
                '00000000-0000-0000-0000-000000000000', 1, 0, 0, \
                jsonb_build_object('weight', 0, 'slug', 'fx-t-' || n), 'en', \
                md5('tag' || n)::uuid, 'fx_topics' \
         FROM generate_series(1, 50) n",
    )
    .execute(pool)
    .await
    .unwrap();
    // City wrapped as {"value": …} on every fifth item; price missing on
    // every eleventh and a numeric string on every thirteenth; a long body so
    // the documents are stored out of line, as real ones are.
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
         SELECT md5('item' || n)::uuid, '{TYPE}', 'Item ' || n, '00000000-0000-0000-0000-000000000000', \
                CASE WHEN n % 7 = 0 THEN 0 ELSE 1 END, 1700000000 + n, 1700000000 + n, \
                jsonb_strip_nulls(jsonb_build_object( \
                  'city', CASE WHEN n % 5 = 0 THEN jsonb_build_object('value', 'city' || (n % 40)) \
                               ELSE to_jsonb('city' || (n % 40)) END, \
                  'price', CASE WHEN n % 11 = 0 THEN NULL \
                                WHEN n % 13 = 0 THEN to_jsonb((n % 1000)::text) \
                                ELSE to_jsonb(n % 1000) END, \
                  'published_on', to_jsonb(to_char(date '2020-01-01' + (n % 2000), 'YYYY-MM-DD')), \
                  'tags', jsonb_build_array(md5('tag' || (1 + n % 50))::uuid::text, \
                                            md5('tag' || (1 + (n * 7) % 50))::uuid::text), \
                  'owner', to_jsonb(md5('owner' || (n % 300))::uuid::text), \
                  'active', to_jsonb(n % 10 = 0), \
                  'scores', jsonb_build_array(n % 9, n % 4), \
                  'note', to_jsonb('n' || (n % 20)), \
                  'body', jsonb_build_object('value', repeat(md5(n::text), 60), 'format', 'plain_text') \
                )), 'en' \
         FROM generate_series(1, {items}) n"
    )))
    .execute(pool)
    .await
    .unwrap();
    // A translation of some items, for the language overlay: few, for each is
    // a row of `item` that a listing leaves out by its kind, and the planner
    // takes it that a field and the kind have nothing to do with each other.
    sqlx::query("INSERT INTO language (id, label) VALUES ('de', 'German')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "SELECT translation_into_item(id, 'de', 'Artikel', jsonb_build_object('city', 'stadt'), \
                                      created, changed, false, changed) \
         FROM item WHERE type = 'fx_rec' AND created % 12 = 0",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE").execute(pool).await.unwrap();
}

/// A Gather service on `pool`, as one server runs it.
fn gather_service(pool: &PgPool, types: &Arc<ContentTypeRegistry>) -> Arc<GatherService> {
    let categories =
        CategoryService::new(pool.clone(), Duration::from_secs(60), Default::default());
    let gather = GatherService::new(
        pool.clone(),
        categories,
        Arc::new(GatherExtensionRegistry::new()),
        GatherConfig {
            ttl: Duration::from_secs(60),
            max_page_size: 100,
            access: Default::default(),
        },
        None,
        Default::default(),
    );
    gather.set_content_types(types.clone());
    gather
}

impl Site {
    async fn build_indexes(&self) {
        field_index::reconcile_with(&self.pool, &self.types.list(), &HashSet::new())
            .await
            .unwrap();
        field_index::drain_with(&self.pool, 0).await.unwrap();
        self.gather.refresh_served().await;
    }

    async fn set_note_filterable(&self, value: Option<bool>) {
        sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
            .bind(TYPE)
            .bind(fields_setting(value))
            .execute(&self.pool)
            .await
            .unwrap();
        self.types.reload_from_db().await.unwrap();
    }

    async fn indexes(&self) -> HashSet<String> {
        sqlx::query_scalar::<_, String>(
            "SELECT indexname::text FROM pg_indexes WHERE tablename = 'item' AND indexname LIKE 'item_f%'",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
    }
}

fn definition(v: Value) -> QueryDefinition {
    let mut v = v;
    let obj = v.as_object_mut().unwrap();
    obj.entry("base_table").or_insert(json!("item"));
    obj.entry("item_type").or_insert(json!(TYPE));
    serde_json::from_value(v).unwrap()
}

fn f(field: &str, op: &str, value: Value) -> Value {
    json!({"field": field, "operator": op, "value": value})
}

fn newest() -> Value {
    json!([{"field": "created", "direction": "desc"}])
}

/// What one shape runs: a gather (definition, page, exposed values, URL
/// arguments, language) or a facet.
enum Shape {
    Gather {
        def: Box<QueryDefinition>,
        page: u32,
        exposed: HashMap<String, FilterValue>,
        url_args: HashMap<String, String>,
        language: Option<String>,
    },
    Facet {
        source: String,
        exposed: Vec<QueryFilter>,
        exclude: String,
        active: HashMap<String, FilterValue>,
    },
}

fn gather(def: Value) -> Shape {
    Shape::Gather {
        def: Box::new(definition(def)),
        page: 1,
        exposed: HashMap::new(),
        url_args: HashMap::new(),
        language: None,
    }
}

async fn shapes(pool: &PgPool) -> Vec<(&'static str, Shape)> {
    let tag_id: String = sqlx::query_scalar("SELECT md5('tag3')::uuid::text")
        .fetch_one(pool)
        .await
        .unwrap();
    let tag_id2: String = sqlx::query_scalar("SELECT md5('tag9')::uuid::text")
        .fetch_one(pool)
        .await
        .unwrap();
    let owner: String = sqlx::query_scalar("SELECT md5('owner17')::uuid::text")
        .fetch_one(pool)
        .await
        .unwrap();
    vec![
        ("equality", gather(json!({"filters": [f("fields.city", "equals", json!("city7"))], "sorts": newest()}))),
        ("in", gather(json!({"filters": [f("fields.city", "in", json!(["city1", "city2"]))], "sorts": newest()}))),
        ("numeric range", gather(json!({"filters": [
            f("fields.price", "greater_or_equal", json!(100)),
            f("fields.price", "less_or_equal", json!(110))], "sorts": newest()}))),
        ("number equality given as text", gather(json!({"filters": [f("fields.price", "equals", json!("250"))], "sorts": newest()}))),
        ("date range sorted by the date", gather(json!({"filters": [
            f("fields.published_on", "greater_or_equal", json!("2024-01-01")),
            f("fields.published_on", "less_or_equal", json!("2024-03-31"))],
            "sorts": [{"field": "fields.published_on", "direction": "desc"}, {"field": "created", "direction": "desc"}]}))),
        // Page 500 of a range most items match, as page 500 is at scale: a
        // range that leaves only a few more items than the offset skips makes
        // reading the whole type and sorting it a fair plan, and PostgreSQL
        // 16 takes it.
        ("date range, page 500", Shape::Gather {
            def: Box::new(definition(json!({"filters": [f("fields.published_on", "greater_or_equal", json!("2021-01-01"))],
                "sorts": [{"field": "fields.published_on", "direction": "desc"}, {"field": "created", "direction": "desc"}]}))),
            page: 500,
            exposed: HashMap::new(),
            url_args: HashMap::new(),
            language: None,
        }),
        ("sort on a text field", gather(json!({"sorts": [{"field": "fields.city", "direction": "asc"}, {"field": "created", "direction": "asc"}]}))),
        ("sort on a number field", gather(json!({"sorts": [{"field": "fields.price", "direction": "desc"}, {"field": "created", "direction": "desc"}]}))),
        ("three fields ANDed", gather(json!({"filters": [
            f("fields.city", "equals", json!("city10")),
            f("fields.active", "equals", json!("true")),
            f("fields.price", "greater_than", json!(500))], "sorts": newest()}))),
        ("three fields ORed", gather(json!({"filter_groups": [{"conjunction": "or", "filters": [
            f("fields.city", "equals", json!("city9")),
            f("fields.owner", "equals", json!(owner.clone())),
            f("fields.price", "equals", json!(7))]}], "sorts": newest()}))),
        ("tag containment", gather(json!({"filters": [f("fields.tags", "has_tag", json!(tag_id.clone()))], "sorts": newest()}))),
        ("any of two tags", gather(json!({"filters": [f("fields.tags", "has_any_tag", json!([tag_id.clone(), tag_id2.clone()]))], "sorts": newest()}))),
        // A list of numbers holds the value 7 whether or not the field is
        // served.
        ("numbers in a list", gather(json!({"filters": [f("fields.scores", "equals", json!("7"))], "sorts": newest()}))),
        ("reference", gather(json!({"filters": [f("fields.owner", "equals", json!(owner.clone()))], "sorts": newest()}))),
        ("exposed filter", Shape::Gather {
            def: Box::new(definition(json!({"filters": [{"field": "fields.city", "operator": "equals", "value": null, "exposed": true}], "sorts": newest()}))),
            page: 1,
            exposed: HashMap::from([("fields.city".to_string(), FilterValue::String("city11".into()))]),
            url_args: HashMap::new(),
            language: None,
        }),
        ("contextual filter", Shape::Gather {
            def: Box::new(definition(json!({"filters": [f("fields.owner", "equals", json!({"url_arg": "owner"}))], "sorts": newest()}))),
            page: 1,
            exposed: HashMap::new(),
            url_args: HashMap::from([("owner".to_string(), owner.clone())]),
            language: None,
        }),
        ("translated listing", Shape::Gather {
            def: Box::new(definition(json!({"filters": [f("fields.city", "equals", json!("city5"))], "sorts": newest()}))),
            page: 1,
            exposed: HashMap::new(),
            url_args: HashMap::new(),
            language: Some("de".into()),
        }),
        ("facet with a filter applied", Shape::Facet {
            source: "fields.city".into(),
            exposed: vec![
                serde_json::from_value(json!({"field": "fields.owner", "operator": "equals", "value": null, "exposed": true})).unwrap(),
                serde_json::from_value(json!({"field": "fields.city", "operator": "equals", "value": null, "exposed": true})).unwrap(),
            ],
            exclude: "fields.city".into(),
            active: HashMap::from([("fields.owner".to_string(), FilterValue::String(owner.clone()))]),
        }),
    ]
}

/// Run one shape; return the ids (or facet values) it answered with and the
/// statements it sent.
async fn run(site: &Site, shape: &Shape) -> (Vec<String>, Vec<String>) {
    let gather = site.gather.clone();
    let (out, statements) = captured(async {
        match shape {
            Shape::Gather {
                def,
                page,
                exposed,
                url_args,
                language,
            } => {
                let context = QueryContext {
                    url_args: url_args.clone(),
                    language: language.clone(),
                    ..QueryContext::default()
                };
                let display = QueryDisplay {
                    items_per_page: Some(10),
                    ..QueryDisplay::default()
                };
                let result = gather
                    .execute_definition(
                        def,
                        &display,
                        *page,
                        exposed.clone(),
                        LIVE_STAGE_ID,
                        &context,
                    )
                    .await
                    .unwrap();
                result
                    .items
                    .iter()
                    .map(|r| r["id"].as_str().unwrap_or_default().to_string())
                    .collect::<Vec<_>>()
            }
            Shape::Facet {
                source,
                exposed,
                exclude,
                active,
            } => {
                let viewer = trovato_kernel::tap::UserContext::anonymous();
                let access = gather
                    .facet_access(&definition(json!({})), &viewer, &[LIVE_STAGE_ID])
                    .await
                    .unwrap();
                gather
                    .fetch_faceted_distinct_values(source, TYPE, exposed, exclude, active, &access)
                    .await
                    .unwrap()
                    .values
                    .clone()
            }
        }
    })
    .await;
    (out, statements)
}

/// The plan of every statement that reads `item`, as JSON.
async fn plans(pool: &PgPool, statements: &[String]) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for sql in statements {
        let lower = sql.to_ascii_lowercase();
        if !(lower.starts_with("select") || lower.starts_with("with"))
            || !(lower.contains("from \"item\"") || lower.contains("from item"))
        {
            continue;
        }
        // A statement with parameters is planned as PostgreSQL plans it
        // before it knows them (GENERIC_PLAN, PostgreSQL 16 and later): the
        // plan a cached statement keeps.
        let options = if sql.contains("$1") {
            "FORMAT JSON, GENERIC_PLAN"
        } else {
            "FORMAT JSON"
        };
        // The simple protocol (raw_sql): the extended one would want the
        // parameters bound.
        let row = sqlx::raw_sql(AssertSqlSafe(format!("EXPLAIN ({options}) {sql}")))
            .fetch_one(pool)
            .await
            .unwrap();
        let plan: Value = sqlx::Row::get(&row, 0);
        out.push((sql.clone(), plan));
    }
    out
}

/// Every scan step of a plan: (step type, relation, index).
fn scans(plan: &Value, out: &mut Vec<(String, Option<String>, Option<String>)>) {
    if let Some(kind) = plan["Node Type"].as_str()
        && kind.contains("Scan")
    {
        out.push((
            kind.to_string(),
            plan["Relation Name"].as_str().map(str::to_string),
            plan["Index Name"].as_str().map(str::to_string),
        ));
    }
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            scans(child, out);
        }
    }
    if let Some(root) = plan.get(0) {
        scans(&root["Plan"], out);
    }
}

/// The conditions and sort keys of a plan that read an item's document,
/// `fields`, rather than its copy, `filter_values`: what a step on a marked
/// field must never do, as it decompresses every document it looks at. Each
/// is (step type, where in the step, the expression).
fn document_reads(plan: &Value, out: &mut Vec<(String, String, String)>) {
    const KEYS: [&str; 6] = [
        "Filter",
        "Index Cond",
        "Recheck Cond",
        "Join Filter",
        "Hash Cond",
        "Sort Key",
    ];
    let kind = plan["Node Type"].as_str().unwrap_or_default();
    // A step on the translation table reads its own `fields`.
    let on_item = plan["Relation Name"].as_str().is_none_or(|r| r == "item");
    for key in KEYS {
        let exprs: Vec<&str> = match &plan[key] {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        for expr in exprs {
            let reads = expr
                .replace("item_translation.fields", "")
                .replace("t.fields", "")
                .contains("fields ->");
            if on_item && reads {
                out.push((kind.to_string(), key.to_string(), expr.to_string()));
            }
        }
    }
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            document_reads(child, out);
        }
    }
    if let Some(root) = plan.get(0) {
        document_reads(&root["Plan"], out);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The plan check sees a document read anywhere in a plan, and only there.
#[test]
fn the_plan_check_finds_reads_of_the_document() {
    let plan = json!([{"Plan": {
        "Node Type": "Limit",
        "Plans": [{
            "Node Type": "Bitmap Heap Scan", "Relation Name": "item",
            "Recheck Cond": "(((filter_values ->> 'city'::text)) = 'city7'::text)",
            "Filter": "(COALESCE(((fields -> 'note'::text) ->> 'value'::text), (fields ->> 'note'::text)) = 'n4'::text)",
            "Plans": [{
                "Node Type": "Bitmap Index Scan", "Index Name": "item_fx_fx_rec__city",
                "Index Cond": "(((filter_values ->> 'city'::text)) = 'city7'::text)"
            }]
        }, {
            "Node Type": "Index Scan", "Relation Name": "item_translation",
            "Filter": "((t.fields ->> 'city'::text) IS NOT NULL)"
        }, {
            "Node Type": "Sort",
            "Sort Key": ["(trovato_field_numeric((item.fields -> 'price'::text))) DESC"]
        }]
    }}]);
    let mut found = Vec::new();
    document_reads(&plan, &mut found);
    let at: Vec<(&str, &str)> = found
        .iter()
        .map(|(k, w, _)| (k.as_str(), w.as_str()))
        .collect();
    assert_eq!(at, [("Bitmap Heap Scan", "Filter"), ("Sort", "Sort Key")]);

    let clean = json!([{"Plan": {
        "Node Type": "Index Scan", "Relation Name": "item",
        "Index Name": "item_fx_fx_rec__city",
        "Index Cond": "((filter_values ->> 'city'::text) = 'city7'::text)"
    }}]);
    let mut found = Vec::new();
    document_reads(&clean, &mut found);
    assert!(found.is_empty(), "{found:?}");
}

/// A template kept by a running process outlives another run's cleanup of
/// stale scratch databases, however old it is, and can still be copied.
#[tokio::test]
async fn a_kept_template_survives_cleanup_while_its_run_lasts() {
    const LABEL: &str = "field_index_kept";
    ScratchDb::drop_stale(LABEL).await;
    let name = ScratchDb::create(LABEL).await.keep_as_template().await;
    ScratchDb::drop_stale_older_than(LABEL, Duration::ZERO).await;
    let copy = ScratchDb::create_from_template("field_index_kept_copy", &name).await;
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(copy.pool())
        .await
        .unwrap();
    assert_eq!(one, 1);
}

/// Every filter, sort, exposed and contextual filter and facet shape on a
/// marked field is planned through that field's index: no statement reads
/// `item` with a sequential scan, each uses a field index (`item_fx_`, or the
/// type's `item_fv_` GIN), and none filters or sorts on the document.
#[tokio::test]
async fn planner_uses_the_field_index_for_every_shape() {
    let site = site("field_index_plan", Fixture::Built).await;
    let mut failures = Vec::new();
    for (name, shape) in shapes(&site.pool).await {
        let (_, statements) = run(&site, &shape).await;
        let plans = plans(&site.pool, &statements).await;
        assert!(!plans.is_empty(), "{name}: no statement read item");
        let sorted = name.starts_with("sort") || name.starts_with("date range");
        let mut checked = 0;
        for (sql, plan) in plans {
            // The statement only an index answers well: for a sort, the page
            // window ordered by the field (without one, every item is sorted);
            // for a filter, the count, which reads every match (the window
            // of ten may rightly walk the newest items instead, when matches
            // are common); for a facet, every statement.
            let wanted = match &shape {
                Shape::Facet { .. } => true,
                Shape::Gather { .. } if sorted => sql.starts_with("SELECT row_to_json"),
                Shape::Gather { .. } => sql.starts_with("SELECT COUNT"),
            };
            if !wanted {
                continue;
            }
            checked += 1;
            let mut found = Vec::new();
            scans(&plan, &mut found);
            let seq = found
                .iter()
                .any(|(k, r, _)| k == "Seq Scan" && r.as_deref() == Some("item"));
            let field_index = found.iter().any(|(_, _, i)| {
                i.as_deref()
                    .is_some_and(|i| i.starts_with("item_fx_") || i.starts_with("item_fv_"))
            });
            let mut document = Vec::new();
            document_reads(&plan, &mut document);
            if seq || !field_index || !document.is_empty() {
                failures.push(format!("{name}: {found:?} {document:?}\n  {sql}"));
            }
        }
        assert!(checked > 0, "{name}: no statement checked");
    }
    assert!(
        failures.is_empty(),
        "shapes not served by a field index:\n{}",
        failures.join("\n")
    );
}

/// A field whose setting is off has no index, and a gather on it still
/// answers, from the same rows an indexed field would give.
#[tokio::test]
async fn an_unmarked_field_has_no_index_and_still_answers() {
    let site = site("field_index_unmarked", Fixture::Built).await;
    let indexes = site.indexes().await;
    assert!(!indexes.contains("item_fx_fx_rec__note"), "{indexes:?}");
    // Long text cannot be indexed.
    assert!(!indexes.contains("item_fx_fx_rec__body"), "{indexes:?}");
    let shape =
        gather(json!({"filters": [f("fields.note", "equals", json!("n4"))], "sorts": newest()}));
    let (ids, _) = run(&site, &shape).await;
    let expected: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM item WHERE type = 'fx_rec' AND fields->>'note' = 'n4' \
         ORDER BY created DESC LIMIT 10",
    )
    .fetch_all(&site.pool)
    .await
    .unwrap();
    assert_eq!(ids, expected);
}

/// Turning the setting on queues and builds the index; turning it off, or
/// deleting the field, drops it.
#[tokio::test]
async fn the_setting_creates_and_drops_the_index() {
    let site = site("field_index_toggle", Fixture::FewBuilt).await;
    assert!(!site.indexes().await.contains("item_fx_fx_rec__note"));
    // A type with marked fields has its own index on `created`.
    assert!(site.indexes().await.contains("item_fc_fx_rec__created"));

    site.set_note_filterable(Some(true)).await;
    site.build_indexes().await;
    assert!(site.indexes().await.contains("item_fx_fx_rec__note"));
    let state: String = sqlx::query_scalar(
        "SELECT state FROM item_field_index WHERE item_type = 'fx_rec' AND field_name = 'note'",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(state, "ready");
    assert!(
        field_index::missing(&site.pool).await.unwrap().is_empty(),
        "every marked field has its index"
    );

    site.set_note_filterable(Some(false)).await;
    site.build_indexes().await;
    assert!(!site.indexes().await.contains("item_fx_fx_rec__note"));

    // No setting: on when a registered gather uses the field, off otherwise.
    site.set_note_filterable(None).await;
    let used = HashSet::from([(TYPE.to_string(), "note".to_string())]);
    field_index::reconcile_with(&site.pool, &site.types.list(), &used)
        .await
        .unwrap();
    field_index::drain_with(&site.pool, 0).await.unwrap();
    site.gather.refresh_served().await;
    assert!(site.indexes().await.contains("item_fx_fx_rec__note"));
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();
    field_index::drain_with(&site.pool, 0).await.unwrap();
    site.gather.refresh_served().await;
    assert!(!site.indexes().await.contains("item_fx_fx_rec__note"));

    // Deleting the field drops its index.
    assert!(site.indexes().await.contains("item_fx_fx_rec__city"));
    let mut settings = fields_setting(Some(false));
    settings["fields"]
        .as_array_mut()
        .unwrap()
        .retain(|f| f["field_name"] != "city");
    sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
        .bind(TYPE)
        .bind(settings)
        .execute(&site.pool)
        .await
        .unwrap();
    site.types.reload_from_db().await.unwrap();
    site.build_indexes().await;
    assert!(!site.indexes().await.contains("item_fx_fx_rec__city"));

    // An index that went missing behind the record's back is rebuilt.
    sqlx::query("DROP INDEX item_fx_fx_rec__price")
        .execute(&site.pool)
        .await
        .unwrap();
    assert_eq!(field_index::missing(&site.pool).await.unwrap().len(), 1);
    site.build_indexes().await;
    assert!(site.indexes().await.contains("item_fx_fx_rec__price"));
}

/// Every shape answers with the same rows before the indexes exist and after:
/// wrapped values, missing values, numbers held as strings and translations
/// included.
#[tokio::test]
async fn results_are_the_same_with_and_without_the_indexes() {
    let site = site("field_index_same", Fixture::Plain).await;
    let shapes = shapes(&site.pool).await;
    let mut before = Vec::new();
    for (name, shape) in &shapes {
        let (out, _) = run(&site, shape).await;
        assert!(!out.is_empty(), "{name}: no rows; the shape tests nothing");
        before.push(out);
    }
    site.build_indexes().await;
    for ((name, shape), before) in shapes.iter().zip(before) {
        let (after, _) = run(&site, shape).await;
        assert_eq!(before, after, "{name}");
    }
}

/// The numeric range compares numbers, wrapped or bare, JSON numbers or
/// numeric strings, and skips items without the field; the wrapped city
/// values match too.
#[tokio::test]
async fn number_and_wrapped_values_match_what_is_stored() {
    let site = site("field_index_values", Fixture::Built).await;
    let def = definition(json!({"filters": [
        f("fields.price", "greater_or_equal", json!(100)),
        f("fields.price", "less_or_equal", json!(110))]}));
    let display = QueryDisplay {
        items_per_page: Some(100),
        ..QueryDisplay::default()
    };
    let result = site
        .gather
        .execute_definition(
            &def,
            &display,
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &QueryContext::default(),
        )
        .await
        .unwrap();
    let expected: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM generate_series(1, {ITEMS}) n \
         WHERE n % 11 <> 0 AND n % 1000 BETWEEN 100 AND 110"
    )))
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(result.total, u64::try_from(expected).unwrap());

    let def = definition(json!({"filters": [f("fields.city", "equals", json!("city10"))]}));
    let result = site
        .gather
        .execute_definition(
            &def,
            &display,
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &QueryContext::default(),
        )
        .await
        .unwrap();
    // n % 40 = 10; every fifth one wrapped. (No access pass in this
    // harness, so unpublished items count too.)
    let expected: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM generate_series(1, {ITEMS}) n WHERE n % 40 = 10"
    )))
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(result.total, u64::try_from(expected).unwrap());
}

/// A gather request sends a fixed number of statements, whatever it filters
/// and sorts on: the field kinds come from the content type registry's
/// memory, not the database.
#[tokio::test]
async fn a_gather_request_sends_an_exact_number_of_statements() {
    let site = site("field_index_count", Fixture::Built).await;
    for (name, shape) in shapes(&site.pool).await {
        let (_, statements) = run(&site, &shape).await;
        let expected = match (name, &shape) {
            // The option list, a walk down the field's index (not cached
            // yet), then one question per option.
            (_, Shape::Facet { .. }) => 2,
            // The access pass is not wired in this harness: the statement
            // timeout, the count, the page, the commit, the pages' URL
            // aliases.
            _ => 5,
        };
        assert_eq!(statements.len(), expected, "{name}: {statements:#?}");
    }
}

/// A save after the field is marked updates the copy the indexes read (the
/// trigger), so a gather finds the item by its new value at once.
#[tokio::test]
async fn a_save_keeps_the_copy_current() {
    let site = site("field_index_save", Fixture::FewBuilt).await;
    let id: String = sqlx::query_scalar(
        "UPDATE item SET fields = fields || jsonb_build_object('city', jsonb_build_object('value', 'renamed')) \
         WHERE id = md5('item43')::uuid RETURNING id::text",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    let copy: Option<String> =
        sqlx::query_scalar("SELECT filter_values->>'city' FROM item WHERE id = $1::uuid")
            .bind(&id)
            .fetch_one(&site.pool)
            .await
            .unwrap();
    assert_eq!(copy.as_deref(), Some("renamed"));
    let def = definition(json!({"filters": [f("fields.city", "equals", json!("renamed"))]}));
    let result = site
        .gather
        .execute_definition(
            &def,
            &QueryDisplay::default(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &QueryContext::default(),
        )
        .await
        .unwrap();
    let ids: Vec<&str> = result
        .items
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert_eq!(ids, vec![id.as_str()]);
    assert!(
        result
            .items
            .iter()
            .all(|r| r.get("filter_values").is_none()),
        "the copy column is not part of a result row"
    );
}

/// Several drains at once, as on several servers or a server and the
/// `field-bench index` command, build every index: the builds take turns on
/// the table instead of deadlocking. Before they did, two builds at once
/// failed with `deadlock detected` (`CREATE STATISTICS` and `CREATE INDEX
/// CONCURRENTLY` both take the table's self-conflicting SHARE UPDATE
/// EXCLUSIVE lock), and ten of the nineteen indexes at a million items were
/// left failed.
#[tokio::test]
async fn drains_at_once_build_every_index() {
    let site = site("field_index_together", Fixture::Plain).await;
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();
    let (a, b, c, d) = tokio::join!(
        field_index::drain_with(&site.pool, 0),
        field_index::drain_with(&site.pool, 0),
        field_index::drain_with(&site.pool, 0),
        field_index::drain_with(&site.pool, 0),
    );
    for done in [a, b, c, d] {
        done.unwrap();
    }
    let states: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT field_name, state, error FROM item_field_index ORDER BY field_name")
            .fetch_all(&site.pool)
            .await
            .unwrap();
    assert!(states.len() > 2, "{states:?}");
    assert!(
        states.iter().all(|(_, state, _)| state == "ready"),
        "{states:?}"
    );
    assert!(field_index::missing(&site.pool).await.unwrap().is_empty());
}

/// When the content type cache has no entry for a type, Gather still reads
/// each field by its kind, from the copy: a number range compares numbers and
/// uses the field's index.
///
/// Before, Gather read the field kinds from the cache without loading, so
/// for a gather run after the entry expired every field read from `fields`
/// as text. The benchmark at a million items caught it as plans reading
/// `fields` in the middle of a run (Q06 at 12 s), and a number range
/// compared text: `'250' >= '100'`, `'1000' < '110'`. Entries no longer expire
/// (B332), but a type another server wrote is still missing here until the
/// reload; this drops the entry to stand for that.
#[tokio::test]
async fn an_uncached_content_type_entry_still_reads_by_kind() {
    let site = site("field_index_expired", Fixture::Built).await;
    site.types.invalidate(TYPE);
    assert!(
        site.types.get(TYPE).is_none(),
        "the entry is gone, as the test needs"
    );

    let def = definition(json!({"filters": [
        f("fields.price", "greater_or_equal", json!(100)),
        f("fields.price", "less_or_equal", json!(110))]}));
    let (result, statements) = captured(site.gather.execute_definition(
        &def,
        &QueryDisplay::default(),
        1,
        HashMap::new(),
        LIVE_STAGE_ID,
        &QueryContext::default(),
    ))
    .await;
    let result = result.unwrap();
    let expected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item WHERE type = 'fx_rec' \
         AND trovato_field_numeric(fields->'price') BETWEEN 100 AND 110",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(result.total, u64::try_from(expected).unwrap());
    assert!(
        statements
            .iter()
            .any(|s| s.contains("trovato_field_numeric(item.filter_values->'price')")),
        "read from the copy: {statements:#?}"
    );

    // Reconciling then keeps every index: it reads the marked fields from
    // the database, not from the expired cache, which lists no types.
    let before = site.indexes().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let r = field_index::reconcile(&site.pool, &site.types, &site.gather)
        .await
        .unwrap();
    assert_eq!((r.queued_drops, r.trigger_changed), (0, false), "{r:?}");
    field_index::drain_with(&site.pool, 0).await.unwrap();
    assert_eq!(site.indexes().await, before);
}

/// The ids of every item whose `field` equals `value`, as `gather` answers.
async fn matching(gather: &GatherService, field: &str, value: &str) -> Vec<String> {
    let def =
        definition(json!({"filters": [f(&format!("fields.{field}"), "equals", json!(value))]}));
    let result = gather
        .execute_definition(
            &def,
            &QueryDisplay::default(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &QueryContext::default(),
        )
        .await
        .unwrap();
    result
        .items
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect()
}

/// Insert an item of the type whose `note` is `note`; returns its id.
async fn insert_with_note(pool: &PgPool, note: &str) -> String {
    sqlx::query_scalar(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
         VALUES (gen_random_uuid(), $1, 'New', '00000000-0000-0000-0000-000000000000', 1, \
                 1800000000, 1800000000, jsonb_build_object('note', $2::text), 'en') \
         RETURNING id::text",
    )
    .bind(TYPE)
    .bind(note)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A save that commits while the copy of a newly marked field is being
/// filled leaves the copy with the saved value.
///
/// Before, the fill read each slice's copies in its own snapshot, then wrote
/// them: an item saved between the two kept the copy of the value it had
/// before the save, and an indexed filter on the new value missed it.
#[tokio::test]
async fn a_save_during_the_fill_keeps_its_value() {
    let site = site("field_index_fill_race", Fixture::FewBuilt).await;

    // A save of item 44's note, held open.
    let mut save = site.pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE item SET fields = fields || jsonb_build_object('note', 'saved') \
         WHERE id = md5('item44')::uuid",
    )
    .execute(&mut *save)
    .await
    .unwrap();

    // Mark the note; its fill waits on the open save's row.
    site.set_note_filterable(Some(true)).await;
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();
    let pool = site.pool.clone();
    let drain = tokio::spawn(async move { field_index::drain_with(&pool, 0).await });
    let mut waited = 0;
    let mut watch = trovato_test_utils::login_role::activity_watcher(&site.pool).await;
    loop {
        let fill_waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event_type = 'Lock' \
             AND query LIKE 'UPDATE item SET filter_values%')",
        )
        .fetch_one(&mut watch)
        .await
        .unwrap();
        if fill_waiting {
            break;
        }
        waited += 1;
        assert!(waited < 600, "the fill never reached the saved item");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    save.commit().await.unwrap();
    drain.await.unwrap().unwrap();
    site.gather.refresh_served().await;

    let copy: Option<String> = sqlx::query_scalar(
        "SELECT filter_values->>'note' FROM item WHERE id = md5('item44')::uuid",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(copy.as_deref(), Some("saved"));
    let id: String = sqlx::query_scalar("SELECT md5('item44')::uuid::text")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    assert_eq!(matching(&site.gather, "note", "saved").await, vec![id]);
}

/// While PostgreSQL builds an index, the admin page shows PostgreSQL's own phase
/// of the build, also when the kernel acts as an owner role it did not log in as:
/// PostgreSQL shows another session's progress only to the role that logged in.
#[tokio::test]
async fn a_build_shows_postgresqls_own_phase() {
    let site = site("field_index_phase", Fixture::FewBuilt).await;
    site.set_note_filterable(Some(true)).await;
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();

    // The build waits for this open write before it reads the table.
    let mut write = site.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
         VALUES (gen_random_uuid(), $1, 'Open', '00000000-0000-0000-0000-000000000000', 1, \
                 1800000000, 1800000000, '{}', 'en')",
    )
    .bind(TYPE)
    .execute(&mut *write)
    .await
    .unwrap();
    let pool = site.pool.clone();
    let drain = tokio::spawn(async move { field_index::drain_with(&pool, 0).await });
    let mut seen = HashSet::new();
    let mut waited = 0;
    while !seen.contains("waiting for writers before build") {
        waited += 1;
        assert!(waited < 600, "no phase of PostgreSQL's in {seen:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let rows = field_index::statuses(&site.pool, TYPE).await.unwrap();
        seen.extend(rows.into_iter().filter_map(|row| row.phase));
    }
    write.rollback().await.unwrap();
    drain.await.unwrap().unwrap();
    let rows = field_index::statuses(&site.pool, TYPE).await.unwrap();
    assert!(
        rows.iter()
            .all(|row| row.state == "ready" && row.phase.is_none()),
        "{rows:?}"
    );
}

/// An unmarked field's index and copy stay whole until its drop runs, a
/// grace period after: a server that has not yet learnt of the change still
/// finds an item saved meanwhile, and marking the field again before the
/// drop finds it too, without filling the copy again.
///
/// Before, the copy stopped holding the field as soon as it was unmarked,
/// while the index stayed and another server kept reading the copy; an item
/// saved then was missing from both, until its next save.
#[tokio::test]
async fn an_unmarked_field_stays_whole_until_its_drop() {
    let site = site("field_index_unmark", Fixture::Few).await;
    site.set_note_filterable(Some(true)).await;
    site.build_indexes().await;
    // A second server, serving the note from its index.
    let other_types = Arc::new(ContentTypeRegistry::new(
        site.pool.clone(),
        Duration::from_secs(60),
        Default::default(),
    ));
    other_types.reload_from_db().await.unwrap();
    let other = gather_service(&site.pool, &other_types);
    other.refresh_served().await;

    // Unmarked on this server; the other has not heard yet.
    site.set_note_filterable(Some(false)).await;
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();
    site.gather.refresh_served().await;
    // A drain before the grace has passed keeps the index.
    field_index::drain(&site.pool).await.unwrap();
    assert!(site.indexes().await.contains("item_fx_fx_rec__note"));

    let id = insert_with_note(&site.pool, "meanwhile").await;
    let (_, statements) = captured(matching(&other, "note", "meanwhile")).await;
    assert!(
        statements
            .iter()
            .any(|s| s.contains("filter_values->>'note'")),
        "the other server reads the copy: {statements:#?}"
    );
    assert_eq!(
        matching(&other, "note", "meanwhile").await,
        vec![id.clone()]
    );
    assert_eq!(
        matching(&site.gather, "note", "meanwhile").await,
        vec![id.clone()]
    );

    // Marked again before the drop: built from the copy as it stands.
    site.set_note_filterable(Some(true)).await;
    site.build_indexes().await;
    let filled: bool = sqlx::query_scalar(
        "SELECT filled FROM item_field_index WHERE item_type = $1 AND field_name = 'note'",
    )
    .bind(TYPE)
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert!(filled);
    let (found, statements) = captured(matching(&site.gather, "note", "meanwhile")).await;
    assert!(
        statements
            .iter()
            .any(|s| s.contains("filter_values->>'note'")),
        "served again: {statements:#?}"
    );
    assert_eq!(found, vec![id]);

    // Once the grace has passed, the drop runs.
    site.set_note_filterable(Some(false)).await;
    field_index::reconcile_with(&site.pool, &site.types.list(), &HashSet::new())
        .await
        .unwrap();
    sqlx::query("UPDATE item_field_index SET requested = requested - $2 WHERE field_name = $1")
        .bind("note")
        .bind(field_index::DROP_GRACE)
        .execute(&site.pool)
        .await
        .unwrap();
    field_index::drain(&site.pool).await.unwrap();
    assert!(!site.indexes().await.contains("item_fx_fx_rec__note"));
}

/// A number field holding a string that spells a number too large for
/// `numeric` reads as no number: the index builds, and items with it save,
/// before the build and after.
#[tokio::test]
async fn a_number_too_large_for_numeric_reads_as_none() {
    let site = site("field_index_overflow", Fixture::Few).await;
    let insert = "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
         VALUES (gen_random_uuid(), $1, 'Huge', '00000000-0000-0000-0000-000000000000', 1, \
                 1800000000, 1800000000, jsonb_build_object('price', $2::text), 'en')";
    sqlx::query(insert)
        .bind(TYPE)
        .bind("1e200000")
        .execute(&site.pool)
        .await
        .unwrap();
    site.build_indexes().await;
    let price: (String, Option<String>) = sqlx::query_as(
        "SELECT state, error FROM item_field_index WHERE item_type = $1 AND field_name = 'price'",
    )
    .bind(TYPE)
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(price, ("ready".to_string(), None));
    for huge in ["1e200000", &format!("1{}", "0".repeat(200))] {
        sqlx::query(insert)
            .bind(TYPE)
            .bind(huge)
            .execute(&site.pool)
            .await
            .unwrap();
    }
    let numbers: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT trovato_field_numeric(filter_values->'price')::text FROM item WHERE title = 'Huge'",
    )
    .fetch_all(&site.pool)
    .await
    .unwrap();
    assert_eq!(numbers, vec![None, None, None]);
}

/// Every item of the type whose `filter_values` is not what the copy trigger
/// writes for it now: each item is saved with its own fields, in a
/// transaction rolled back, and its copy before is compared with the one the
/// trigger wrote.
async fn copies_the_trigger_would_change(pool: &PgPool) -> Vec<String> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "CREATE TEMP TABLE copy_before ON COMMIT DROP AS \
         SELECT id, filter_values FROM item WHERE type = $1",
    )
    .bind(TYPE)
    .execute(&mut *tx)
    .await
    .unwrap();
    let written = sqlx::query("UPDATE item SET fields = fields WHERE type = $1")
        .bind(TYPE)
        .execute(&mut *tx)
        .await
        .unwrap()
        .rows_affected();
    assert!(written > 0, "the type has items");
    let differ: Vec<String> = sqlx::query_scalar(
        "SELECT i.id::text FROM item i JOIN copy_before b ON b.id = i.id \
         WHERE i.filter_values IS DISTINCT FROM b.filter_values ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    differ
}

/// Filling the copy of a newly marked field queues none of the type's items
/// for the static search index: the copy is not in the page. A save of a page
/// field still queues its item.
///
/// Before, the fill rewrote every item and the queue trigger saw a changed
/// row, so every published item was queued and its page built again.
#[tokio::test]
async fn a_fill_queues_no_search_reindex() {
    let site = site("field_index_fill_quiet", Fixture::FewBuilt).await;
    sqlx::query("DELETE FROM search_index_queue")
        .execute(&site.pool)
        .await
        .unwrap();
    let published: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item WHERE type = $1 AND kind = 0 AND status = 1 \
         AND stage_id = $2 AND NOT filter_values ? 'note'",
    )
    .bind(TYPE)
    .bind(LIVE_STAGE_ID)
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert!(published > 100, "published items to fill: {published}");

    site.set_note_filterable(Some(true)).await;
    site.build_indexes().await;
    let filled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM item WHERE type = $1 AND kind = 0 AND status = 1 \
         AND stage_id = $2 AND filter_values ? 'note'",
    )
    .bind(TYPE)
    .bind(LIVE_STAGE_ID)
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(filled, published, "the fill wrote the copy of every one");
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM search_index_queue")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0, "the fill queued items for the search index");

    // A save of a page field, of the copied field and of the title, queues.
    for (n, set) in [
        (
            44,
            "fields = fields || jsonb_build_object('note', 'changed')",
        ),
        (45, "title = 'Retitled'"),
        (
            46,
            "fields = fields || jsonb_build_object('body', 'new body')",
        ),
    ] {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE item SET {set} WHERE id = md5('item{n}')::uuid"
        )))
        .execute(&site.pool)
        .await
        .unwrap();
        let queued: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM search_index_queue WHERE item_id = md5($1)::uuid)",
        )
        .bind(format!("item{n}"))
        .fetch_one(&site.pool)
        .await
        .unwrap();
        assert!(queued, "a save of item{n} ({set}) is queued");
    }
}

/// A save that changes the title of an item whose copy is out of date writes
/// both, and is queued for the static search index: the title is in the
/// page, though `fields` did not change.
#[tokio::test]
async fn a_title_save_that_also_rewrites_the_copy_is_queued() {
    let site = site("field_index_title_copy", Fixture::FewBuilt).await;
    // A stale copy, as an item not yet reached by a fill has.
    sqlx::query("UPDATE item SET filter_values = '{}' WHERE id = md5('item44')::uuid")
        .execute(&site.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM search_index_queue")
        .execute(&site.pool)
        .await
        .unwrap();
    // The title and the copy in one write, `fields` as it was.
    sqlx::query(
        "UPDATE item SET title = 'Retitled', filter_values = NULL \
         WHERE id = md5('item44')::uuid",
    )
    .execute(&site.pool)
    .await
    .unwrap();
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM search_index_queue WHERE item_id = md5('item44')::uuid",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    assert_eq!(queued, 1);
}

/// After a fill, every item's copy is what the copy trigger writes for it:
/// items with no copy, items whose copy lacks the newly marked field, and
/// items whose copy holds a wrong value or a field no longer copied.
#[tokio::test]
async fn after_a_fill_every_copy_is_what_the_trigger_writes() {
    let site = site("field_index_fill_exact", Fixture::Few).await;
    site.build_indexes().await;
    assert_eq!(
        copies_the_trigger_would_change(&site.pool).await,
        Vec::<String>::new()
    );

    // Mark the note; some copies then go wrong in each way a copy can.
    site.set_note_filterable(Some(true)).await;
    sqlx::query(
        "UPDATE item SET filter_values = CASE created % 4 \
           WHEN 0 THEN NULL \
           WHEN 1 THEN filter_values || '{\"note\": \"stale\"}' \
           WHEN 2 THEN filter_values || '{\"gone\": 1}' \
           ELSE filter_values END \
         WHERE type = $1",
    )
    .bind(TYPE)
    .execute(&site.pool)
    .await
    .unwrap();
    site.build_indexes().await;
    let states: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT state FROM item_field_index ORDER BY 1")
            .fetch_all(&site.pool)
            .await
            .unwrap();
    assert_eq!(states, vec!["ready".to_string()]);
    assert_eq!(
        copies_the_trigger_would_change(&site.pool).await,
        Vec::<String>::new()
    );
}

/// Items written after [`field_index::prepare`], as `trovato generate` writes
/// its items after it, need no fill: every marked field is recorded as
/// filled, the copy of each item is what the trigger writes, and the build
/// that follows sends no fill statement.
#[tokio::test]
async fn items_written_after_prepare_need_no_fill() {
    let site = site("field_index_prepare", Fixture::Few).await;
    site.set_note_filterable(Some(true)).await;
    field_index::prepare(&site.pool, &site.types, &site.gather)
        .await
        .unwrap();
    for n in 0..300 {
        insert_with_note(&site.pool, &format!("written{n}")).await;
    }
    let unfilled: Vec<String> = sqlx::query_scalar(
        "SELECT field_name FROM item_field_index \
         WHERE NOT filled AND kind NOT IN ('type', 'created') ORDER BY 1",
    )
    .fetch_all(&site.pool)
    .await
    .unwrap();
    assert_eq!(unfilled, Vec::<String>::new());
    assert_eq!(
        copies_the_trigger_would_change(&site.pool).await,
        Vec::<String>::new()
    );
    let (done, statements) = captured(field_index::drain_with(&site.pool, 0)).await;
    assert!(done.unwrap() > 0, "the indexes are built");
    assert!(
        !statements
            .iter()
            .any(|s| s.starts_with("UPDATE item SET filter_values")),
        "no fill: {statements:#?}"
    );
    assert!(field_index::missing(&site.pool).await.unwrap().is_empty());
}
