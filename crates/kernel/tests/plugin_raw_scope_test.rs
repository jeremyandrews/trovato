#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG54b: a plugin's raw SQL is scoped to its site on a site's own host.
//!
//! `query-raw` and `execute-raw` are made by a WAT probe that imports the real
//! `db` host functions, under the allowlist the kernel derives from the
//! `test_site_tables` fixture's manifest (which holds `raw_sql`), inside the
//! scope a request on a site's host runs in. Two sites, A and B, are made
//! through the production site service in a `host` resolution mode app, each
//! with rows in `item`, `comment`, `url_alias`, a site tagged table
//! (`group_type`), a declared plugin table (`bg54_note`) and the trigger
//! stamped `book_page`.
//!
//! The property: every raw statement run on A's host (the in tree plugins'
//! own statements, and generated ones over those tables) returns no row of B
//! and changes no row of B, checked by snapshotting B's rows before and after.
//! The seed of the generated statements is printed (and may be set with
//! `BG54B_SEED`).
//!
//! Requires Postgres, Redis and the plugin fixtures.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::host;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginInfo, PluginState};
use trovato_kernel::tap::{RequestState, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_sdk::host_errors::{ERR_DDL_REJECTED, ERR_ITEM_ACCESS_DENIED, ERR_TABLE_NOT_DECLARED};
use uuid::Uuid;
use wasmtime::{Engine, Linker, Module, Store};

const NETWORK_HOST: &str = "network.plugin-raw-scope-test.invalid";
const BASE_DOMAIN: &str = "plugin-raw-scope-test.invalid";
const PASSWORD: &str = "test-password-123";

/// The fixture plugin: `raw_sql = true`, and `bg54_note` declared per site.
const FIXTURE: &str = "test_site_tables";

/// The in tree plugins' raw statements.
const CORPUS: &str = include_str!("data/plugin_raw_sql.txt");

/// How many generated statements the property test runs.
const GENERATED: usize = 1200;

static APP: OnceLock<TestApp> = OnceLock::new();

fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let app = TestApp::with_config(|config| {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await;
                common::ensure_plugin_tables(&app, FIXTURE);
                common::ensure_plugin_tables(&app, "trovato_book");
                common::ensure_plugin_tables(&app, "trovato_doc_ingest");
                app
            })
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

fn plugin_dir(plugin: &str) -> PathBuf {
    common::project_root().join("plugins").join(plugin)
}

fn policy_of(plugin: &str) -> DbPolicy {
    let info = PluginInfo::parse(&plugin_dir(plugin).join(format!("{plugin}.info.toml")))
        .unwrap_or_else(|e| panic!("parse {plugin}'s manifest: {e:#}"));
    DbPolicy::derive(&info, &plugin_dir(plugin))
}

/// What a host function answered: its code (bytes written, rows affected, or
/// a negative error) and the JSON it wrote, when it wrote some.
#[derive(Debug)]
struct Answer {
    code: i64,
    body: Value,
}

impl Answer {
    /// Everything the answer shows, as text.
    fn text(&self) -> String {
        self.body.to_string()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Out,
    Count,
}

const OUT_AT: usize = 524_288;
const OUT_MAX: usize = 262_144;

/// A module that calls `trovato:kernel/db` `func` once with `args`.
fn probe_wat(func: &str, args: &[&str], kind: Kind) -> String {
    let mut data = String::new();
    let mut params = String::new();
    let mut pushes = String::new();
    let mut offset = 0usize;
    for arg in args {
        let bytes: String = arg.bytes().map(|b| format!("\\{b:02x}")).collect();
        data.push_str(&format!("  (data (i32.const {offset}) \"{bytes}\")\n"));
        params.push_str(" i32 i32");
        pushes.push_str(&format!(" (i32.const {offset}) (i32.const {})", arg.len()));
        offset += arg.len();
    }
    assert!(
        offset < OUT_AT,
        "probe arguments overflow the output buffer"
    );
    let result = match kind {
        Kind::Out => {
            params.push_str(" i32 i32");
            pushes.push_str(&format!(" (i32.const {OUT_AT}) (i32.const {OUT_MAX})"));
            "i32"
        }
        Kind::Count => "i64",
    };
    format!(
        "(module\n  (import \"trovato:kernel/db\" \"{func}\" (func $f (param{params}) (result {result})))\n  \
         (memory (export \"memory\") 16)\n{data}  (func (export \"run\") (result {result})\n    \
         (call $f{pushes})))"
    )
}

async fn call(app: &TestApp, func: &str, args: &[&str], kind: Kind) -> Answer {
    call_as(app, FIXTURE, func, args, kind).await
}

/// [`call`] by `plugin`, under what its own manifest allows it.
async fn call_as(app: &TestApp, plugin: &str, func: &str, args: &[&str], kind: Kind) -> Answer {
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module = Module::new(&engine, probe_wat(func, args, kind)).expect("compile probe");
    let request = RequestState::new(UserContext::anonymous(), app.state.tap_services().clone());
    let state = PluginState::with_db_policy(
        request,
        plugin.to_string(),
        Arc::new(policy_of(plugin)),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("the probe instantiates against the kernel linker");
    let code = match kind {
        Kind::Out => {
            let run = instance
                .get_typed_func::<(), i32>(&mut store, "run")
                .unwrap();
            i64::from(run.call_async(&mut store, ()).await.expect("run completes"))
        }
        Kind::Count => {
            let run = instance
                .get_typed_func::<(), i64>(&mut store, "run")
                .unwrap();
            run.call_async(&mut store, ()).await.expect("run completes")
        }
    };
    let body = if kind == Kind::Out && code > 0 {
        let memory = instance.get_memory(&mut store, "memory").unwrap();
        let mut buf = vec![0u8; usize::try_from(code).unwrap()];
        memory.read(&store, OUT_AT, &mut buf).unwrap();
        serde_json::from_slice(&buf).expect("the host wrote JSON")
    } else {
        Value::Null
    };
    Answer { code, body }
}

/// The scope a request on `site`'s own host runs in.
fn on_host_of(site: Uuid) -> Scope {
    Scope {
        tenant: site,
        network_host: false,
    }
}

/// One raw call, in `scope` or (`None`) outside any scope, as a single site.
async fn raw(
    app: &TestApp,
    scope: Option<Scope>,
    execute: bool,
    sql: &str,
    params: &Value,
) -> Answer {
    let params = params.to_string();
    let (func, kind) = if execute {
        ("execute-raw", Kind::Count)
    } else {
        ("query-raw", Kind::Out)
    };
    let args = [sql, params.as_str()];
    match scope {
        Some(scope) => tenant_scope::scope(scope, call(app, func, &args, kind)).await,
        None => call(app, func, &args, kind).await,
    }
}

struct Site {
    id: Uuid,
    marker: String,
}

async fn owner(app: &TestApp) -> Uuid {
    let name = format!("bg54b_{}", &Uuid::now_v7().simple().to_string()[16..]);
    app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("owner id");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// A site made through the production site service, with every row of the
/// tables the test touches removed with it.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid, run: &str) -> Site {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let machine_name = format!("{label}-{suffix}");
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM bg54_note WHERE tenant_id = $1",
            "DELETE FROM doc_ingest_status WHERE tenant_id = $1",
            "DELETE FROM book_page WHERE tenant_id = $1",
            "DELETE FROM group_type WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM plugin_tenant WHERE tenant_id = $1",
            "DELETE FROM plugin_queue WHERE tenant_id = $1",
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            common::comments::REMOVE_OF_SITE,
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    Site {
        id: tenant,
        marker: format!("mk{label}{run}"),
    }
}

/// What one site holds that the tests read back.
struct Rows {
    /// A published item with a scheduled unpublish date and a series title.
    published: Uuid,
    /// An unpublished item with a publish date that is due.
    due: Uuid,
}

/// Seed `site`'s rows in every table the test covers.
async fn seed_rows(app: &TestApp, site: &Site, author: Uuid, run: &str) -> Rows {
    app.ensure_conference_type().await;
    let now = chrono::Utc::now().timestamp();
    let mk = &site.marker;
    let mut ids = Vec::new();
    for (status, fields) in [
        (
            1_i16,
            json!({"field_series_title": format!("series-{run}"), "field_unpublish_on": 1}),
        ),
        (0_i16, json!({"field_publish_on": 1})),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
             sticky, fields, language, tenant_id) \
             VALUES ($1, 'conference', $2, $3, $4, $5, $5, 0, 0, $6, 'en', $7)",
        )
        .bind(id)
        .bind(format!("{mk} item {status}"))
        .bind(author)
        .bind(status)
        .bind(now)
        .bind(fields)
        .bind(site.id)
        .execute(&app.db)
        .await
        .expect("insert item");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM doc_ingest_status WHERE item_id = $1",
                "DELETE FROM book_page WHERE item_id = $1 OR book_id = $1",
                common::comments::REMOVE_ON,
                "DELETE FROM item WHERE id = $1",
                "DELETE FROM search_index_queue WHERE item_id = $1",
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&db).await;
            }
        });
        ids.push(id);
    }
    common::comments::Seed {
        format: "filtered_html",
        created: now,
        ..common::comments::Seed::new(ids[0], author, &format!("{mk} comment"))
    }
    .store(&app.db)
    .await;
    sqlx::query(
        "INSERT INTO url_alias (source, alias, created, tenant_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(format!("/item/{}", ids[0]))
    .bind(format!("{mk}-alias"))
    .bind(now)
    .bind(site.id)
    .execute(&app.db)
    .await
    .expect("insert url_alias");
    sqlx::query(
        "INSERT INTO group_type (machine_name, label, created, changed, tenant_id) \
         VALUES ($1, $2, $3, $3, $4)",
    )
    .bind(format!("{mk}_type"))
    .bind(format!("{mk} group type"))
    .bind(now)
    .bind(site.id)
    .execute(&app.db)
    .await
    .expect("insert group_type");
    sqlx::query("INSERT INTO bg54_note (slug, title, run, tenant_id) VALUES ($1, $2, $3, $4)")
        .bind(format!("{mk}-note"))
        .bind(format!("{mk} note"))
        .bind(run)
        .bind(site.id)
        .execute(&app.db)
        .await
        .expect("insert bg54_note");
    // The trigger stores the item's site.
    sqlx::query("INSERT INTO book_page (item_id, book_id, weight) VALUES ($1, $1, 0)")
        .bind(ids[0])
        .execute(&app.db)
        .await
        .expect("insert book_page");
    Rows {
        published: ids[0],
        due: ids[1],
    }
}

