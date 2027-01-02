#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A gather over a lightweight record type returns only what the record type
//! declares.
//!
//! The reference plugin's `leak_record` maps `shown` (a column), `note` and
//! `guarded` (keys of the `fields` document) and `deep` (`fields.nest.inner`)
//! over `record_leak`. The table also holds `secret_column`, and the document
//! holds `secret_key` at its top level and inside `nest`, which the record type
//! does not declare. The plugin denies `guarded` to a viewer without
//! "view secret_notes". A page used to be `row_to_json` of whatever the query
//! selected, and field access only ever removed a *declared* field the viewer
//! was denied, so a gather with an empty `fields` list returned every column of
//! the table: the plugin's private state, through the execute API, to anyone
//! allowed to run the gather.
//!
//! The gathers that run (an empty `fields` list, the declared field listed, a
//! stored gather naming undeclared fields, an alias naming the record's table,
//! a denied field under a long label) go through the gather service as an
//! anonymous visitor, a signed in user and an administrator, and most also
//! through `/api/v1/query/{id}/execute`; none may return the undeclared column,
//! key or value. The rest check that saving and importing refuse a gather
//! naming an undeclared field.
//!
//! `trovato_record_ref` is `default_enabled = false` and `AppState` loads only
//! enabled plugins, so this file installs it and builds its own `TestApp`, as
//! `admin_record_view_test` does, and disables it again on the way out.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/trovato_record_ref/`.

mod common;

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup};
use trovato_kernel::gather::{GatherQuery, QueryContext, QueryDefinition, QueryDisplay};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PLUGIN: &str = "trovato_record_ref";
const RECORD_TYPE: &str = "leak_record";
/// The undeclared column, and the value every undeclared datum carries.
const SECRET_COLUMN: &str = "secret_column";
const SECRET_KEY: &str = "secret_key";
const LEAK: &str = "leak";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("record projection fixture app init thread panicked")
    })
}

/// The reference plugin's `plugin_status` row and its `record_leak` table: a
/// build installs the plugin and then loads it, and each test switches it off
/// after, so a build (and the table's creation) holds this alone and a
/// switch-off holds it shared, in both copies of this target.
static PLUGIN_STATUS: common::SiteLock = common::SiteLock::new("plugin:trovato_record_ref");

async fn build_app() -> TestApp {
    PLUGIN_STATUS.hold_while(build_app_in_turn()).await
}

async fn build_app_in_turn() -> TestApp {
    trovato_test_utils::env::load_dotenv();

    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    pool.close().await;

    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

/// Leave the fixture disabled so it does not load in other test binaries.
fn disable_plugin_on_exit(app: &'static TestApp) {
    defer_cleanup(move || async move {
        PLUGIN_STATUS
            .hold_shared_while(async {
                sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
                    .bind(PLUGIN)
                    .execute(&app.db)
                    .await
                    .ok();
            })
            .await;
    });
}

/// Create `record_leak` from the fixture's own migration and seed one row whose
/// undeclared column and undeclared document key both hold [`LEAK`]. The row
/// is deleted when the test ends.
async fn seed(app: &'static TestApp) -> Uuid {
    let sql = std::fs::read_to_string(
        common::project_root()
            .join("plugins")
            .join(PLUGIN)
            .join("migrations/003_create_leak_record.sql"),
    )
    .expect("read the record_leak migration");
    PLUGIN_STATUS
        .hold_while(async {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&app.db)
                .await
                .expect("create record_leak");
        })
        .await;

    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO record_leak (id, title, shown, secret_column, fields, created, changed) \
         VALUES ($1, 'Projection Row', 'visible', $2, \
                 jsonb_build_object('note', 'noted', 'guarded', 'guarded-value', \
                     'nest', jsonb_build_object('inner', 'deep-value', $3::text, $2::text), \
                     $3::text, $2::text), \
                 1700000000, 1700000000)",
    )
    .bind(id)
    .bind(LEAK)
    .bind(SECRET_KEY)
    .execute(&app.db)
    .await
    .expect("seed record_leak");
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM record_leak WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await;
    });
    id
}

