#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG54a: plugin storage per site. On a site's own host every structured
//! plugin database call reads only that site's rows and writes only that
//! site, for the kernel's per site tables and for a plugin's own tables
//! declared in `[capabilities] site_tables`, whose unique keys the kernel
//! widens to lead with `tenant_id`.
//!
//! The structured calls are made by a WAT probe that imports the real `db`
//! host functions, under the allowlist the kernel derives from a real
//! plugin's manifest and migrations (`plugins/test_site_tables`, and
//! `trovato_spam`'s for its comment write), inside the scope a request on a
//! site's host runs in. `trovato_book` runs as its real WASM. The plugin's
//! migration runs through the real plugin migration runner, which is where
//! the kernel makes the declared table per site.
//!
//! Two sites, A and B, are made through the production site service in a
//! `host` resolution mode app; everything a test makes is removed with them
//! or by its own cleanup.
//!
//! Requires Postgres, Redis and `plugins/trovato_book/trovato_book.wasm`.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::host;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginConfig, PluginInfo, PluginRuntime, PluginState};
use trovato_kernel::tap::{RequestState, TapDispatcher, TapRegistry, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_sdk::host_errors::{
    ERR_DB_GUARD_UNMATCHED, ERR_ITEM_ACCESS_DENIED, ERR_PARAM_DESERIALIZE, ERR_SQL_FAILED,
    ERR_TABLE_NOT_DECLARED,
};
use uuid::Uuid;
use wasmtime::{Engine, Linker, Module, Store};

const NETWORK_HOST: &str = "network.plugin-site-tables-test.invalid";
const BASE_DOMAIN: &str = "plugin-site-tables-test.invalid";
const PASSWORD: &str = "test-password-123";

/// The fixture plugin whose table `bg54_note` is declared per site.
const FIXTURE: &str = "test_site_tables";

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
                // The fixture's and the book's own migrations, through the
                // real plugin migration runner: where the kernel makes a
                // declared table per site.
                common::ensure_plugin_tables(&app, FIXTURE);
                common::ensure_plugin_tables(&app, "trovato_book");
                app
            })
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

/// Serializes the tests that write or move network rows of `bg54_note`: the
/// backfill moves every network row, so another test's must not be there,
/// in this process or another on the database. The `trovato_book` backfill
/// test also replaces the book's site policy, so the book's outline test
/// holds it shared.
static NETWORK_ROWS: common::SiteLock = common::SiteLock::new("plugin:test_site_tables");

fn plugin_dir(plugin: &str) -> PathBuf {
    common::project_root().join("plugins").join(plugin)
}

fn plugin_info(plugin: &str) -> PluginInfo {
    PluginInfo::parse(&plugin_dir(plugin).join(format!("{plugin}.info.toml")))
        .unwrap_or_else(|e| panic!("parse {plugin}'s manifest: {e:#}"))
}

/// The allowlist the kernel derives for `plugin` from its real manifest and
/// migrations.
fn policy_of(plugin: &str) -> DbPolicy {
    DbPolicy::derive(&plugin_info(plugin), &plugin_dir(plugin))
}

/// What a host function answered: its code (bytes written, rows affected, or
/// a negative error) and the JSON it wrote, when it wrote some.
#[derive(Debug)]
struct Answer {
    code: i64,
    body: Value,
}

/// How a host function answers: JSON into an output buffer (`i32`), or a
/// row count (`i64`).
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Out,
    Count,
}

const OUT_AT: usize = 524_288;
const OUT_MAX: usize = 262_144;

/// A module that calls `trovato:kernel/db` `func` once with `args`, or the
/// function of another interface named `interface/func` (`query/run`).
fn probe_wat(func: &str, args: &[&str], kind: Kind) -> String {
    let (interface, func) = func.split_once('/').unwrap_or(("db", func));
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
        "(module\n  (import \"trovato:kernel/{interface}\" \"{func}\" (func $f (param{params}) (result {result})))\n  \
         (memory (export \"memory\") 16)\n{data}  (func (export \"run\") (result {result})\n    \
         (call $f{pushes})))"
    )
}

/// Call `func` with `args` as `plugin`, under its derived allowlist.
async fn call(app: &TestApp, plugin: &str, func: &str, args: &[&str], kind: Kind) -> Answer {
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

/// [`call`] inside `scope`, or outside any scope (a single site) when `None`.
async fn call_in(
    app: &TestApp,
    scope: Option<Scope>,
    plugin: &str,
    func: &str,
    args: &[&str],
    kind: Kind,
) -> Answer {
    match scope {
        Some(scope) => tenant_scope::scope(scope, call(app, plugin, func, args, kind)).await,
        None => call(app, plugin, func, args, kind).await,
    }
}

/// The structured calls, as `plugin` makes them, in `scope`.
struct Calls<'a> {
    app: &'a TestApp,
    scope: Option<Scope>,
    plugin: &'a str,
}

impl Calls<'_> {
    async fn select(&self, query: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "select",
            &[&query.to_string()],
            Kind::Out,
        )
        .await
    }

    async fn insert(&self, table: &str, data: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "insert",
            &[table, &data.to_string()],
            Kind::Out,
        )
        .await
    }

    async fn update(&self, table: &str, data: Value, where_: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "update",
            &[table, &data.to_string(), &where_.to_string()],
            Kind::Count,
        )
        .await
    }

    async fn delete(&self, table: &str, where_: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "delete",
            &[table, &where_.to_string()],
            Kind::Count,
        )
        .await
    }

    async fn upsert(&self, table: &str, data: Value, conflict: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "upsert",
            &[table, &data.to_string(), &conflict.to_string()],
            Kind::Out,
        )
        .await
    }

    async fn insert_many(&self, table: &str, rows: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "insert-many",
            &[table, &rows.to_string()],
            Kind::Count,
        )
        .await
    }

    async fn batch(&self, ops: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "batch",
            &[&ops.to_string()],
            Kind::Out,
        )
        .await
    }

    /// `query.run` of a Gather definition, first page.
    async fn query_run(&self, definition: Value) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "query/run",
            &[&definition.to_string(), "{}"],
            Kind::Out,
        )
        .await
    }

    async fn query_raw(&self, sql: &str) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "query-raw",
            &[sql, "[]"],
            Kind::Out,
        )
        .await
    }

    async fn execute_raw(&self, sql: &str) -> Answer {
        call_in(
            self.app,
            self.scope,
            self.plugin,
            "execute-raw",
            &[sql, "[]"],
            Kind::Count,
        )
        .await
    }
}

/// A site made through the production site service, removed with every row
/// a test put on it.
struct Site {
    id: Uuid,
    machine_name: String,
}