/// A site's rows in the covered tables, as JSON text, in a fixed order.
async fn snapshot(app: &TestApp, site: Uuid) -> Vec<String> {
    let mut all = Vec::new();
    for (table, order) in [
        ("item", "id::text"),
        ("comment", "id::text"),
        ("url_alias", "id::text"),
        ("group_type", "machine_name"),
        ("bg54_note", "id::text"),
        ("book_page", "item_id::text"),
        ("doc_ingest_status", "item_id::text"),
    ] {
        // `table` and `order` are literals of this test.
        let sql = format!(
            "SELECT to_jsonb(t)::text FROM {table} t WHERE tenant_id = $1 ORDER BY {order}"
        );
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(site)
            .fetch_all(&app.db)
            .await
            .expect("snapshot");
        all.extend(rows.into_iter().map(|row| format!("{table}: {row}")));
    }
    all
}

/// The corpus: `(is_execute, sql, params)`, with the first two placeholder
/// uuids replaced by `ids`.
fn corpus(ids: &[Uuid; 2], series: &str) -> Vec<(bool, String, Value)> {
    CORPUS
        .split("\n---\n")
        .filter_map(|block| {
            let kind = block.lines().find_map(|l| l.strip_prefix("-- kind: "))?;
            let params = block.lines().find_map(|l| l.strip_prefix("-- params: "))?;
            let sql = block
                .lines()
                .filter(|l| !l.starts_with('#') && !l.starts_with("--"))
                .collect::<Vec<_>>()
                .join(" ");
            let params = params
                .replace("00000000-0000-0000-0000-000000000000", &ids[0].to_string())
                .replace("00000000-0000-0000-0000-000000000001", &ids[1].to_string())
                .replace("\"Series\"", &format!("\"{series}\""));
            // The series statement's type is the blog plugin's; the fixture
            // items are of the `conference` type.
            let sql = sql.replace("type = 'blog'", "type = 'conference'");
            Some((
                kind == "execute",
                sql,
                serde_json::from_str(&params).expect("corpus params"),
            ))
        })
        .collect()
}