/// Register a gather over `leak_record` whose `fields` list is `fields`, and
/// remove it when the test ends.
async fn register(app: &'static TestApp, prefix: &str, fields: serde_json::Value) -> GatherQuery {
    let query_id = format!("{prefix}_{}", Uuid::now_v7().simple());
    let query: GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": "Record projection",
        "definition": {
            "base_table": "item",
            "record_type": RECORD_TYPE,
            "fields": fields,
        },
        "display": { "format": "table", "items_per_page": 50 },
        "plugin": "core"
    }))
    .expect("a record gather deserializes");
    app.state
        .gather()
        .register_query(query.clone())
        .await
        .expect("register the record gather");
    let id = query.query_id.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
            .bind(&id)
            .execute(&app.db)
            .await;
    });
    query
}

/// Run `definition` through the gather service as `viewer`.
async fn service_rows(
    app: &TestApp,
    definition: &QueryDefinition,
    viewer: UserContext,
) -> Vec<serde_json::Value> {
    let context = QueryContext {
        viewer: Some(viewer),
        ..Default::default()
    };
    app.state
        .gather()
        .execute_definition_with_stages(
            definition,
            &QueryDisplay::default(),
            1,
            HashMap::new(),
            &[],
            &context,
        )
        .await
        .expect("record gather runs")
        .items
}

/// `GET /api/v1/query/{id}/execute` with `cookies` (empty for anonymous).
async fn execute(app: &TestApp, query_id: &str, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get(format!("/api/v1/query/{query_id}/execute"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
        .await
        .expect("read body");
    let body = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(status, StatusCode::OK, "execute {query_id}: {body}");
    body
}

/// Neither the undeclared column, the undeclared document key, nor the value
/// they hold appears in `text`.
fn assert_no_leak(text: &str, what: &str) {
    for needle in [SECRET_COLUMN, SECRET_KEY, &format!("\"{LEAK}\"")] {
        assert!(
            !text.contains(needle),
            "{what} returned undeclared data ({needle}): {text}"
        );
    }
}

/// The row `id` among `rows`, which must be there.
fn row<'a>(rows: &'a [serde_json::Value], id: Uuid, what: &str) -> &'a serde_json::Value {
    rows.iter()
        .find(|r| r.get("id").and_then(|v| v.as_str()) == Some(id.to_string().as_str()))
        .unwrap_or_else(|| panic!("{what} lost the seeded row: {rows:?}"))
}

/// A signed in user's session cookies, for an account named for `prefix` and
/// this call alone (the other copy of this target signs in under the same
/// prefix), removed when the test ends.
async fn signed_in(app: &'static TestApp, prefix: &str) -> String {
    let name = common::username(prefix);
    let name = name.as_str();
    let cookies = app
        .create_and_login_user(
            name,
            "correct-horse-battery-staple",
            &format!("{name}@test.local"),
        )
        .await;
    let name = name.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE LOWER(name) = LOWER($1)")
            .bind(&name)
            .execute(&app.db)
            .await;
    });
    cookies
}

fn viewers() -> Vec<(&'static str, UserContext)> {
    vec![
        ("anonymous", UserContext::anonymous()),
        (
            "signed in",
            UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]),
        ),
        (
            "administrator",
            UserContext::administrator(Uuid::now_v7(), vec!["administer site".to_string()]),
        ),
    ]
}

/// **The leak, closed.** A gather with an empty `fields` list returns every
/// declared field and nothing else: not the undeclared column, not the
/// undeclared key of the declared document column.
#[test]
fn an_empty_fields_record_gather_returns_only_declared_fields() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let id = seed(app).await;
        let query = register(app, "recproj_empty", serde_json::json!([])).await;

        for (who, viewer) in viewers() {
            let rows = service_rows(app, &query.definition, viewer).await;
            let text = serde_json::to_string(&rows).unwrap();
            assert_no_leak(&text, &format!("the gather service ({who}, empty fields)"));
            let row = row(&rows, id, who);
            assert_eq!(row.get("shown").and_then(|v| v.as_str()), Some("visible"));
            assert_eq!(
                row.pointer("/fields/note").and_then(|v| v.as_str()),
                Some("noted"),
                "the declared document key stays: {row}"
            );
            assert_eq!(
                row.pointer("/fields/nest/inner").and_then(|v| v.as_str()),
                Some("deep-value"),
                "the declared nested path stays, its undeclared sibling goes: {row}"
            );
            assert_eq!(
                row.get("title").and_then(|v| v.as_str()),
                Some("Projection Row")
            );
            let guarded = row.pointer("/fields/guarded").and_then(|v| v.as_str());
            if who == "administrator" {
                assert_eq!(guarded, Some("guarded-value"), "{row}");
            } else {
                assert_eq!(guarded, None, "a denied field is removed: {row}");
            }
        }

        let body = execute(app, &query.query_id, "").await;
        assert_no_leak(&body, "the execute API (anonymous, empty fields)");
        assert!(body.contains("visible"), "anonymous gets the row: {body}");

        let cookies = signed_in(app, "recproj_empty_user").await;
        let body = execute(app, &query.query_id, &cookies).await;
        assert_no_leak(&body, "the execute API (signed in, empty fields)");
        assert!(body.contains("visible"), "the user gets the row: {body}");
    });
}

