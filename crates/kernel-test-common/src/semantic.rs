//! The `trovato_semantic` plugin, loaded for a test that needs to rank items.
//!
//! The similarity query lives in the plugin (it owns the embedding tables), so
//! a test that seeds embeddings and wants the ranked ids asks the plugin the
//! way the kernel does: a `tap_ranked_candidates` dispatch to that one plugin.
//! Build it first with `./scripts/ci-build-plugins.sh`.

use std::sync::Arc;

use sqlx::PgPool;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{
    DispatchOutcome, RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext,
};
use uuid::Uuid;

/// The plugin's machine name, which is also its provider name.
pub const PLUGIN: &str = "trovato_semantic";

/// A dispatcher over a runtime that loaded only the semantic plugin.
pub fn dispatcher() -> Arc<TapDispatcher> {
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&super::project_root().join("plugins").join(PLUGIN))
        .unwrap_or_else(|e| {
            panic!("load '{PLUGIN}': {e:#}\nbuild it first: ./scripts/ci-build-plugins.sh")
        });
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    Arc::new(TapDispatcher::new(runtime, registry))
}

/// The services a dispatch over `dispatcher` is made with.
pub fn services(db: &PgPool, dispatcher: &Arc<TapDispatcher>) -> RequestServices {
    RequestServices::for_background(db.clone(), None, None, reqwest::Client::new())
        .with_plugin_runtime(Arc::clone(dispatcher.runtime()))
}

/// The plugin's answer, as the item ids nearest `vector` among `model`'s
/// embeddings, best first, in whatever tenant scope the caller is inside.
///
/// # Panics
///
/// When the plugin's tap fails or answers something that is not ids.
pub async fn candidates(
    db: &PgPool,
    vector: &[f32],
    model: &str,
    limit: u32,
    network_wide: bool,
) -> Vec<Uuid> {
    let dispatcher = dispatcher();
    let request = serde_json::json!({
        "v": 1,
        "provider": PLUGIN,
        "vector": vector,
        "model": model,
        "limit": limit,
        "network_wide": network_wide,
    });
    let state = RequestState::new(UserContext::system_unloaded(), services(db, &dispatcher));
    let outcome = dispatcher
        .dispatch_to_plugin_outcome("tap_ranked_candidates", &request.to_string(), PLUGIN, state)
        .await;
    let DispatchOutcome::Ok(result) = outcome else {
        panic!("tap_ranked_candidates failed: {outcome:?}");
    };
    let answer: serde_json::Value = serde_json::from_str(&result.output).expect("JSON answer");
    answer["ids"]
        .as_array()
        .expect("an ids array")
        .iter()
        .map(|id| Uuid::parse_str(id.as_str().expect("an id string")).expect("a uuid"))
        .collect()
}

static APP: std::sync::OnceLock<super::TestApp> = std::sync::OnceLock::new();

/// The plugin's `plugin_status` row as the fixture found it: status, version,
/// installed and updated times, or `None` when there was none.
static PREVIOUS_ROW: std::sync::OnceLock<Option<(i16, String, i64, i64)>> =
    std::sync::OnceLock::new();

/// The plugin's `plugin_status` row, held across processes. Two processes of
/// one binary on one database (the flake gate's two lanes) each install the
/// plugin, build an app from the enabled plugins and put the row back after
/// every test: a restore in one process landing between the other's install
/// and its app loading the plugins left that app without the provider.
/// Reading and installing the row and building the app take one turn of this
/// lock, and every restore takes another.
static PLUGIN_ROW: super::SiteLock = super::SiteLock::new("plugin_status:trovato_semantic");

/// Put the plugin's `plugin_status` row back as [`app`] found it (removed when
/// there was none), so the shared database does not keep the plugin enabled.
/// [`app`] registers this with `defer_cleanup` for the calling test.
pub async fn restore_plugin_row(db: &PgPool) {
    let Some(previous) = PREVIOUS_ROW.get() else {
        return;
    };
    PLUGIN_ROW.hold_while(restore_row(db, previous)).await;
}

/// [`restore_plugin_row`] on a turn of [`PLUGIN_ROW`].
async fn restore_row(db: &PgPool, previous: &Option<(i16, String, i64, i64)>) {
    let result = match previous {
        None => {
            sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(PLUGIN)
                .execute(db)
                .await
        }
        Some((status, version, installed_at, updated_at)) => {
            sqlx::query(
                "UPDATE plugin_status SET status = $2, version = $3, installed_at = $4, \
                 updated_at = $5 WHERE name = $1",
            )
            .bind(PLUGIN)
            .bind(status)
            .bind(version)
            .bind(installed_at)
            .bind(updated_at)
            .execute(db)
            .await
        }
    };
    result.expect("restore the plugin row");
}