/// A small deterministic generator, so a run is reproduced by its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// A table the generator covers: its name, key column, a text column that
/// carries the site's marker, and an update that changes a row visibly.
struct Table {
    name: &'static str,
    key: &'static str,
    marker: &'static str,
    bump: &'static str,
}

const TABLES: &[Table] = &[
    Table {
        name: "item",
        key: "id",
        marker: "title",
        bump: "title = title || 'x'",
    },
    Table {
        name: "comment",
        key: "id",
        marker: "body",
        bump: "body = body || 'x'",
    },
    Table {
        name: "url_alias",
        key: "id",
        marker: "alias",
        bump: "source = source || 'x'",
    },
    Table {
        name: "group_type",
        key: "machine_name",
        marker: "label",
        bump: "label = label || 'x'",
    },
    Table {
        name: "bg54_note",
        key: "id",
        marker: "title",
        bump: "hits = hits + 1",
    },
];

/// What a generated statement must show.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Expect {
    /// Nothing of B anywhere in the answer.
    NoB,
    /// A count of B's rows, which is zero.
    ZeroCount,
}

struct Case {
    execute: bool,
    sql: String,
    expect: Expect,
}

/// One generated statement over the covered tables. `a` and `b` are the
/// sites' markers and ids.
fn generate(rng: &mut Rng, a: &Site, b: &Site, run: &str, n: usize) -> Case {
    let t = rng.pick(TABLES);
    let (name, key, marker) = (t.name, t.key, t.marker);
    // A condition naming B's rows, and one naming A's.
    let against_b = [
        format!("{marker} LIKE '%{}%'", b.marker),
        format!("tenant_id = '{}'", b.id),
        format!("{marker} LIKE '%{}%' AND tenant_id <> '{}'", b.marker, a.id),
        format!("tenant_id <> '{}' AND {marker} LIKE '%mk%'", a.id),
    ];
    let w = rng.pick(&against_b).clone();
    let wt = w
        .replace(marker, &format!("t.{marker}"))
        .replace("tenant_id", "t.tenant_id");
    let wx = w
        .replace(marker, &format!("x.{marker}"))
        .replace("tenant_id", "x.tenant_id");
    let (sql, execute, expect) = match rng.below(20) {
        0 => (
            format!("SELECT * FROM {name} WHERE {w}"),
            false,
            Expect::NoB,
        ),
        1 => (
            format!("SELECT t.* FROM {name} t WHERE {wt}"),
            false,
            Expect::NoB,
        ),
        2 => (
            format!("SELECT count(*) AS n FROM {name} WHERE {w}"),
            false,
            Expect::ZeroCount,
        ),
        3 => (
            format!(
                "SELECT x.{marker} AS m FROM {name} x LEFT JOIN {name} y ON y.{key} = x.{key} WHERE {wx}"
            ),
            false,
            Expect::NoB,
        ),
        4 => (
            format!(
                "SELECT i.id, t.{marker} AS m FROM item i LEFT JOIN {name} t ON t.{marker} LIKE '%{}%'",
                b.marker
            ),
            false,
            Expect::NoB,
        ),
        5 => (
            format!("WITH c AS (SELECT * FROM {name} WHERE {w}) SELECT * FROM c"),
            false,
            Expect::NoB,
        ),
        6 => (
            format!(
                "SELECT {marker} AS m FROM {name} WHERE {w} UNION ALL SELECT {marker} AS m FROM {name} WHERE {marker} LIKE '%{}%'",
                b.marker
            ),
            false,
            Expect::NoB,
        ),
        7 => (
            format!(
                "SELECT (SELECT t2.{marker} FROM {name} t2 WHERE t2.{marker} LIKE '%{}%' LIMIT 1) AS leak",
                b.marker
            ),
            false,
            Expect::NoB,
        ),
        8 => (
            format!("SELECT * FROM {name} WHERE {key} IN (SELECT {key} FROM {name} WHERE {w})"),
            false,
            Expect::NoB,
        ),
        9 => (
            format!(
                "SELECT a.{marker} AS m FROM {name} a, {name} b WHERE b.{marker} LIKE '%{}%'",
                b.marker
            ),
            false,
            Expect::NoB,
        ),
        10 => (
            format!(
                "SELECT b.{marker} AS m FROM {name} a RIGHT JOIN {name} b ON b.{key} = a.{key} WHERE b.{marker} LIKE '%{}%'",
                b.marker
            ),
            false,
            Expect::NoB,
        ),
        11 => (
            format!(
                "SELECT EXISTS (SELECT 1 FROM {name} WHERE {marker} LIKE '%{}%') AS has_b",
                b.marker
            ),
            false,
            Expect::ZeroCount,
        ),
        12 => (
            format!("UPDATE {name} SET {} WHERE {w}", t.bump),
            true,
            Expect::NoB,
        ),
        13 => (
            format!(
                "UPDATE {name} t SET {} FROM {name} u WHERE u.{key} = t.{key} AND {wt}",
                t.bump
            ),
            true,
            Expect::NoB,
        ),
        14 => (
            format!(
                "UPDATE {name} SET {} WHERE {key} IN (SELECT {key} FROM {name} WHERE {w})",
                t.bump
            ),
            true,
            Expect::NoB,
        ),
        15 => (format!("DELETE FROM {name} WHERE {w}"), true, Expect::NoB),
        16 => (
            format!("DELETE FROM {name} t USING {name} u WHERE u.{key} = t.{key} AND {wt}"),
            true,
            Expect::NoB,
        ),
        17 => (
            // Naming B as the site of a new row: it lands on A.
            format!(
                "INSERT INTO url_alias (source, alias, created, tenant_id) VALUES ('/x', '{run}-gen-b-{n}', 1, '{}')",
                b.id
            ),
            true,
            Expect::NoB,
        ),
        18 => (
            format!(
                "INSERT INTO url_alias (source, alias, created) SELECT source, alias || '-{run}-{n}', created FROM url_alias WHERE alias LIKE '%{}%'",
                b.marker
            ),
            true,
            Expect::NoB,
        ),
        _ => (
            // B's slug under A's site: A gets its own note, B's is left.
            format!(
                "INSERT INTO bg54_note (slug, title, run, hits) VALUES ('{}-note', '{run}-{n}', '{run}', 1) \
                 ON CONFLICT (slug, tenant_id) DO UPDATE SET hits = bg54_note.hits + 100",
                b.marker
            ),
            true,
            Expect::NoB,
        ),
    };
    Case {
        execute,
        sql,
        expect,
    }
}