/// A gather listing the declared field returns that field and nothing
/// undeclared.
#[test]
fn a_record_gather_listing_the_declared_field_returns_nothing_undeclared() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let id = seed(app).await;
        let query = register(
            app,
            "recproj_listed",
            serde_json::json!([{ "field_name": "id" }, { "field_name": "shown" }]),
        )
        .await;

        for (who, viewer) in viewers() {
            let rows = service_rows(app, &query.definition, viewer).await;
            let text = serde_json::to_string(&rows).unwrap();
            assert_no_leak(&text, &format!("the gather service ({who}, listed)"));
            let row = row(&rows, id, who);
            assert_eq!(row.get("shown").and_then(|v| v.as_str()), Some("visible"));
        }

        let body = execute(app, &query.query_id, "").await;
        assert_no_leak(&body, "the execute API (anonymous, listed)");
        assert!(body.contains("visible"), "anonymous gets the row: {body}");

        let cookies = signed_in(app, "recproj_listed_user").await;
        let body = execute(app, &query.query_id, &cookies).await;
        assert_no_leak(&body, "the execute API (signed in, listed)");
        assert!(body.contains("visible"), "the user gets the row: {body}");
    });
}

/// Saving a gather whose `fields` names something the record type does not
/// declare is refused, naming the field and the record type, and nothing is
/// stored.
#[test]
fn saving_a_record_gather_naming_an_undeclared_field_is_refused() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let query_id = format!("recproj_refused_{}", Uuid::now_v7().simple());
        let query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": query_id,
            "label": "Record projection",
            "definition": {
                "base_table": "item",
                "record_type": RECORD_TYPE,
                "fields": [{ "field_name": "shown" }, { "field_name": SECRET_COLUMN }],
            },
            "display": { "format": "table", "items_per_page": 50 },
            "plugin": "core"
        }))
        .unwrap();
        let id = query_id.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
                .bind(&id)
                .execute(&app.db)
                .await;
        });

        let error = app
            .state
            .gather()
            .register_query(query)
            .await
            .expect_err("an undeclared field is refused at save");
        let message = format!("{error:#}");
        assert!(
            message.contains(SECRET_COLUMN) && message.contains(RECORD_TYPE),
            "the error names the field and the record type: {message}"
        );
        let stored: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM site_gather_query WHERE query_id = $1")
                .bind(&query_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(stored, 0, "a refused gather is not stored");
    });
}