async fn owner(app: &TestApp) -> Uuid {
    let name = format!("bg54a_{}", &Uuid::now_v7().simple().to_string()[16..]);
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

async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> Site {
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
            "DELETE FROM bg54_coded WHERE tenant_id = $1",
            "DELETE FROM book_page WHERE tenant_id = $1",
            "DELETE FROM group_type WHERE tenant_id = $1",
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
        machine_name,
    }
}

/// Two sites, A and B, owned by one fresh user.
async fn two_sites(app: &TestApp) -> (Site, Site, Uuid) {
    let owner = owner(app).await;
    let a = seed_site(app, "bg54a-a", owner).await;
    let b = seed_site(app, "bg54a-b", owner).await;
    (a, b, owner)
}

/// A run's own marker, and the removal of the network rows it writes.
fn run_marker(app: &TestApp) -> String {
    let run = Uuid::now_v7().simple().to_string();
    let (db, marker) = (app.db.clone(), run.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM bg54_note WHERE run = $1")
            .bind(&marker)
            .execute(&db)
            .await;
    });
    run
}

/// Every `(slug, title, tenant_id)` of the run's notes, by slug then site.
async fn notes(app: &TestApp, run: &str) -> Vec<(String, String, Uuid)> {
    sqlx::query_as(
        "SELECT slug, title, tenant_id FROM bg54_note WHERE run = $1 ORDER BY slug, tenant_id",
    )
    .bind(run)
    .fetch_all(&app.db)
    .await
    .expect("read notes")
}

/// The sites of the rows a JSON answer lists.
fn tenants_of(rows: &Value) -> Vec<Uuid> {
    rows.as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            row["tenant_id"]
                .as_str()
                .expect("tenant_id")
                .parse()
                .unwrap()
        })
        .collect()
}

/// An item of the `conference` fixture type stored on `tenant`.
async fn item_on(app: &TestApp, tenant: Uuid, title: &str, author: Uuid) -> Uuid {
    // Content names an author of its own site.
    let author = app.account_on(tenant, author).await;
    app.ensure_conference_type().await;
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
         sticky, fields, language, tenant_id) \
         VALUES ($1, 'conference', $2, $3, 1, $4, $4, 0, 0, '{}'::jsonb, 'en', $5)",
    )
    .bind(id)
    .bind(title)
    .bind(author)
    .bind(now)
    .bind(tenant)
    .execute(&app.db)
    .await
    .expect("insert item");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM book_page WHERE item_id = $1 OR book_id = $1")
            .bind(id)
            .execute(&db)
            .await;
        let _ = sqlx::query(common::comments::REMOVE_ON)
            .bind(id)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// A pending comment on `item`, stored on `tenant`.
async fn comment_on(app: &TestApp, tenant: Uuid, item: Uuid, body: &str, author: Uuid) -> Uuid {
    // Content names an author of its own site.
    let author = app.account_on(tenant, author).await;
    common::comments::Seed {
        format: "filtered_html",
        status: 2,
        ..common::comments::Seed::new(item, author, body)
    }
    .store(&app.db)
    .await
}