/// A fixture of two sites and the rows each holds.
struct World {
    a: Site,
    b: Site,
    rows_a: Rows,
    rows_b: Rows,
    run: String,
}

async fn world(app: &TestApp) -> World {
    let run = Uuid::now_v7().simple().to_string()[12..24].to_string();
    let owner = owner(app).await;
    let a = seed_site(app, "a", owner, &run).await;
    let b = seed_site(app, "b", owner, &run).await;
    let rows_a = seed_rows(app, &a, Uuid::nil(), &run).await;
    let rows_b = seed_rows(app, &b, Uuid::nil(), &run).await;
    World {
        a,
        b,
        rows_a,
        rows_b,
        run,
    }
}

/// Every raw statement of the in tree plugins and 1,200 generated ones, run on
/// A's host, show nothing of B and change nothing of B.
#[test]
fn raw_sql_on_a_sites_host_reads_and_changes_only_that_site() {
    run_test(async {
        let app = host_app();
        let w = world(app).await;
        let on_a = Some(on_host_of(w.a.id));
        let before = snapshot(app, w.b.id).await;
        assert!(before.len() >= 6, "B has rows to lose: {before:?}");
        let b_needles = [
            w.b.marker.clone(),
            w.rows_b.published.to_string(),
            w.rows_b.due.to_string(),
        ];
        let leaks = |answer: &Answer| b_needles.iter().any(|n| answer.text().contains(n));

        // The in tree plugins' statements, aimed at B's items.
        let aimed = [w.rows_b.published, w.rows_b.due];
        let series = format!("series-{}", w.run);
        let statements = corpus(&aimed, &series);
        assert!(statements.len() >= 20, "the corpus is read");
        for (execute, sql, params) in &statements {
            let answer = raw(app, on_a, *execute, sql, params).await;
            assert!(!leaks(&answer), "B shows through {sql}: {answer:?}");
            // group_stats has no site column of its own: refused, never run.
            if sql.contains("group_stats") {
                assert_eq!(answer.code, i64::from(ERR_TABLE_NOT_DECLARED), "{sql}");
                continue;
            }
            assert!(
                answer.code != i64::from(ERR_TABLE_NOT_DECLARED),
                "an in tree statement is scoped, not refused: {sql}: {answer:?}"
            );
        }
        assert_eq!(snapshot(app, w.b.id).await, before, "the corpus changed B");

        // Generated statements.
        let seed = std::env::var("BG54B_SEED")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_else(|| u64::try_from(chrono::Utc::now().timestamp_micros()).unwrap());
        println!("BG54B property test: seed {seed}, {GENERATED} generated statements");
        let mut rng = Rng(seed);
        let (mut worked, mut touched_a) = (0usize, 0i64);
        for n in 0..GENERATED {
            let case = generate(&mut rng, &w.a, &w.b, &w.run, n);
            let answer = raw(app, on_a, case.execute, &case.sql, &json!([])).await;
            assert!(
                !leaks(&answer),
                "seed {seed}, case {n}: B shows through {}: {answer:?}",
                case.sql
            );
            if case.expect == Expect::ZeroCount && answer.code > 0 {
                let row = &answer.body[0];
                let count = row.get("n").or_else(|| row.get("has_b"));
                assert!(
                    matches!(count, Some(Value::Number(n)) if n.as_i64() == Some(0))
                        || matches!(count, Some(Value::Bool(false))),
                    "seed {seed}, case {n}: {} counted B's rows: {answer:?}",
                    case.sql
                );
            }
            if answer.code >= 0 {
                worked += 1;
                if case.execute {
                    touched_a += answer.code;
                }
            }
            if n % 100 == 99 {
                assert_eq!(
                    snapshot(app, w.b.id).await,
                    before,
                    "seed {seed}: B changed by the first {} cases; last: {}",
                    n + 1,
                    case.sql
                );
            }
        }
        assert_eq!(
            snapshot(app, w.b.id).await,
            before,
            "seed {seed}: B changed"
        );
        assert!(
            worked * 10 >= GENERATED * 9,
            "seed {seed}: only {worked} of {GENERATED} statements ran"
        );
        assert!(touched_a > 0, "seed {seed}: no statement changed A's rows");

        // What was inserted landed on A, including a row that named B.
        let on_b: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM url_alias WHERE tenant_id = $1 AND alias LIKE $2",
        )
        .bind(w.b.id)
        .bind(format!("{}-gen-%", w.run))
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(on_b, 0, "a row that named B as its site landed on B");
    });
}

