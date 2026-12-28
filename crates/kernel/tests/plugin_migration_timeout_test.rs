#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B365: every statement of a plugin's migration has a timeout, whoever runs
//! it: a start, the command line, an administrator enabling the plugin or a
//! configuration import.
//!
//! Two fixture plugins record the settings each of their files ran with, and
//! the first tries to leave settings of its own behind. Each test has a scratch
//! database.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sqlx::{AssertSqlSafe, PgPool};
use tokio::process::Command;
use trovato_kernel::plugin::{lifecycle, status};
use trovato_test_utils::ScratchDb;

const FIRST: &str = "b365m_first";
const SECOND: &str = "b365m_second";

/// The smallest module there is: the fixtures have no taps.
const EMPTY_WASM: &[u8] = b"\0asm\x01\0\0\0";

/// A migration file that keeps what it ran with in `table`.
fn records(table: &str) -> String {
    format!(
        "CREATE TABLE {table} AS SELECT current_setting('statement_timeout') AS statement, \
         current_setting('lock_timeout') AS lock, current_setting('work_mem') AS memory;\n"
    )
}

fn plugin(dir: &Path, name: &str, enabled: bool, files: &[(&str, String)]) {
    let dir = dir.join(name);
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    let listed: Vec<String> = files
        .iter()
        .map(|(file, _)| format!("\"migrations/{file}\""))
        .collect();
    std::fs::write(
        dir.join(format!("{name}.info.toml")),
        format!(
            "name = \"{name}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
             default_enabled = {enabled}\n[migrations]\nfiles = [{}]\n",
            listed.join(", ")
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("{name}.wasm")), EMPTY_WASM).unwrap();
    for (file, sql) in files {
        std::fs::write(dir.join("migrations").join(file), sql).unwrap();
    }
}

/// A plugins directory with the two fixtures.
fn fixtures(enabled: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let leaves = "SET statement_timeout = 0; SET lock_timeout = 0; SET work_mem = '1234kB';";
    plugin(
        dir.path(),
        FIRST,
        enabled,
        &[
            ("001.sql", records("b365m_first_1") + leaves),
            ("002.sql", records("b365m_first_2") + leaves),
        ],
    );
    plugin(
        dir.path(),
        SECOND,
        enabled,
        &[("001.sql", records("b365m_second_1"))],
    );
    dir
}

async fn recorded(pool: &PgPool, table: &str) -> (String, String, String) {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT statement, lock, memory FROM {table}"
    )))
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("{table} was not made: {e}"))
}

/// Every file had `timeout`, and the first plugin's settings ended with it.
async fn assert_timed(pool: &PgPool, timeout: &str) {
    let usual: String = sqlx::query_scalar("SELECT current_setting('work_mem')")
        .fetch_one(pool)
        .await
        .unwrap();
    for table in ["b365m_first_1", "b365m_first_2", "b365m_second_1"] {
        assert_eq!(recorded(pool, table).await.0, timeout, "{table}");
    }
    let (_, lock, memory) = recorded(pool, "b365m_second_1").await;
    assert_eq!(lock, "1s", "the migration's own lock timeout");
    assert_eq!(memory, usual, "the setting of the plugin before it");
}

async fn scratch(label: &str) -> ScratchDb {
    trovato_kernel::tls::install_crypto_provider();
    common::migrated_db::migrated_scratch_db(label).await
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `trovato <args>` with the plugins of `plugins`, and nothing of this
/// process's environment.
fn command(db: &ScratchDb, plugins: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trovato"));
    cmd.args(args)
        .env_clear()
        .current_dir(plugins)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", db.url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", plugins.join("uploads"))
        .env("PLUGINS_DIR", plugins)
        .env("COOKIE_SECURE", "never")
        .kill_on_drop(true);
    cmd
}