async fn comment_status(app: &TestApp, id: Uuid) -> i16 {
    sqlx::query_scalar("SELECT status FROM comment WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .expect("comment status")
}

// ── The declared plugin table ──────────────────────────────────────────

/// The kernel made the declared table per site: `tenant_id` with the network
/// as its default, and both unique keys leading with it.
#[test]
fn the_declared_table_is_made_per_site_with_its_unique_keys_widened() {
    run_test(async {
        let app = host_app();
        let (nullable, default): (String, Option<String>) = sqlx::query_as(
            "SELECT is_nullable, column_default FROM information_schema.columns \
             WHERE table_name = 'bg54_note' AND column_name = 'tenant_id'",
        )
        .fetch_one(&app.db)
        .await
        .expect("bg54_note has tenant_id");
        assert_eq!(nullable, "NO");
        assert!(
            default
                .as_deref()
                .is_some_and(|d| d.contains(&DEFAULT_TENANT_ID.to_string())),
            "tenant_id defaults to the network tenant: {default:?}"
        );
        let uniques: Vec<String> = sqlx::query_scalar(
            "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i \
             WHERE i.indrelid = 'bg54_note'::regclass AND i.indisunique AND NOT i.indisprimary \
             ORDER BY 1",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(
            uniques.len(),
            2,
            "both unique keys are still there: {uniques:?}"
        );
        for def in &uniques {
            assert!(
                def.contains("(tenant_id, "),
                "every unique key leads with tenant_id: {def}"
            );
        }
        // A column a key only INCLUDEs stays out of the key.
        let coded: String =
            sqlx::query_scalar("SELECT pg_get_indexdef('bg54_coded_code_uq'::regclass)")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(
            coded.contains("(tenant_id, code) INCLUDE (hits)"),
            "the INCLUDE key widens on its key column: {coded}"
        );
        // The primary key is the row's identity and stays as it was.
        let pk: String = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = 'bg54_note'::regclass AND contype = 'p'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(pk, "PRIMARY KEY (id)");
    });
}

/// On A's host the fixture's every structured call sees and changes only A's
/// rows, an insert stores A whatever it says, and one slug exists on both.
#[test]
fn on_a_site_host_a_declared_table_is_filtered_and_stamped() {
    run_test(async {
        let app = host_app();
        let (a, b, _) = two_sites(app).await;
        let run = run_marker(app);
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };
        let on_b = Calls {
            app,
            scope: Some(on_host_of(b.id)),
            plugin: FIXTURE,
        };

        // Insert: stored on the site whose host it came from, even when the
        // plugin names another.
        let stored = on_a
            .insert("bg54_note", json!({"slug": "one", "run": run}))
            .await;
        assert!(stored.code > 0, "insert on A: {stored:?}");
        assert_eq!(tenants_of(&stored.body), vec![a.id]);
        let forged = on_a
            .insert(
                "bg54_note",
                json!({"slug": "two", "run": run, "tenant_id": b.id.to_string()}),
            )
            .await;
        assert!(forged.code > 0, "insert naming B on A: {forged:?}");
        assert_eq!(tenants_of(&forged.body), vec![a.id], "B's id is overridden");

        // The same slug on another site: the unique key is per site.
        let on_b_one = on_b
            .insert("bg54_note", json!({"slug": "one", "run": run}))
            .await;
        assert!(on_b_one.code > 0, "slug 'one' on B as well: {on_b_one:?}");
        let dup = on_a
            .insert("bg54_note", json!({"slug": "one", "run": run}))
            .await;
        assert!(dup.code < 0, "but twice on A it is still unique: {dup:?}");

        // Select: A's rows only.
        let read = on_a
            .select(
                json!({"table": "bg54_note", "where": {"run": run}, "order": [{"column": "slug"}]}),
            )
            .await;
        assert!(read.code > 0, "select on A: {read:?}");
        assert_eq!(tenants_of(&read.body), vec![a.id, a.id]);

        // Update: A's row of the shared slug only, and never the site.
        let changed = on_a
            .update(
                "bg54_note",
                json!({"title": "A one"}),
                json!({"slug": "one", "run": run}),
            )
            .await;
        assert_eq!(changed.code, 1, "update on A changes A's row: {changed:?}");
        let moved = on_a
            .update(
                "bg54_note",
                json!({"tenant_id": b.id.to_string()}),
                json!({"slug": "two", "run": run}),
            )
            .await;
        assert!(moved.code < 0, "an update may not set tenant_id: {moved:?}");

        // Upsert: the conflict is A's row, never B's.
        let up = on_a
            .upsert(
                "bg54_note",
                json!({"slug": "one", "run": run, "title": "A one again"}),
                json!({"target": ["slug"]}),
            )
            .await;
        assert!(up.code > 0, "upsert on A: {up:?}");
        assert_eq!(tenants_of(&up.body), vec![a.id]);
        let fresh = on_a
            .upsert(
                "bg54_note",
                json!({"slug": "three", "run": run, "title": "A three"}),
                json!({"target": ["slug"]}),
            )
            .await;
        assert!(fresh.code > 0, "upsert of a new slug on A: {fresh:?}");
        assert_eq!(tenants_of(&fresh.body), vec![a.id]);

        // Insert many: every row on A.
        let many = on_a
            .insert_many(
                "bg54_note",
                json!([
                    {"slug": "four", "run": run, "tenant_id": b.id.to_string()},
                    {"slug": "five", "run": run, "tenant_id": b.id.to_string()},
                ]),
            )
            .await;
        assert_eq!(many.code, 2, "insert-many on A: {many:?}");

        // Batch: the same rules, op by op.
        let batch = on_a
            .batch(json!([
                {"op": "insert", "table": "bg54_note", "data": {"slug": "six", "run": run}},
                {"op": "update", "table": "bg54_note", "add": {"hits": 1}, "guard": true,
                 "where": {"slug": "one", "run": run}},
                {"op": "upsert", "table": "bg54_note",
                 "data": {"slug": "four", "run": run, "title": "A four"},
                 "conflict": {"target": ["slug"]}},
                {"op": "delete", "table": "bg54_note", "where": {"slug": "five", "run": run}},
            ]))
            .await;
        assert!(batch.code > 0, "batch on A: {batch:?}");

        // Delete: A's row of the shared slug, never B's.
        let gone = on_a
            .delete("bg54_note", json!({"slug": "one", "run": run}))
            .await;
        assert_eq!(gone.code, 1, "delete on A removes A's row: {gone:?}");

        assert_eq!(
            notes(app, &run).await,
            {
                let mut expected = vec![
                    ("four".to_string(), "A four".to_string(), a.id),
                    ("one".to_string(), String::new(), b.id),
                    ("six".to_string(), String::new(), a.id),
                    ("three".to_string(), "A three".to_string(), a.id),
                    ("two".to_string(), String::new(), a.id),
                ];
                expected.sort();
                expected
            },
            "B's row is as it was, and every other row is A's"
        );
        let hits: i64 = sqlx::query_scalar(
            "SELECT hits FROM bg54_note WHERE run = $1 AND tenant_id = $2 AND slug = 'one'",
        )
        .bind(&run)
        .bind(b.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(hits, 0, "the batch's guarded add never reached B's row");

        // On B's host, B sees its own row and none of A's.
        let read_b = on_b
            .select(json!({"table": "bg54_note", "where": {"run": run}}))
            .await;
        assert_eq!(tenants_of(&read_b.body), vec![b.id]);
    });
}

/// Raw SQL over a declared table is scoped to the site on a site host (BG54b;
/// refused before): it reads only A's rows and changes only A's.
#[test]
fn raw_sql_over_a_declared_table_is_scoped_on_a_site_host() {
    run_test(async {
        let app = host_app();
        let (a, b, _) = two_sites(app).await;
        let run = run_marker(app);
        for (site, slug) in [(&a, "mine"), (&b, "theirs")] {
            sqlx::query(
                "INSERT INTO bg54_note (slug, title, run, tenant_id) VALUES ($1, $2, $3, $4)",
            )
            .bind(format!("{slug}-{run}"))
            .bind(format!("{slug} {run}"))
            .bind(&run)
            .bind(site.id)
            .execute(&app.db)
            .await
            .expect("seed note");
        }
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };
        let read = on_a
            .query_raw(&format!("SELECT slug FROM bg54_note WHERE run = '{run}'"))
            .await;
        assert_eq!(
            read.body,
            json!([{"slug": format!("mine-{run}")}]),
            "{read:?}"
        );
        let write = on_a
            .execute_raw(&format!(
                "UPDATE bg54_note SET hits = 5 WHERE run = '{run}'"
            ))
            .await;
        assert_eq!(write.code, 1, "{write:?}");
        let hits: Vec<(String, i64)> =
            sqlx::query_as("SELECT slug, hits FROM bg54_note WHERE run = $1 ORDER BY slug")
                .bind(&run)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(
            hits,
            vec![(format!("mine-{run}"), 5), (format!("theirs-{run}"), 0)]
        );
    });
}

// ── Kernel tables ──────────────────────────────────────────────────────

/// On A's host a structured select of `item` and `comment` answers A's rows,
/// and an update of B's comment by id changes nothing while A's changes.
#[test]
fn on_a_site_host_kernel_per_site_tables_answer_only_that_site() {
    run_test(async {
        let app = host_app();
        let (a, b, author) = two_sites(app).await;
        let title = format!("bg54a item {}", Uuid::now_v7().simple());
        let item_a = item_on(app, a.id, &title, author).await;
        let item_b = item_on(app, b.id, &title, author).await;
        let body = format!("bg54a comment {}", Uuid::now_v7().simple());
        let comment_a = comment_on(app, a.id, item_a, &body, author).await;
        let comment_b = comment_on(app, b.id, item_b, &body, author).await;
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };

        let items = on_a
            .select(
                json!({"table": "item", "columns": ["id", "tenant_id"], "where": {"title": title}}),
            )
            .await;
        assert!(items.code > 0, "select item on A: {items:?}");
        assert_eq!(items.body[0]["id"], json!(item_a.to_string()));
        assert_eq!(tenants_of(&items.body), vec![a.id]);
        // A name spelled in another case is outside the plugin's allowlist,
        // which names `item`: refused, never read unscoped.
        let folded = on_a
            .select(
                json!({"table": "Item", "columns": ["id", "tenant_id"], "where": {"title": title}}),
            )
            .await;
        assert_eq!(folded.code, i64::from(ERR_TABLE_NOT_DECLARED), "{folded:?}");

        let comments = on_a
            .select(json!({"table": "comment", "columns": ["id", "tenant_id"], "where": {"body": body}}))
            .await;
        assert!(comments.code > 0, "select comment on A: {comments:?}");
        assert_eq!(tenants_of(&comments.body), vec![a.id]);

        let theirs = on_a
            .update(
                "comment",
                json!({"status": 1}),
                json!({"id": comment_b.to_string()}),
            )
            .await;
        assert_eq!(
            theirs.code, 0,
            "B's comment is not A's to change: {theirs:?}"
        );
        assert_eq!(comment_status(app, comment_b).await, 2);
        // Its own comment is only read by this name: comments are items.
        let ours = on_a
            .update(
                "comment",
                json!({"status": 1}),
                json!({"id": comment_a.to_string()}),
            )
            .await;
        assert_eq!(ours.code, i64::from(ERR_SQL_FAILED), "{ours:?}");
        assert_eq!(comment_status(app, comment_a).await, 2);
        for (item, changed) in [(item_b, 0), (item_a, 1)] {
            let answer = on_a
                .update(
                    "item",
                    json!({"sticky": 1}),
                    json!({"id": item.to_string()}),
                )
                .await;
            assert_eq!(
                answer.code, changed,
                "only A's own item changes: {answer:?}"
            );
        }

        // Nor can an insert put a row on B, or a delete reach B's.
        let gone = on_a
            .delete("comment", json!({"id": comment_b.to_string()}))
            .await;
        assert_eq!(gone.code, 0, "{gone:?}");
        assert_eq!(comment_status(app, comment_b).await, 2);
    });
}