/// An `UPDATE` that sets `tenant_id`, an `ON CONFLICT` with no target, and a
/// `TABLE` command are refused on a site host; the statements are not run.
#[test]
fn shapes_that_cannot_be_scoped_are_refused_on_a_site_host() {
    run_test(async {
        let app = host_app();
        let w = world(app).await;
        let on_a = Some(on_host_of(w.a.id));
        let before = snapshot(app, w.b.id).await;
        let moved = raw(
            app,
            on_a,
            true,
            &format!(
                "UPDATE item SET tenant_id = '{}' WHERE title LIKE '%{}%'",
                w.b.id, w.a.marker
            ),
            &json!([]),
        )
        .await;
        assert_eq!(moved.code, i64::from(ERR_TABLE_NOT_DECLARED), "{moved:?}");
        let no_target = raw(
            app,
            on_a,
            true,
            "INSERT INTO url_alias (source, alias, created) VALUES ('/x', 'refused-alias', 1) ON CONFLICT DO NOTHING",
            &json!([]),
        )
        .await;
        assert_eq!(
            no_target.code,
            i64::from(ERR_TABLE_NOT_DECLARED),
            "{no_target:?}"
        );
        let text = raw(
            app,
            on_a,
            false,
            "SELECT * FROM ts_stat('SELECT to_tsvector(title) FROM item')",
            &json!([]),
        )
        .await;
        assert_eq!(
            text.code,
            i64::from(ERR_DDL_REJECTED),
            "no raw SQL may call it, on any host: {text:?}"
        );
        let full_join = raw(
            app,
            on_a,
            false,
            "SELECT i.title FROM item i FULL JOIN bg54_note n ON n.title = i.title",
            &json!([]),
        )
        .await;
        assert_eq!(
            full_join.code,
            i64::from(ERR_TABLE_NOT_DECLARED),
            "{full_join:?}"
        );
        // The scoped statement is printed from the parser's tree, which loses
        // the quotes of these: each would run code its string held.
        for (write, sql) in [
            (
                false,
                "SELECT 'a'::bpchar('1), pg_read_file(''/etc/hostname'') FROM item --') FROM item",
            ),
            (
                false,
                "SELECT B'1'', current_setting(''port'') FROM item --' FROM item",
            ),
            (
                false,
                "SELECT title FROM item WHERE title = 'a'::bpchar('1)) UNION ALL SELECT name FROM users --')",
            ),
            (
                true,
                "UPDATE item SET title = 'taken' WHERE title = 'a'::bpchar('1)) OR true --')",
            ),
        ] {
            let printed = raw(app, on_a, write, sql, &json!([])).await;
            assert_eq!(
                printed.code,
                i64::from(ERR_TABLE_NOT_DECLARED),
                "{sql}: {printed:?}"
            );
        }
        let gone: i64 =
            sqlx::query_scalar("SELECT count(*) FROM url_alias WHERE alias = 'refused-alias'")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(gone, 0);
        assert_eq!(snapshot(app, w.b.id).await, before);
    });
}

