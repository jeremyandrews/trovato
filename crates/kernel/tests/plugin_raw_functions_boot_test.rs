#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B365: a server knows the functions its plugins' migrations made, which a
//! plugin's raw SQL must not reach by another name.
//!
//! What a server knows is held for the whole process, so this file has one
//! test, on a database of its own, and starts no other server.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::Path;

use trovato_kernel::cache::generation::{self, CacheKind};
use trovato_kernel::config::Config;
use trovato_kernel::host::sql_guard;
use trovato_kernel::plugin::{DbPolicy, PluginInfo, status};
use trovato_kernel::state::AppState;

const PLUGIN: &str = "test_queue_worker";

/// Whether a plugin that holds raw SQL may write `name` after the alias of a
/// subquery, where PostgreSQL would call a function of a row.
fn may_name(name: &str) -> bool {
    let info: PluginInfo = toml::from_str(
        "name = \"b365_boot\"\ndescription = \"b365\"\nversion = \"1.0.0\"\n\
         [capabilities]\nhost_interfaces = [\"db\"]\nraw_sql = true\n",
    )
    .expect("manifest");
    let policy = DbPolicy::derive(&info, Path::new("/nonexistent"));
    let sql = format!("SELECT x.{name} FROM (SELECT 1 AS n) x");
    sql_guard::check_query_raw(&sql, &policy).is_ok()
}

/// The functions of the migrations a server runs as it starts are known to it,
/// and those another process adds once that process has said so.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_knows_the_functions_its_plugins_make() {
    trovato_kernel::tls::install_crypto_provider();
    let db = common::migrated_db::migrated_scratch_db("raw_functions_boot").await;
    let create = |name: &str| {
        format!(
            "CREATE FUNCTION {name}(anyelement) RETURNS text \
             LANGUAGE sql AS $$ SELECT 'x'::text $$;"
        )
    };

    // A plugin whose newest migration, not run yet, makes a function.
    let bundled = common::project_root().join("plugins").join(PLUGIN);
    let plugins = tempfile::tempdir().unwrap();
    let dir = plugins.path().join(PLUGIN);
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::copy(
        bundled.join(format!("{PLUGIN}.wasm")),
        dir.join(format!("{PLUGIN}.wasm")),
    )
    .expect("build the plugins first: ./scripts/ci-build-plugins.sh");
    let manifest = std::fs::read_to_string(bundled.join(format!("{PLUGIN}.info.toml"))).unwrap();
    std::fs::write(
        dir.join(format!("{PLUGIN}.info.toml")),
        format!("{manifest}\n[migrations]\nfiles = [\"migrations/001_b365.sql\"]\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("migrations/001_b365.sql"),
        create("b365_by_migration"),
    )
    .unwrap();
    status::install_plugin(db.pool(), PLUGIN, "1.0.0")
        .await
        .unwrap();

    assert!(may_name("b365_by_migration") && may_name("b365_by_another"));

    let mut config = Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.plugins_dirs = vec![plugins.path().to_path_buf()];
    config.templates_dirs = vec![common::project_root().join("templates")];
    config.runtime.static_dirs = vec![common::project_root().join("static")];
    let redis = redis::Client::open(config.redis_url.as_str()).unwrap();
    let told = generation::current(&redis, CacheKind::SitePlugins).await;
    let state = AppState::new(&config).await.expect("start the server");
    assert!(
        generation::current(&redis, CacheKind::SitePlugins).await > told,
        "the servers already running are not told of the migration"
    );
    assert!(
        !may_name("b365_by_migration"),
        "a function of a migration the start ran is not known"
    );

    // What a bump of every kind does here, as `trovato plugin install` sends.
    sqlx::raw_sql(sqlx::AssertSqlSafe(create("b365_by_another")))
        .execute(db.pool())
        .await
        .unwrap();
    state.clear_local_caches().await;
    assert!(
        !may_name("b365_by_another"),
        "a function another process made is not known after its bump"
    );
}