/// `group_type` names a network wide row with `NULL`: on A's host a read
/// answers A's rows and the network's, a write reaches A's alone.
#[test]
fn on_a_site_host_network_rows_are_read_but_never_written() {
    run_test(async {
        let app = host_app();
        let (a, b, _) = two_sites(app).await;
        let tag = &Uuid::now_v7().simple().to_string()[20..];
        let (network, of_a, of_b) = (
            format!("bg54n_{tag}"),
            format!("bg54a_{tag}"),
            format!("bg54b_{tag}"),
        );
        let now = chrono::Utc::now().timestamp();
        for (name, tenant) in [(&network, None), (&of_a, Some(a.id)), (&of_b, Some(b.id))] {
            sqlx::query(
                "INSERT INTO group_type (machine_name, label, config, created, changed, tenant_id) \
                 VALUES ($1, $2, '{}'::jsonb, $3, $3, $4)",
            )
            .bind(name)
            .bind(format!("label {tag}"))
            .bind(now)
            .bind(tenant)
            .execute(&app.db)
            .await
            .expect("seed group type");
        }
        let (db, network_name) = (app.db.clone(), network.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM group_type WHERE machine_name = $1")
                .bind(network_name)
                .execute(&db)
                .await;
        });
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };

        let read = on_a
            .select(json!({"table": "group_type", "columns": ["machine_name"],
                           "where": {"label": format!("label {tag}")},
                           "order": [{"column": "machine_name"}]}))
            .await;
        assert!(read.code > 0, "select group_type on A: {read:?}");
        let names: Vec<&str> = read
            .body
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["machine_name"].as_str().unwrap())
            .collect();
        let mut expected = vec![of_a.as_str(), network.as_str()];
        expected.sort_unstable();
        assert_eq!(names, expected, "A's row and the network's, never B's");

        let label = |name: &str| {
            let db = app.db.clone();
            let name = name.to_string();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT label FROM group_type WHERE machine_name = $1",
                )
                .bind(name)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        let network_write = on_a
            .update(
                "group_type",
                json!({"label": "taken"}),
                json!({"machine_name": network}),
            )
            .await;
        assert_eq!(network_write.code, 0, "{network_write:?}");
        assert_eq!(label(&network).await, format!("label {tag}"));
        let guarded = on_a
            .batch(
                json!([{"op": "update", "table": "group_type", "guard": true,
                           "set": {"label": "taken"}, "where": {"machine_name": network}}]),
            )
            .await;
        assert_eq!(
            guarded.code,
            i64::from(ERR_DB_GUARD_UNMATCHED),
            "a guarded write to a network row is refused: {guarded:?}"
        );
        let removed = on_a
            .delete("group_type", json!({"machine_name": network}))
            .await;
        assert_eq!(removed.code, 0, "{removed:?}");
        assert_eq!(label(&network).await, format!("label {tag}"));

        let own = on_a
            .update(
                "group_type",
                json!({"label": "A's own"}),
                json!({"machine_name": of_a}),
            )
            .await;
        assert_eq!(own.code, 1, "{own:?}");
        assert_eq!(label(&of_a).await, "A's own");
    });
}

// ── The in tree plugins ────────────────────────────────────────────────

/// What enabling `trovato_spam` runs.
const SPAM_MIGRATION: &str =
    include_str!("../../../plugins/trovato_spam/migrations/001_system_moderates_comments.sql");

/// Enabling `trovato_spam` while a site is being deleted grants nothing to the
/// role that goes with it, and does not fail on it.
#[test]
fn enabling_spam_leaves_out_a_role_that_is_being_deleted() {
    run_test(async {
        let app = host_app();
        let (a, _, _) = two_sites(app).await;
        let mut deleting = app.db.begin().await.unwrap();
        let (pid, gone): (i32, Uuid) = sqlx::query_as(
            "DELETE FROM roles WHERE tenant_id = $1 AND machine_name = 'system' \
             RETURNING pg_backend_pid(), id",
        )
        .bind(a.id)
        .fetch_one(&mut *deleting)
        .await
        .expect("delete the site's role");
        let db = app.db.clone();
        let enabling =
            tokio::spawn(async move { sqlx::raw_sql(SPAM_MIGRATION).execute(&db).await });
        loop {
            let waits: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(pid)
            .fetch_one(&app.db)
            .await
            .unwrap();
            if waits {
                break;
            }
            tokio::task::yield_now().await;
        }
        deleting.commit().await.unwrap();
        enabling.await.unwrap().expect("the plugin's migration");
        let granted: i64 =
            sqlx::query_scalar("SELECT count(*) FROM role_permissions WHERE role_id = $1")
                .bind(gone)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(granted, 0);
    });
}