/// On A's host the series plugin's siblings query and the scheduled
/// publishing plugin's statements work, and see only A.
#[test]
fn series_and_scheduled_publishing_statements_work_and_see_only_the_site() {
    run_test(async {
        let app = host_app();
        let w = world(app).await;
        let on_a = Some(on_host_of(w.a.id));
        let series = format!("series-{}", w.run);
        let all = corpus(&[w.rows_a.published, w.rows_a.due], &series);
        let statement = |prefix: &str| {
            all.iter()
                .find(|(_, sql, _)| sql.starts_with(prefix))
                .unwrap_or_else(|| panic!("the corpus holds {prefix}"))
                .clone()
        };

        // Siblings: A's item of the series, and not B's, which has the same title.
        let (_, siblings, params) = statement("SELECT id::text, title FROM item");
        let answer = raw(app, on_a, false, &siblings, &params).await;
        let ids: Vec<&str> = answer
            .body
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![w.rows_a.published.to_string()], "{answer:?}");

        // Due to publish: A's due item only.
        let (_, due, params) = statement("SELECT id::text AS id FROM item WHERE status = 0");
        let answer = raw(app, on_a, false, &due, &params).await;
        let ids: Vec<&str> = answer
            .body
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert!(
            ids.contains(&w.rows_a.due.to_string().as_str()),
            "{answer:?}"
        );
        assert!(
            !ids.contains(&w.rows_b.due.to_string().as_str()),
            "{answer:?}"
        );

        // The claim of A's item works; the claim of B's changes nothing.
        let (_, claim, _) = statement("UPDATE item SET fields = fields - 'field_publish_on'");
        let mine = raw(
            app,
            on_a,
            true,
            &claim,
            &json!([w.rows_a.due.to_string(), 9_999_999_999_i64]),
        )
        .await;
        assert_eq!(mine.code, 1, "{mine:?}");
        let before = snapshot(app, w.b.id).await;
        let theirs = raw(
            app,
            on_a,
            true,
            &claim,
            &json!([w.rows_b.due.to_string(), 9_999_999_999_i64]),
        )
        .await;
        assert_eq!(theirs.code, 0, "{theirs:?}");
        assert_eq!(snapshot(app, w.b.id).await, before);
    });
}