/// An app with the semantic plugin installed and enabled, over the shared
/// database, for a test of a semantic Gather that must reach the provider. The
/// shared app discovers no plugins, so there the provider is absent.
///
/// # Panics
///
/// When the database is unreachable or the plugin cannot be installed.
pub fn app() -> &'static super::TestApp {
    let app = APP.get_or_init(|| {
        let handle = super::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("semantic app init thread panicked")
    });
    let db = app.db.clone();
    super::defer_cleanup(move || async move {
        restore_plugin_row(&db).await;
    });
    app
}

async fn build_app() -> super::TestApp {
    PLUGIN_ROW.hold_while(install_and_build()).await
}

/// Read and install the plugin's row and build the app, on one turn of
/// [`PLUGIN_ROW`].
async fn install_and_build() -> super::TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    super::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    let previous = sqlx::query_as::<_, (i16, String, i64, i64)>(
        "SELECT status, version, installed_at, updated_at FROM plugin_status WHERE name = $1",
    )
    .bind(PLUGIN)
    .fetch_optional(&pool)
    .await
    .expect("read the plugin row");
    PREVIOUS_ROW
        .set(previous)
        .expect("the fixture is built once");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("install '{PLUGIN}': {e:#}"));
    pool.close().await;
    // Integration tests run with the crate directory as the working directory,
    // so the default `./plugins` finds nothing.
    super::TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![super::project_root().join("plugins")];
        }
    })
    .await
}

/// The environment variable that turns a missing pgvector from a skip into a
/// failure. CI sets it, because CI's database has pgvector: a test that would
/// skip there means the database lost it, and a skip would report green for
/// a test that never ran.
pub const REQUIRE_PGVECTOR_ENV: &str = "TROVATO_TEST_REQUIRE_PGVECTOR";

/// Whether pgvector is installed and the embedding table is there.
///
/// # Panics
///
/// When it is not, or the question itself fails, and [`REQUIRE_PGVECTOR_ENV`]
/// is set to `1`, so a pgvector gated test fails instead of skipping where
/// pgvector is required.
pub async fn pgvector_available(db: &PgPool) -> bool {
    let required = std::env::var(REQUIRE_PGVECTOR_ENV).is_ok_and(|v| v == "1");
    let available = match sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pg_type WHERE typname = 'vector') \
         AND to_regclass('item_embeddings') IS NOT NULL",
    )
    .fetch_one(db)
    .await
    {
        Ok(available) => available,
        Err(e) if required => panic!("could not ask whether pgvector is installed: {e:#}"),
        Err(_) => false,
    };
    if !available && required {
        panic!(
            "pgvector unavailable but {REQUIRE_PGVECTOR_ENV}=1: this database needs the \
             vector extension and the item_embeddings table (a pgvector image such as \
             pgvector/pgvector:pg16), or the pgvector gated tests would skip"
        );
    }
    available
}

/// Write one embedding row directly, as the plugin's host call does: the
/// row takes the item's site. For a test that seeds vectors to rank.
///
/// # Panics
///
/// When the write fails, which includes pgvector not being installed: ask
/// [`pgvector_available`] first.
pub async fn store_embedding(
    db: &PgPool,
    item_id: Uuid,
    field_name: &str,
    model: &str,
    vector: &[f32],
) {
    let literal = format!(
        "[{}]",
        vector
            .iter()
            .map(f32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    sqlx::query(
        "INSERT INTO item_embeddings (item_id, field_name, model, dimensions, embedding, tenant_id) \
         SELECT id, $2, $3, $4, $5::vector, tenant_id FROM item WHERE id = $1 \
         ON CONFLICT (item_id, field_name, model) DO UPDATE SET \
         dimensions = EXCLUDED.dimensions, embedding = EXCLUDED.embedding",
    )
    .bind(item_id)
    .bind(field_name)
    .bind(model)
    .bind(vector.len() as i32)
    .bind(literal)
    .execute(db)
    .await
    .expect("store an embedding");
}

/// An item's embedding state row: its state and model, `None` when it has none.
pub async fn embed_status(db: &PgPool, item_id: Uuid) -> Option<(String, Option<String>)> {
    sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT state, model FROM item_embed_state WHERE item_key = $1",
    )
    .bind(item_id.to_string())
    .fetch_optional(db)
    .await
    .expect("read the embed status")
}