/// `trovato_spam`'s verdict, a save of the item service by the site's `system`
/// account that names the revision it read, lands on A's comment on A's host,
/// and there it can neither read nor save B's.
#[test]
fn spams_verdict_works_on_a_site_host_and_touches_only_that_site() {
    run_test(async {
        let app = host_app();
        // What enabling the plugin runs, for the sites of the test too.
        let (a, b, author) = two_sites(app).await;
        sqlx::raw_sql(SPAM_MIGRATION)
            .execute(&app.db)
            .await
            .expect("the plugin's migration");
        app.state.permissions().invalidate_all();
        let title = format!("bg54a spam {}", Uuid::now_v7().simple());
        let item_a = item_on(app, a.id, &title, author).await;
        let item_b = item_on(app, b.id, &title, author).await;
        let comment_a = comment_on(app, a.id, item_a, "pending on A", author).await;
        let comment_b = comment_on(app, b.id, item_b, "pending on B", author).await;
        let revision_of = |id: Uuid| {
            sqlx::query_scalar::<_, Uuid>("SELECT current_revision_id FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
        };
        for (comment, saved) in [(comment_b, false), (comment_a, true)] {
            let revision = revision_of(comment).await.expect("its revision");
            let (seen, answer) = trovato_kernel::tenant_scope::scope(on_host_of(a.id), async {
                let system = common::system_context(&app.db).await;
                let items = app.state.items();
                let seen = items.load(comment).await.expect("read").is_some();
                let publish = serde_json::from_value(json!({"status": 1})).unwrap();
                let answer = items
                    .update_expecting(comment, publish, revision, &system)
                    .await;
                (seen, answer)
            })
            .await;
            assert_eq!(seen, saved, "A's host reads its own comments");
            assert_eq!(matches!(answer, Ok(Some(_))), saved, "{answer:?}");
        }
        assert_eq!(comment_status(app, comment_a).await, 1);
        assert_eq!(comment_status(app, comment_b).await, 2);
    });
}

/// One runtime holding the real `trovato_book` module, for the binary.
fn book_dispatcher() -> Arc<TapDispatcher> {
    static DISPATCHER: OnceLock<Arc<TapDispatcher>> = OnceLock::new();
    DISPATCHER
        .get_or_init(|| {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
            runtime
                .load_plugin(&plugin_dir("trovato_book"))
                .unwrap_or_else(|e| panic!("load trovato_book (build the plugins first): {e:#}"));
            let runtime = Arc::new(runtime);
            let registry = Arc::new(TapRegistry::from_plugins(&runtime));
            Arc::new(TapDispatcher::new(runtime, registry))
        })
        .clone()
}

/// The status of the book's answer to a submitted form `callback`.
async fn book_form(
    app: &TestApp,
    scope: Option<Scope>,
    callback: &str,
    book: Option<Uuid>,
    values: Value,
) -> (u16, String) {
    let mut params = serde_json::Map::new();
    if let Some(book) = book {
        params.insert("book".to_string(), json!(book.to_string()));
    }
    let request = json!({
        "callback": callback,
        "method": "POST",
        "path": "/admin/structure/books",
        "params": params,
        "query": {},
        "body": "",
        "user_id": Uuid::nil().to_string(),
        "authenticated": true,
        "csrf_token": "",
        "form_values": values,
    })
    .to_string();
    let state = RequestState::new(
        UserContext::administrator(Uuid::nil(), vec!["administer books".to_string()]),
        app.state.tap_services().clone(),
    );
    let dispatcher = book_dispatcher();
    let dispatch = dispatcher.dispatch_to_plugin("tap_page", &request, "trovato_book", state);
    let result = match scope {
        Some(scope) => tenant_scope::scope(scope, dispatch).await,
        None => dispatch.await,
    }
    .expect("trovato_book answers tap_page");
    let answer: Value = serde_json::from_str(&result.output).expect("an ApiResponse");
    (
        u16::try_from(answer["status"].as_u64().unwrap_or(0)).unwrap(),
        answer["body"].as_str().unwrap_or_default().to_string(),
    )
}

async fn book_rows(app: &TestApp, book: Uuid) -> Vec<(Uuid, Option<Uuid>, Uuid)> {
    sqlx::query_as(
        "SELECT item_id, parent_item_id, tenant_id FROM book_page WHERE book_id = $1 ORDER BY item_id",
    )
    .bind(book)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// The book's outline writes (a new book, a page placed in it) work on A's
/// host, store A, and cannot take in B's item.
#[test]
fn books_outline_write_works_on_a_site_host_and_touches_only_that_site() {
    run_test(async {
        // The book must run on its sites: the backfill test assigns it to one
        // site of its own under this lock, in any process on the database.
        NETWORK_ROWS.hold_shared().await;
        let app = host_app();
        // Another process's change reaches this one's snapshot on a cache
        // generation bump, a moment later; read what is stored now.
        trovato_kernel::plugin::site_plugins::reload(&app.db)
            .await
            .expect("reload the site plugins");
        let (a, b, author) = two_sites(app).await;
        let root = item_on(app, a.id, "bg54a book root", author).await;
        let child = item_on(app, a.id, "bg54a book page", author).await;
        let foreign = item_on(app, b.id, "bg54a page on B", author).await;
        let on_a = Some(on_host_of(a.id));

        let (status, body) = book_form(
            app,
            on_a,
            "book_create",
            None,
            json!({"item_id": root.to_string()}),
        )
        .await;
        assert_eq!(status, 303, "a book made on A's host: {body}");
        let (status, body) = book_form(
            app,
            on_a,
            "book_place",
            Some(root),
            json!({"book": root.to_string(), "item_id": child.to_string(),
                   "parent_item_id": root.to_string(), "weight": "1"}),
        )
        .await;
        assert_eq!(status, 303, "a page placed on A's host: {body}");
        assert_eq!(
            book_rows(app, root).await,
            {
                let mut rows = vec![(root, None, a.id), (child, Some(root), a.id)];
                rows.sort();
                rows
            },
            "both pages are A's"
        );

        let (status, _) = book_form(
            app,
            on_a,
            "book_place",
            Some(root),
            json!({"book": root.to_string(), "item_id": foreign.to_string(),
                   "parent_item_id": root.to_string(), "weight": "2"}),
        )
        .await;
        assert_eq!(status, 400, "B's item is no item on A's host");
        assert_eq!(book_rows(app, root).await.len(), 2);
    });
}

// ── A single site ──────────────────────────────────────────────────────

/// With no tenancy (no scope at all) every call behaves as before: nothing
/// is filtered, rows keep the network tenant, an upsert on the declared key
/// still finds its row, and raw SQL over the table runs.
#[test]
fn on_a_single_site_every_call_behaves_as_before() {
    run_test(async {
        let app = host_app();
        NETWORK_ROWS.hold().await;
        let run = run_marker(app);
        let site = Calls {
            app,
            scope: None,
            plugin: FIXTURE,
        };
        assert!(
            site.insert(
                "bg54_note",
                json!({"slug": format!("s1-{run}"), "run": run})
            )
            .await
            .code
                > 0
        );
        let up = site
            .upsert(
                "bg54_note",
                json!({"slug": format!("s1-{run}"), "run": run, "title": format!("t-{run}")}),
                json!({"target": ["slug"]}),
            )
            .await;
        assert!(up.code > 0, "an upsert on the declared key: {up:?}");
        assert_eq!(
            site.insert_many(
                "bg54_note",
                json!([{"slug": format!("s2-{run}"), "run": run}])
            )
            .await
            .code,
            1
        );
        assert_eq!(
            site.update("bg54_note", json!({"hits": 3}), json!({"run": run}))
                .await
                .code,
            2
        );
        let read = site
            .select(json!({"table": "bg54_note", "where": {"run": run}}))
            .await;
        assert_eq!(
            tenants_of(&read.body),
            vec![DEFAULT_TENANT_ID, DEFAULT_TENANT_ID]
        );
        let batch = site
            .batch(json!([{"op": "delete", "table": "bg54_note", "where": {"slug": format!("s2-{run}")}}]))
            .await;
        assert!(batch.code > 0, "{batch:?}");
        let raw = site
            .query_raw(&format!("SELECT slug FROM bg54_note WHERE run = '{run}'"))
            .await;
        assert!(raw.code > 0, "raw SQL runs off a site host: {raw:?}");
        assert_eq!(raw.body, json!([{"slug": format!("s1-{run}")}]));
        assert_eq!(site.delete("bg54_note", json!({"run": run})).await.code, 1);
        // And the kernel tables are not filtered either.
        let comments = site
            .select(json!({"table": "comment", "columns": ["id"], "limit": 1}))
            .await;
        assert!(comments.code > 0, "{comments:?}");
    });
}

/// An update may not set `tenant_id` on a site host, whatever the table.
#[test]
fn an_update_never_sets_the_site() {
    run_test(async {
        let app = host_app();
        let (a, b, _) = two_sites(app).await;
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };
        let refused = on_a
            .update(
                "comment",
                json!({"tenant_id": b.id.to_string()}),
                json!({"id": Uuid::now_v7().to_string()}),
            )
            .await;
        assert_eq!(
            refused.code,
            i64::from(ERR_PARAM_DESERIALIZE),
            "{refused:?}"
        );
    });
}

// ── The operator backfill ──────────────────────────────────────────────

/// Run `trovato <args>` against the suite's database and the in tree
/// plugins, and read the `<table>: <n> row(s)` lines it prints: `Err` with
/// its output when it exits non-zero.
async fn cli(args: &[&str]) -> Result<Vec<(String, u64)>, String> {
    trovato_test_utils::env::load_dotenv();
    let root = common::project_root();
    // A working directory of its own, never the shared temporary directory
    // (B575m), removed when the command has finished.
    let cwd = tempfile::tempdir().expect("a scratch working directory");
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .args(args)
        .env_clear()
        .current_dir(cwd.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(
            "DATABASE_URL",
            std::env::var("DATABASE_URL").expect("DATABASE_URL must be set"),
        )
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("PLUGINS_DIR", root.join("plugins"))
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        return Err(format!(
            "{}\n{stdout}{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(stdout
        .lines()
        .filter_map(|line| {
            let (table, rest) = line.split_once(": ")?;
            let rows = rest.split_whitespace().next()?.parse().ok()?;
            Some((table.to_string(), rows))
        })
        .collect())
}

async fn set_policy(app: &TestApp, policy: &str, sites: &[Uuid]) {
    set_policy_of(app, FIXTURE, policy, sites).await;
}

/// Store `plugin`'s site policy and the operator's rows enabling it on
/// `sites`, replacing any it had.
async fn set_policy_of(app: &TestApp, plugin: &str, policy: &str, sites: &[Uuid]) {
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO plugin_site_policy (plugin, policy, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (plugin) DO UPDATE SET policy = EXCLUDED.policy",
    )
    .bind(plugin)
    .bind(policy)
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("DELETE FROM plugin_tenant WHERE plugin = $1")
        .bind(plugin)
        .execute(&app.db)
        .await
        .unwrap();
    for site in sites {
        sqlx::query(
            "INSERT INTO plugin_tenant (plugin, tenant_id, enabled, set_by, updated_at) \
             VALUES ($1, $2, true, 'operator', $3)",
        )
        .bind(plugin)
        .bind(site)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
    }
}

/// `trovato plugin site-tables <plugin> --assign <site>`: moves the network's
/// rows of the declared tables onto the site, only when the plugin is
/// operator assigned to exactly that site; `--dry-run` writes nothing.
#[test]
fn the_backfill_moves_only_network_rows_onto_the_one_assigned_site() {
    run_test(async {
        let app = host_app();
        NETWORK_ROWS.hold().await;
        let (a, b, _) = two_sites(app).await;
        let run = run_marker(app);
        for sql in [
            "DELETE FROM plugin_tenant WHERE plugin = $1",
            "DELETE FROM plugin_site_policy WHERE plugin = $1",
        ] {
            sqlx::query(sql)
                .bind(FIXTURE)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM plugin_tenant WHERE plugin = $1")
                .bind(FIXTURE)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM plugin_site_policy WHERE plugin = $1")
                .bind(FIXTURE)
                .execute(&db)
                .await;
        });
        for (slug, tenant) in [
            ("net-1", DEFAULT_TENANT_ID),
            ("net-2", DEFAULT_TENANT_ID),
            ("own", a.id),
            ("other", b.id),
        ] {
            sqlx::query("INSERT INTO bg54_note (slug, run, tenant_id) VALUES ($1, $2, $3)")
                .bind(format!("{slug}-{run}"))
                .bind(&run)
                .bind(tenant)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let network_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM bg54_note WHERE tenant_id = $1")
                .bind(DEFAULT_TENANT_ID)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let network_coded: i64 =
            sqlx::query_scalar("SELECT count(*) FROM bg54_coded WHERE tenant_id = $1")
                .bind(DEFAULT_TENANT_ID)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let assign = |dry_run: bool| {
            let site = a.machine_name.clone();
            async move {
                let mut args = vec!["plugin", "site-tables", FIXTURE, "--assign", site.as_str()];
                if dry_run {
                    args.push("--dry-run");
                }
                cli(&args).await
            }
        };
        let before = notes(app, &run).await;

        // Refused: the plugin is offered to every site (no policy row).
        assert!(assign(false).await.is_err(), "a required plugin is refused");
        // Refused: operator assigned, but to A and B.
        set_policy(app, "operator_assigned", &[a.id, b.id]).await;
        assert!(assign(false).await.is_err(), "two sites is not exactly A");
        // Refused: offered to sites to choose.
        set_policy(app, "site_choice", &[a.id]).await;
        assert!(
            assign(false).await.is_err(),
            "a site's choice is not the operator's"
        );
        // Refused: operator assigned, but A's only row is one a member set,
        // which runs nothing under that policy.
        set_policy(app, "operator_assigned", &[]).await;
        sqlx::query(
            "INSERT INTO plugin_tenant (plugin, tenant_id, enabled, set_by, updated_at) \
             VALUES ($1, $2, true, 'site', 0)",
        )
        .bind(FIXTURE)
        .bind(a.id)
        .execute(&app.db)
        .await
        .unwrap();
        assert!(
            assign(false).await.is_err(),
            "a member's row is not the operator's assignment"
        );
        assert_eq!(notes(app, &run).await, before, "a refusal writes nothing");

        set_policy(app, "operator_assigned", &[a.id]).await;
        let counted = assign(true).await.expect("a dry run");
        assert_eq!(
            counted,
            vec![
                (
                    "bg54_note".to_string(),
                    u64::try_from(network_rows).unwrap()
                ),
                (
                    "bg54_coded".to_string(),
                    u64::try_from(network_coded).unwrap()
                ),
            ]
        );
        assert_eq!(notes(app, &run).await, before, "a dry run writes nothing");

        let moved = assign(false).await.expect("the backfill");
        assert_eq!(moved, counted, "it moved what the dry run counted");
        let after: Vec<(String, Uuid)> = notes(app, &run)
            .await
            .into_iter()
            .map(|(slug, _, tenant)| (slug.split('-').next().unwrap().to_string(), tenant))
            .collect();
        let mut expected = vec![
            ("net".to_string(), a.id),
            ("net".to_string(), a.id),
            ("other".to_string(), b.id),
            ("own".to_string(), a.id),
        ];
        expected.sort();
        let mut after = after;
        after.sort();
        assert_eq!(
            after, expected,
            "the network's rows are A's now; B's is B's"
        );
    });
}

// ── Tables stamped with their item's site ─────────────────────────────

/// A `book_page` row takes its item's site from its trigger, so on A's host
/// a structured write naming B's item (or no item) would put a row on B: it
/// is refused, whichever call makes it, and one naming A's item is A's.
#[test]
fn a_structured_write_naming_another_sites_item_is_refused_on_a_site_host() {
    run_test(async {
        let app = host_app();
        let (a, b, author) = two_sites(app).await;
        let title = format!("bg54a page {}", Uuid::now_v7().simple());
        let item_a = item_on(app, a.id, &title, author).await;
        let item_b = item_on(app, b.id, &title, author).await;
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: "trovato_book",
        };
        let page = |item: Uuid| json!({"item_id": item.to_string(), "book_id": item.to_string(), "weight": 0});
        let pages_of = |item: Uuid| async move {
            let rows: Vec<Uuid> =
                sqlx::query_scalar("SELECT tenant_id FROM book_page WHERE item_id = $1")
                    .bind(item)
                    .fetch_all(&app.db)
                    .await
                    .unwrap();
            rows
        };

        let theirs = on_a.insert("book_page", page(item_b)).await;
        assert_eq!(theirs.code, i64::from(ERR_ITEM_ACCESS_DENIED), "{theirs:?}");
        let none = on_a
            .insert(
                "book_page",
                json!({"book_id": item_a.to_string(), "weight": 0}),
            )
            .await;
        assert_eq!(none.code, i64::from(ERR_ITEM_ACCESS_DENIED), "{none:?}");
        let upserted = on_a
            .upsert("book_page", page(item_b), json!({"target": ["item_id"]}))
            .await;
        assert_eq!(
            upserted.code,
            i64::from(ERR_ITEM_ACCESS_DENIED),
            "{upserted:?}"
        );
        let many = on_a
            .insert_many("book_page", json!([page(item_a), page(item_b)]))
            .await;
        assert_eq!(many.code, i64::from(ERR_ITEM_ACCESS_DENIED), "{many:?}");
        let batch = on_a
            .batch(json!([{"op": "insert", "table": "book_page", "data": page(item_b)}]))
            .await;
        assert_eq!(batch.code, i64::from(ERR_ITEM_ACCESS_DENIED), "{batch:?}");
        assert!(pages_of(item_b).await.is_empty(), "nothing landed on B");
        assert!(pages_of(item_a).await.is_empty(), "nor half a batch on A");

        let ours = on_a.insert("book_page", page(item_a)).await;
        assert!(ours.code > 0, "A's own item's page: {ours:?}");
        assert_eq!(pages_of(item_a).await, vec![a.id]);

        // Moving A's page onto B's item would move it to B.
        let moved = on_a
            .update(
                "book_page",
                json!({"item_id": item_b.to_string()}),
                json!({"item_id": item_a.to_string()}),
            )
            .await;
        assert_eq!(moved.code, i64::from(ERR_ITEM_ACCESS_DENIED), "{moved:?}");
        let weighed = on_a
            .update(
                "book_page",
                json!({"weight": 3}),
                json!({"item_id": item_a.to_string()}),
            )
            .await;
        assert_eq!(
            weighed.code, 1,
            "an update that keeps its item: {weighed:?}"
        );
        assert_eq!(pages_of(item_a).await, vec![a.id]);
        assert!(pages_of(item_b).await.is_empty());
    });
}

// ── Gathers over a declared table ─────────────────────────────────────

/// A plugin's `query.run` over its declared table lists the request's
/// site's rows on a site's host, and every row off it, as before.
#[test]
fn a_query_over_a_declared_table_lists_only_the_sites_rows_on_its_host() {
    run_test(async {
        let app = host_app();
        // The backfill moves the network's rows; this one is counted below.
        NETWORK_ROWS.hold().await;
        let (a, b, _) = two_sites(app).await;
        let run = run_marker(app);
        for (slug, tenant) in [("net", DEFAULT_TENANT_ID), ("a", a.id), ("b", b.id)] {
            sqlx::query("INSERT INTO bg54_note (slug, run, tenant_id) VALUES ($1, $2, $3)")
                .bind(format!("{slug}-{run}"))
                .bind(&run)
                .bind(tenant)
                .execute(&app.db)
                .await
                .unwrap();
        }
        let definition = json!({
            "base_table": "bg54_note",
            "stage_aware": false,
            "fields": [{"field_name": "slug"}],
            "filters": [{"field": "run", "operator": "equals", "value": run}],
            "sorts": [{"field": "slug", "direction": "asc"}],
        });
        let slugs = |answer: &Answer| -> Vec<String> {
            assert!(answer.code > 0, "query.run: {answer:?}");
            let mut slugs: Vec<String> = answer.body["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|row| row["slug"].as_str().expect("slug").to_string())
                .collect();
            slugs.sort();
            slugs
        };
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };
        assert_eq!(
            slugs(&on_a.query_run(definition.clone()).await),
            vec![format!("a-{run}")]
        );
        let single_site = Calls {
            app,
            scope: None,
            plugin: FIXTURE,
        };
        assert_eq!(
            slugs(&single_site.query_run(definition).await),
            vec![format!("a-{run}"), format!("b-{run}"), format!("net-{run}")]
        );
    });
}

// ── Unique keys with INCLUDE columns ───────────────────────────────────

/// A key widened on its key column alone holds one row per site, and a
/// structured upsert on that column finds it, the INCLUDE column aside.
#[test]
fn a_widened_key_with_an_include_column_is_one_per_site_and_found_by_upsert() {
    run_test(async {
        let app = host_app();
        let (a, b, _) = two_sites(app).await;
        let run = run_marker(app);
        let code = format!("code-{run}");
        for site in [a.id, b.id] {
            let on = Calls {
                app,
                scope: Some(on_host_of(site)),
                plugin: FIXTURE,
            };
            let made = on
                .insert("bg54_coded", json!({"run": run, "code": code}))
                .await;
            assert!(made.code > 0, "one code on each site: {made:?}");
        }
        let on_a = Calls {
            app,
            scope: Some(on_host_of(a.id)),
            plugin: FIXTURE,
        };
        let upserted = on_a
            .upsert(
                "bg54_coded",
                json!({"run": run, "code": code, "hits": 5}),
                json!({"target": ["code"], "update": ["hits"]}),
            )
            .await;
        assert!(upserted.code > 0, "upsert on code: {upserted:?}");
        let hits: Vec<(Uuid, i64)> =
            sqlx::query_as("SELECT tenant_id, hits FROM bg54_coded WHERE code = $1 ORDER BY hits")
                .bind(&code)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(hits, vec![(b.id, 0), (a.id, 5)], "A's row only");
    });
}

/// A unique index that only INCLUDEs `tenant_id` is still global, so the
/// kernel widens it on its key columns.
#[test]
fn a_unique_key_that_only_includes_tenant_id_is_widened() {
    run_test(async {
        let app = host_app();
        let table = format!("bg54_inc_{}", &Uuid::now_v7().simple().to_string()[24..]);
        let dir = std::env::temp_dir().join(&table);
        std::fs::create_dir_all(&dir).unwrap();
        let migration = format!(
            "CREATE TABLE {table} (id UUID PRIMARY KEY DEFAULT gen_random_uuid(), slug TEXT, \
             tenant_id UUID NOT NULL DEFAULT '{DEFAULT_TENANT_ID}');\n\
             CREATE UNIQUE INDEX {table}_slug_uq ON {table} (slug) INCLUDE (tenant_id);\n"
        );
        std::fs::write(dir.join("001.sql"), &migration).unwrap();
        let (db, dropped, scratch) = (app.db.clone(), table.clone(), dir.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "DROP TABLE IF EXISTS {dropped}"
            )))
            .execute(&db)
            .await;
            let _ = std::fs::remove_dir_all(scratch);
        });
        sqlx::raw_sql(sqlx::AssertSqlSafe(migration.clone()))
            .execute(&app.db)
            .await
            .unwrap();
        let info = PluginInfo::parse_str(
            &format!(
                "name = \"bg54_probe\"\ndescription = \"d\"\nversion = \"1.0.0\"\n\n\
                 [migrations]\nfiles = [\"001.sql\"]\n\n\
                 [capabilities]\nhost_interfaces = [\"db\"]\n\
                 db_tables = [\"{table}\"]\nsite_tables = [\"{table}\"]\n"
            ),
            &dir.join("bg54_probe.info.toml"),
        )
        .expect("probe manifest");
        let mut conn = app.db.acquire().await.unwrap();
        let changed = trovato_kernel::plugin::site_tables::make_per_site(
            &mut conn,
            "bg54_probe",
            &info,
            &dir,
        )
        .await
        .expect("make per site");
        assert!(changed, "the key was widened");
        let def: String = sqlx::query_scalar("SELECT pg_get_indexdef($1::regclass)")
            .bind(format!("{table}_slug_uq"))
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(
            def.contains("(tenant_id, slug) INCLUDE (tenant_id)"),
            "the key leads with tenant_id: {def}"
        );
    });
}