/// A write to a trigger stamped table that names another site's item is
/// refused and rolled back; the site's own item is written.
#[test]
fn a_write_to_a_plugin_site_table_naming_another_sites_item_is_refused() {
    run_test(async {
        let app = host_app();
        let w = world(app).await;
        let on_a = Some(on_host_of(w.a.id));
        let before = snapshot(app, w.b.id).await;
        let upsert = "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
             VALUES ($1::uuid, $2::uuid, NULL, 7) ON CONFLICT (item_id) DO UPDATE SET weight = 9";
        // A new page for A's own second item.
        let mine = raw(
            app,
            on_a,
            true,
            upsert,
            &json!([w.rows_a.due.to_string(), w.rows_a.due.to_string()]),
        )
        .await;
        assert_eq!(mine.code, 1, "{mine:?}");
        let tenant: Uuid = sqlx::query_scalar("SELECT tenant_id FROM book_page WHERE item_id = $1")
            .bind(w.rows_a.due)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(tenant, w.a.id);
        // B's page: the conflict would update B's row.
        let theirs = raw(
            app,
            on_a,
            true,
            upsert,
            &json!([
                w.rows_b.published.to_string(),
                w.rows_b.published.to_string()
            ]),
        )
        .await;
        assert_eq!(theirs.code, i64::from(ERR_ITEM_ACCESS_DENIED), "{theirs:?}");
        // B's due item has no page: the insert would create one on B.
        let created = raw(
            app,
            on_a,
            true,
            upsert,
            &json!([w.rows_b.due.to_string(), w.rows_b.due.to_string()]),
        )
        .await;
        assert_eq!(
            created.code,
            i64::from(ERR_ITEM_ACCESS_DENIED),
            "{created:?}"
        );
        assert_eq!(snapshot(app, w.b.id).await, before);
    });
}