/// Importing such a gather is refused the same way: the import storage reads
/// the record type from the manifests on disk.
#[test]
fn importing_a_record_gather_naming_an_undeclared_field_is_refused() {
    use trovato_kernel::config_storage::{
        ConfigEntity, ConfigStorage, DirectConfigStorage, PluginConfigSet,
    };

    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let query_id = format!("recproj_import_{}", Uuid::now_v7().simple());
        let query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": query_id,
            "label": "Record projection",
            "definition": {
                "base_table": "item",
                "record_type": RECORD_TYPE,
                "fields": [{ "field_name": SECRET_COLUMN }],
            },
            "display": { "format": "table", "items_per_page": 50 },
            "plugin": "core"
        }))
        .unwrap();
        let id = query_id.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
                .bind(&id)
                .execute(&app.db)
                .await;
        });

        let storage = DirectConfigStorage::new(app.db.clone()).with_plugins(
            PluginConfigSet::discover(&[common::project_root().join("plugins")]).await,
        );

        // `trovato config import` refuses it while validating, before any
        // write, so a dry run already reports it.
        let dir = std::env::temp_dir().join(format!("{query_id}_config"));
        std::fs::create_dir_all(&dir).unwrap();
        let cleanup_dir = dir.clone();
        defer_cleanup(move || async move {
            let _ = std::fs::remove_dir_all(&cleanup_dir);
        });
        std::fs::write(
            dir.join(format!("gather_query.{query_id}.yml")),
            serde_yml::to_string(&query).unwrap(),
        )
        .unwrap();
        let error =
            trovato_kernel::config_storage::yaml::import_config(&storage, &app.db, &dir, true)
                .await
                .expect_err("an undeclared field is refused by an import dry run");
        let message = format!("{error:#}");
        assert!(
            message.contains(SECRET_COLUMN) && message.contains(RECORD_TYPE),
            "the import error names the field and the record type: {message}"
        );

        // And the storage refuses it on its own, for a caller that saves
        // without the import's validation pass.
        let error = storage
            .save(&ConfigEntity::GatherQuery(Box::new(query)))
            .await
            .expect_err("an undeclared field is refused at import");
        let message = format!("{error:#}");
        assert!(
            message.contains(SECRET_COLUMN) && message.contains(RECORD_TYPE),
            "the error names the field and the record type: {message}"
        );
    });
}

/// A `table_alias` that names no relationship reads the base table, so it is
/// held to the declaration like a field without one: naming the record's own
/// table does not reach an undeclared column, at save or when a stored gather
/// carrying it runs.
#[test]
fn a_table_alias_naming_the_record_table_does_not_reach_an_undeclared_column() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let id = seed(app).await;
        let fields = serde_json::json!([
            { "field_name": "id" },
            { "field_name": "shown" },
            { "field_name": SECRET_COLUMN, "table_alias": "record_leak" },
            { "field_name": format!("fields.{SECRET_KEY}"), "table_alias": "record_leak" }
        ]);

        let query_id = format!("recproj_alias_{}", Uuid::now_v7().simple());
        let stored = query_id.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                .bind(&stored)
                .execute(&app.db)
                .await;
        });
        let query: GatherQuery = serde_json::from_value(serde_json::json!({
            "query_id": query_id,
            "label": "Record projection",
            "definition": { "base_table": "item", "record_type": RECORD_TYPE, "fields": fields },
            "display": { "format": "table", "items_per_page": 50 },
            "plugin": "core"
        }))
        .unwrap();
        let error = app
            .state
            .gather()
            .register_query(query.clone())
            .await
            .expect_err("an aliased undeclared field is refused at save");
        assert!(
            format!("{error:#}").contains(SECRET_COLUMN),
            "the error names the field: {error:#}"
        );

        // Stored anyway, as an older kernel would have let it be.
        sqlx::query(
            "INSERT INTO gather_query \
             (query_id, label, description, definition, display, plugin, created, changed) \
             VALUES ($1, 'Record projection', NULL, $2, $3, 'core', 0, 0)",
        )
        .bind(&query_id)
        .bind(serde_json::to_value(&query.definition).unwrap())
        .bind(serde_json::json!({ "format": "table", "items_per_page": 50 }))
        .execute(&app.db)
        .await
        .expect("store the aliased gather");
        app.state.gather().load_queries().await.unwrap();

        for (who, viewer) in viewers() {
            let rows = service_rows(app, &query.definition, viewer).await;
            let text = serde_json::to_string(&rows).unwrap();
            assert_no_leak(&text, &format!("the gather service ({who}, aliased)"));
            let row = row(&rows, id, who);
            assert_eq!(row.get("shown").and_then(|v| v.as_str()), Some("visible"));
        }
        let body = execute(app, &query_id, "").await;
        assert_no_leak(&body, "the execute API (anonymous, aliased)");
        assert!(body.contains("visible"), "anonymous gets the row: {body}");
    });
}