// ── The backfill and trigger stamped tables ───────────────────────────

/// A book page takes its item's site: the backfill cannot move a page of a
/// network item onto a site, and does not count it as moved.
#[test]
fn the_backfill_counts_only_rows_that_land_on_the_site() {
    run_test(async {
        let app = host_app();
        NETWORK_ROWS.hold().await;
        let (a, _, author) = two_sites(app).await;
        let title = format!("bg54a network page {}", Uuid::now_v7().simple());
        let item = item_on(app, DEFAULT_TENANT_ID, &title, author).await;
        sqlx::query(
            "INSERT INTO book_page (item_id, book_id, parent_item_id, weight) \
             VALUES ($1, $1, NULL, 0)",
        )
        .bind(item)
        .execute(&app.db)
        .await
        .unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM plugin_tenant WHERE plugin = 'trovato_book'",
                "DELETE FROM plugin_site_policy WHERE plugin = 'trovato_book'",
            ] {
                let _ = sqlx::query(sql).execute(&db).await;
            }
        });
        set_policy_of(app, "trovato_book", "operator_assigned", &[a.id]).await;
        for dry_run in [true, false] {
            let mut args = vec![
                "plugin",
                "site-tables",
                "trovato_book",
                "--assign",
                a.machine_name.as_str(),
            ];
            if dry_run {
                args.push("--dry-run");
            }
            let counted = cli(&args).await.expect("the backfill runs");
            assert_eq!(
                counted,
                vec![("book_page".to_string(), 0)],
                "a page of a network item stays the network's (dry run: {dry_run})"
            );
        }
        let tenant: Uuid = sqlx::query_scalar("SELECT tenant_id FROM book_page WHERE item_id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(tenant, DEFAULT_TENANT_ID);
    });
}