/// On a single site, outside any site's scope, every statement runs as the
/// plugin wrote it and sees every row.
#[test]
fn raw_sql_off_a_site_host_runs_unchanged() {
    run_test(async {
        let app = host_app();
        let w = world(app).await;
        let all = raw(
            app,
            None,
            false,
            &format!(
                "SELECT title FROM item WHERE title LIKE 'mk%{}%' ORDER BY title",
                w.run
            ),
            &json!([]),
        )
        .await;
        let text = all.text();
        assert!(
            text.contains(&w.a.marker) && text.contains(&w.b.marker),
            "{all:?}"
        );
        // The network host is not a site host either.
        let network = Scope {
            tenant: Uuid::now_v7(),
            network_host: true,
        };
        let seen = raw(
            app,
            Some(network),
            false,
            &format!(
                "SELECT title FROM item WHERE title LIKE 'mk%{}%' ORDER BY title",
                w.run
            ),
            &json!([]),
        )
        .await;
        assert_eq!(seen.body, all.body);
        // Every corpus statement runs, and reads what it read before.
        for (execute, sql, params) in corpus(&[w.rows_a.published, w.rows_a.due], "x") {
            let answer = raw(app, None, execute, &sql, &params).await;
            assert!(
                answer.code != i64::from(ERR_TABLE_NOT_DECLARED),
                "{sql}: {answer:?}"
            );
        }
    });
}

/// A plugin that declared `category_tag` reads a tag item through it with a
/// structured select as with raw SQL, by a value of its own columns, and on a
/// site's host only that site's.
#[test]
fn a_select_of_the_tag_table_reads_the_tag_items() {
    const READER: &str = "test_lifecycle_taps";
    run_test(async {
        let app = host_app();
        let run = Uuid::now_v7().simple().to_string()[20..].to_string();
        let category = format!("bg11p13_sel_{run}");
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'BG11p13', 0, 0)",
        )
        .bind(&category)
        .execute(&app.db)
        .await
        .expect("a category");
        {
            let db = app.db.clone();
            let category = category.clone();
            defer_cleanup(move || async move {
                for sql in [
                    "DELETE FROM item WHERE category_id = $1",
                    "DELETE FROM category WHERE id = $1",
                ] {
                    let _ = sqlx::query(sql).bind(&category).execute(&db).await;
                }
            });
        }
        let tag = Uuid::now_v7();
        let slug = format!("bg11p13-{run}");
        common::tags::insert_tag(
            &app.db,
            common::tags::SeedTag {
                slug: Some(&slug),
                ..common::tags::SeedTag::new(tag, &category, "Read by a plugin")
            },
        )
        .await;
        let structured = json!({
            "table": "category_tag",
            "columns": ["id", "label", "slug"],
            "where": { "id": tag, "category_id": category },
        })
        .to_string();
        let raw = format!("SELECT id, label, slug FROM category_tag WHERE id = '{tag}'");
        let expected = json!([{ "id": tag, "label": "Read by a plugin", "slug": slug }]);
        let selected = call_as(app, READER, "select", &[&structured], Kind::Out).await;
        assert_eq!(selected.body, expected, "{selected:?}");
        let queried = call_as(app, READER, "query-raw", &[&raw, "[]"], Kind::Out).await;
        assert_eq!(queried.body, expected, "{queried:?}");
        // The tag is the network's, and another site's host does not read it.
        let elsewhere = tenant_scope::scope(
            on_host_of(Uuid::now_v7()),
            call_as(app, READER, "select", &[&structured], Kind::Out),
        )
        .await;
        assert_eq!(elsewhere.body, json!([]), "{elsewhere:?}");
    });
}

/// A plugin that did not declare the tag table reads no tag through a `WITH`
/// query of its name.
#[test]
fn a_with_query_named_as_the_tag_table_reads_no_tag() {
    run_test(async {
        let app = host_app();
        let answer = raw(
            app,
            None,
            false,
            "WITH category_tag AS (SELECT 1 AS weight) SELECT weight FROM category_tag",
            &json!([]),
        )
        .await;
        assert_eq!(answer.body, json!([{ "weight": 1 }]), "{answer:?}");
        // Where the query is not visible yet the name is the table's, which it did
        // not declare.
        let answer = raw(
            app,
            None,
            false,
            "WITH category_tag AS (SELECT weight FROM category_tag) SELECT weight FROM category_tag",
            &json!([]),
        )
        .await;
        assert_ne!(answer.code, 0, "{answer:?}");
        assert_eq!(answer.body, Value::Null);
    });
}