/// A gather stored before the rule, naming an undeclared field, still runs:
/// the field is dropped, and the declared one it also lists is returned.
#[test]
fn a_stored_record_gather_naming_an_undeclared_field_runs_without_it() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let id = seed(app).await;
        let query_id = format!("recproj_stored_{}", Uuid::now_v7().simple());
        // Written straight to the table, as a plugin migration or an older
        // kernel would have stored it.
        sqlx::query(
            "INSERT INTO gather_query \
             (query_id, label, description, definition, display, plugin, created, changed) \
             VALUES ($1, 'Record projection', NULL, $2, $3, 'core', 0, 0)",
        )
        .bind(&query_id)
        .bind(serde_json::json!({
            "base_table": "item",
            "record_type": RECORD_TYPE,
            "fields": [
                { "field_name": "id" },
                { "field_name": "shown" },
                { "field_name": SECRET_COLUMN }
            ],
        }))
        .bind(serde_json::json!({ "format": "table", "items_per_page": 50 }))
        .execute(&app.db)
        .await
        .expect("store a gather naming an undeclared field");
        let stored = query_id.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                .bind(&stored)
                .execute(&app.db)
                .await;
        });
        app.state
            .gather()
            .load_queries()
            .await
            .expect("a stored gather naming an undeclared field still loads");
        let query = app
            .state
            .gather()
            .get_query(&query_id)
            .expect("the stored gather is loaded");

        for (who, viewer) in viewers() {
            let rows = service_rows(app, &query.definition, viewer).await;
            let text = serde_json::to_string(&rows).unwrap();
            assert_no_leak(&text, &format!("the gather service ({who}, stored)"));
            let row = row(&rows, id, who);
            assert_eq!(row.get("shown").and_then(|v| v.as_str()), Some("visible"));
        }

        let body = execute(app, &query_id, "").await;
        assert_no_leak(&body, "the execute API (anonymous, stored)");
        assert!(body.contains("visible"), "anonymous gets the row: {body}");
    });
}

/// A listed `fields.` path is returned under its label, which PostgreSQL cuts
/// to 63 bytes; a denied one is removed under that cut key, not left behind
/// because the full label was looked for.
#[test]
fn a_denied_field_listed_under_a_long_label_is_removed() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let id = seed(app).await;
        let label = "g".repeat(70);
        let query = register(
            app,
            "recproj_label",
            serde_json::json!([
                { "field_name": "id" },
                { "field_name": "guarded", "label": label }
            ]),
        )
        .await;

        for (who, viewer) in viewers() {
            let rows = service_rows(app, &query.definition, viewer).await;
            let row = row(&rows, id, who);
            let text = row.to_string();
            if who == "administrator" {
                assert_eq!(
                    row.get(&label[..63]).and_then(|v| v.as_str()),
                    Some("guarded-value"),
                    "the value comes back under the cut label: {row}"
                );
            } else {
                assert!(
                    !text.contains("guarded-value"),
                    "a denied field is removed ({who}): {row}"
                );
            }
        }
        let body = execute(app, &query.query_id, "").await;
        assert!(
            !body.contains("guarded-value"),
            "the execute API (anonymous) returned a denied field: {body}"
        );
    });
}

/// A stored gather that listed only undeclared fields does not widen to every
/// declared field once they are dropped: its rows carry the record id alone.
#[test]
fn a_stored_record_gather_listing_only_undeclared_fields_returns_the_id_only() {
    common::run_test(async {
        let app = app();
        disable_plugin_on_exit(app);
        let id = seed(app).await;
        let query_id = format!("recproj_only_{}", Uuid::now_v7().simple());
        sqlx::query(
            "INSERT INTO gather_query \
             (query_id, label, description, definition, display, plugin, created, changed) \
             VALUES ($1, 'Record projection', NULL, $2, $3, 'core', 0, 0)",
        )
        .bind(&query_id)
        .bind(serde_json::json!({
            "base_table": "item",
            "record_type": RECORD_TYPE,
            "fields": [{ "field_name": SECRET_COLUMN }],
        }))
        .bind(serde_json::json!({ "format": "table", "items_per_page": 50 }))
        .execute(&app.db)
        .await
        .expect("store a gather naming only an undeclared field");
        let stored = query_id.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
                .bind(&stored)
                .execute(&app.db)
                .await;
        });
        app.state.gather().load_queries().await.unwrap();
        let query = app.state.gather().get_query(&query_id).unwrap();

        for (who, viewer) in viewers() {
            let rows = service_rows(app, &query.definition, viewer).await;
            let row = row(&rows, id, who);
            let keys: Vec<&String> = row.as_object().unwrap().keys().collect();
            assert_eq!(keys, vec!["id"], "only the id ({who}): {row}");
        }
    });
}