async fn succeeds(mut cmd: Command) {
    let out = cmd.output().await.expect("run trovato");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The state a server starts with, on `db` and the plugins of `plugins`.
async fn start(db: &ScratchDb, plugins: &Path) -> trovato_kernel::state::AppState {
    trovato_test_utils::env::load_dotenv();
    let mut config = trovato_kernel::config::Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.redis_url = trovato_test_utils::env::redis_url();
    config.plugins_dirs = vec![plugins.to_path_buf()];
    config.templates_dirs = vec![repo_root().join("templates")];
    config.migrate_on_start = true;
    trovato_kernel::state::AppState::new(&config)
        .await
        .expect("start the server state")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_gives_plugin_migrations_the_timeout() {
    let db = scratch("b365_mig_start").await;
    let plugins = fixtures(true);
    let _state = start(&db, plugins.path()).await;
    assert_timed(db.pool(), "30min").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enabling_a_plugin_gives_its_migrations_the_timeout() {
    let db = scratch("b365_mig_enable").await;
    let plugins = fixtures(false);
    let state = start(&db, plugins.path()).await;
    status::auto_install_new_plugins(
        db.pool(),
        &[(FIRST, "0.1.0", false), (SECOND, "0.1.0", false)],
    )
    .await
    .unwrap();
    for name in [FIRST, SECOND] {
        lifecycle::enable(&state, name).await.expect("enable it");
    }
    assert_timed(db.pool(), "30min").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configuration_import_gives_plugin_migrations_the_timeout() {
    let db = scratch("b365_mig_import").await;
    let plugins = fixtures(true);
    status::auto_install_new_plugins(
        db.pool(),
        &[(FIRST, "0.1.0", true), (SECOND, "0.1.0", true)],
    )
    .await
    .unwrap();
    let dirs = vec![plugins.path().to_path_buf()];
    trovato_kernel::config_storage::PluginConfigSet::discover(&dirs)
        .await
        .migrate_enabled(db.pool())
        .await
        .unwrap();
    assert_timed(db.pool(), "30min").await;
}

/// The setting reaches the command line's three ways to migrate.
#[tokio::test(flavor = "multi_thread")]
async fn the_command_line_gives_plugin_migrations_the_configured_timeout() {
    for (label, runs) in [
        ("b365_mig_all", vec![vec!["migrate"]]),
        ("b365_mig_plugins", vec![vec!["plugin", "migrate"]]),
        (
            "b365_mig_one",
            vec![
                vec!["plugin", "migrate", FIRST],
                vec!["plugin", "install", SECOND],
            ],
        ),
    ] {
        let db = scratch(label).await;
        let plugins = fixtures(true);
        for args in runs {
            let mut cmd = command(&db, plugins.path(), &args);
            cmd.env("PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS", "77");
            succeeds(cmd).await;
        }
        assert_timed(db.pool(), "77s").await;
    }
}

/// A statement past the timeout ends the migration, which leaves nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_migration_past_its_timeout_is_rolled_back() {
    let db = scratch("b365_mig_slow").await;
    let dir = tempfile::tempdir().unwrap();
    plugin(
        dir.path(),
        FIRST,
        true,
        &[(
            "001.sql",
            "CREATE TABLE b365m_left (id int); SELECT pg_sleep(60);".to_string(),
        )],
    );
    let started = Instant::now();
    let out = command(&db, dir.path(), &["migrate"])
        .env("PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS", "1")
        .output()
        .await
        .expect("run trovato migrate");
    let said = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("statement timeout"), "{said}");
    assert!(said.contains(FIRST), "{said}");
    assert!(
        said.contains("PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS"),
        "the error names the setting: {said}"
    );
    assert!(started.elapsed() < Duration::from_secs(50));
    let left: bool = sqlx::query_scalar("SELECT to_regclass('b365m_left') IS NOT NULL")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!left, "the migration was rolled back");
}

/// A file that ends the transaction itself takes neither the timeout from the
/// files after it nor its settings to the next plugin.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_commits_does_not_end_the_timeout() {
    let db = scratch("b365_mig_commit").await;
    let plugins = fixtures(true);
    let file = plugins.path().join(FIRST).join("migrations/001.sql");
    let sql = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{sql}; COMMIT; SET work_mem = '1234kB';")).unwrap();
    succeeds(command(&db, plugins.path(), &["migrate"])).await;
    assert_timed(db.pool(), "30min").await;
}
