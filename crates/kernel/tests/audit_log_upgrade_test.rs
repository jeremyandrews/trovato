#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The audit log's columns and index, whichever of the kernel and the plugin's
//! directory is the newer (BG57s26), and a plugin's index built outside a
//! transaction when an earlier build was interrupted.
//!
//! Each test has a scratch database. Requires Postgres and Redis.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use sqlx::{AssertSqlSafe, PgPool};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::plugin::{PluginInfo, lifecycle, migration, status};
use trovato_kernel::services::audit::AuditService;
use trovato_test_utils::ScratchDb;

const PLUGIN: &str = "trovato_audit_log";
const PROBE: &str = "bg57s26_index";

/// The smallest module there is: the fixture has no taps.
const EMPTY_WASM: &[u8] = b"\0asm\x01\0\0\0";

async fn scratch(label: &str) -> ScratchDb {
    trovato_kernel::tls::install_crypto_provider();
    common::migrated_db::migrated_scratch_db(label).await
}

fn stock() -> PathBuf {
    common::project_root().join("plugins").join(PLUGIN)
}

async fn migrate(pool: &PgPool, name: &str, dir: &Path) -> anyhow::Result<Vec<String>> {
    let info = PluginInfo::parse(&dir.join(format!("{name}.info.toml"))).unwrap();
    migration::run_plugin_migrations(pool, name, &info, dir).await
}

/// The plugin as the release before ships it: without the files that make the
/// table each site's own.
fn plugin_of_the_release_before() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("migrations")).unwrap();
    for file in ["001_create_audit_log.sql", "002_gather_queries.sql"] {
        std::fs::copy(
            stock().join("migrations").join(file),
            dir.path().join("migrations").join(file),
        )
        .unwrap();
    }
    std::fs::write(
        dir.path().join(format!("{PLUGIN}.info.toml")),
        format!(
            "name = \"{PLUGIN}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n[migrations]\n\
             files = [\"migrations/001_create_audit_log.sql\", \"migrations/002_gather_queries.sql\"]\n"
        ),
    )
    .unwrap();
    dir
}

/// Take the database back to before the kernel's migration, and return its SQL.
async fn before_the_kernels_migration(pool: &PgPool) -> String {
    sqlx::raw_sql(
        "DROP TABLE audit_network_actor, audit_placing; \
         ALTER TABLE tool_invocation DROP COLUMN tenant_id, DROP COLUMN by_network; \
         ALTER TABLE erased_account DROP COLUMN tenant_id;",
    )
    .execute(pool)
    .await
    .unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let file = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with("_site_audit_trail.sql"))
        .expect("the migration");
    std::fs::read_to_string(file).unwrap()
}

/// A row written as every write service writes one, and read back.
async fn writes(pool: &PgPool) {
    AuditService::new(pool.clone())
        .log(
            DEFAULT_TENANT_ID,
            "update",
            "probe",
            "x",
            None,
            "",
            serde_json::json!({}),
        )
        .await
        .expect("the row is written");
    let sites: Vec<Option<uuid::Uuid>> =
        sqlx::query_scalar("SELECT tenant_id FROM audit_log WHERE entity_type = 'probe'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(sites, [Some(DEFAULT_TENANT_ID)]);
}

/// A new kernel started with the plugins directory of the release before writes
/// its audit rows; the new directory then migrates over it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_kernel_writes_with_the_plugin_of_the_release_before() {
    let db = scratch("s26_old_plugin").await;
    let pool = db.pool();
    let kernel = before_the_kernels_migration(pool).await;
    let old = plugin_of_the_release_before();
    migrate(pool, PLUGIN, old.path()).await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(kernel))
        .execute(pool)
        .await
        .unwrap();
    writes(pool).await;
    let applied = migrate(pool, PLUGIN, &stock()).await.unwrap();
    assert_eq!(
        applied,
        ["migrations/003_site.sql", "migrations/004_site_index.sql"]
    );
    assert_eq!(index_is_valid(pool, "idx_audit_log_site").await, Some(true));
}

/// The plugin installed after the kernel's migration makes its own columns.
#[tokio::test(flavor = "multi_thread")]
async fn the_plugin_installed_after_the_kernels_migration_has_the_columns() {
    let db = scratch("s26_new_plugin").await;
    let pool = db.pool();
    migrate(pool, PLUGIN, &stock()).await.unwrap();
    writes(pool).await;
    assert_eq!(index_is_valid(pool, "idx_audit_log_site").await, Some(true));
}

async fn index_is_valid(pool: &PgPool, name: &str) -> Option<bool> {
    sqlx::query_scalar("SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass($1)")
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// A plugins directory with one plugin that makes a table, waits `wait` seconds
/// and builds an index outside a transaction.
fn probe(wait: u32) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(PROBE);
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    for (file, sql) in [
        (
            "001.sql",
            format!("CREATE TABLE IF NOT EXISTS {PROBE}_row (x INT); SELECT pg_sleep({wait});\n"),
        ),
        (
            "002.sql",
            format!(
                "-- no-transaction\nCREATE INDEX CONCURRENTLY idx_{PROBE} ON {PROBE}_row (x);\n"
            ),
        ),
    ] {
        std::fs::write(dir.join("migrations").join(file), sql).unwrap();
    }
    std::fs::write(
        dir.join(format!("{PROBE}.info.toml")),
        format!(
            "name = \"{PROBE}\"\ndescription = \"probe\"\nversion = \"0.1.0\"\n\
             default_enabled = false\n[migrations]\n\
             files = [\"migrations/001.sql\", \"migrations/002.sql\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("{PROBE}.wasm")), EMPTY_WASM).unwrap();
    root
}

/// An index a run built but did not record counts as built. One an interrupted
/// build left INVALID is refused by an error that says how to go on.
#[tokio::test(flavor = "multi_thread")]
async fn an_index_an_interrupted_run_left_is_taken_or_named() {
    let db = scratch("s26_index").await;
    let pool = db.pool();
    let root = probe(0);
    let dir = root.path().join(PROBE);
    migrate(pool, PROBE, &dir).await.unwrap();
    let forget = || async {
        sqlx::query("DELETE FROM plugin_migration WHERE plugin = $1 AND migration LIKE '%002.sql'")
            .bind(PROBE)
            .execute(pool)
            .await
            .unwrap();
    };
    forget().await;
    let again = migrate(pool, PROBE, &dir).await.expect("it is built");
    assert_eq!(again, ["migrations/002.sql"]);

    forget().await;
    // A build that cannot finish leaves what an interrupted one does.
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP INDEX idx_{PROBE}; INSERT INTO {PROBE}_row VALUES (1), (1);"
    )))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "CREATE UNIQUE INDEX CONCURRENTLY idx_{PROBE} ON {PROBE}_row (x)"
    )))
    .execute(pool)
    .await
    .expect_err("two rows are alike");
    assert_eq!(
        index_is_valid(pool, &format!("idx_{PROBE}")).await,
        Some(false)
    );
    let refused = migrate(pool, PROBE, &dir).await.expect_err("it is INVALID");
    let refused = format!("{refused:#}");
    let command = format!("DROP INDEX CONCURRENTLY idx_{PROBE}");
    assert!(refused.contains(&command), "{refused}");
    sqlx::query(AssertSqlSafe(command))
        .execute(pool)
        .await
        .unwrap();
    migrate(pool, PROBE, &dir).await.expect("as it said");
    assert_eq!(
        index_is_valid(pool, &format!("idx_{PROBE}")).await,
        Some(true)
    );
}

/// A server's state on `db`, whose plugins directory is `plugins`.
async fn server(db: &ScratchDb, plugins: &Path) -> trovato_kernel::state::AppState {
    trovato_test_utils::env::load_dotenv();
    let mut config = trovato_kernel::config::Config::from_env().expect("load the config");
    config.database_url = db.url();
    config.redis_url = trovato_test_utils::env::redis_url();
    config.plugins_dirs = vec![plugins.to_path_buf()];
    config.templates_dirs = vec![common::project_root().join("templates")];
    config.migrate_on_start = true;
    trovato_kernel::state::AppState::new(&config)
        .await
        .expect("start the server state")
}

/// Enabling a plugin goes on when whoever asked for it has gone: a browser
/// that disconnects drops the request, not the migration it started.
#[tokio::test(flavor = "multi_thread")]
async fn an_enable_outlives_the_request_that_asked_for_it() {
    let db = scratch("s26_enable").await;
    let root = probe(1);
    let state = server(&db, root.path()).await;
    let pool = db.pool();
    status::install_plugin(pool, PROBE, "0.1.0").await.unwrap();
    status::set_status(pool, PROBE, status::STATUS_DISABLED)
        .await
        .unwrap();
    let dropped =
        tokio::time::timeout(Duration::from_millis(300), lifecycle::enable(&state, PROBE)).await;
    assert!(dropped.is_err(), "the request ended first");
    let mut enabled = false;
    for _ in 0..100 {
        enabled = !status::is_disabled(pool, PROBE).await.unwrap();
        if enabled {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(enabled, "the enable did not finish");
    assert_eq!(
        index_is_valid(pool, &format!("idx_{PROBE}")).await,
        Some(true)
    );
}

/// Two enables of one plugin at once: the second waits for the first, and the
/// first's `CREATE INDEX CONCURRENTLY`, which waits for every older snapshot,
/// does not wait for the second. A disable that waits is no different.
#[tokio::test(flavor = "multi_thread")]
async fn two_enables_of_one_plugin_at_once_both_return() {
    let db = scratch("s26_enables").await;
    let root = probe(1);
    // Two servers, as behind a load balancer.
    let one = server(&db, root.path()).await;
    let two = server(&db, root.path()).await;
    let pool = db.pool();
    status::install_plugin(pool, PROBE, "0.1.0").await.unwrap();
    status::set_status(pool, PROBE, status::STATUS_DISABLED)
        .await
        .unwrap();
    let (first, second) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            lifecycle::enable(&one, PROBE),
            lifecycle::enable(&two, PROBE)
        )
    })
    .await
    .expect("two enables of one plugin wait for each other");
    let changed = [first.unwrap().changed, second.unwrap().changed];
    assert_eq!(
        changed.iter().filter(|changed| **changed).count(),
        1,
        "one of them enabled it: {changed:?}"
    );
    assert!(!status::is_disabled(pool, PROBE).await.unwrap());
    assert_eq!(
        index_is_valid(pool, &format!("idx_{PROBE}")).await,
        Some(true)
    );
}

/// An import of a site's static files that waits for another of the same site,
/// which may take minutes, holds up no index build meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_static_import_does_not_hold_up_an_index() {
    let db = scratch("s26_static").await;
    let pool = db.pool();
    sqlx::raw_sql("CREATE TABLE s26_static_row (x INT)")
        .execute(pool)
        .await
        .unwrap();
    let mut other = pool.acquire().await.unwrap().detach();
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('site_static:' || $1::text, 0))")
        .bind(DEFAULT_TENANT_ID)
        .execute(&mut other)
        .await
        .unwrap();
    let files = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    std::fs::write(files.path().join("a.txt"), "a").unwrap();
    let storage = trovato_kernel::file::LocalFileStorage::new(store.path(), "/files");
    let (import, ()) = tokio::join!(
        trovato_kernel::file::site_static::import(pool, &storage, DEFAULT_TENANT_ID, files.path()),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            tokio::time::timeout(
                Duration::from_secs(10),
                sqlx::query("CREATE INDEX CONCURRENTLY s26_static_x ON s26_static_row (x)")
                    .execute(pool),
            )
            .await
            .expect("the index waits for the waiting import")
            .unwrap();
            sqlx::Connection::close(other).await.unwrap();
        }
    );
    import.expect("the import goes on when the other is done");
    assert_eq!(index_is_valid(pool, "s26_static_x").await, Some(true));
}

/// Run the command line on `db` with the stock plugins, for a hosted network.
async fn trovato(db: &ScratchDb, args: &[&str]) {
    let root = common::project_root();
    let work = tempfile::tempdir().unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", db.url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", root.join("plugins"))
        .env("COOKIE_SECURE", "never")
        .env("TENANT_RESOLUTION_METHOD", "host")
        .env("NETWORK_HOST", "network.bg57s26-offline.invalid")
        .env("BASE_DOMAIN", "bg57s26-offline.invalid")
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A command that changes a site writes to its audit log when the site runs
/// the plugin, and writes nothing when it does not, whichever command it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_leaves_no_row_on_a_site_without_the_audit_log() {
    let db = scratch("s26_offline").await;
    let pool = db.pool();
    migrate(pool, PLUGIN, &stock()).await.unwrap();
    status::install_plugin(pool, PLUGIN, "0.108.0")
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO plugin_site_policy (plugin, policy, updated_at) \
         VALUES ($1, 'site_choice', 0) \
         ON CONFLICT (plugin) DO UPDATE SET policy = EXCLUDED.policy",
    )
    .bind(PLUGIN)
    .execute(pool)
    .await
    .unwrap();
    for site in ["with", "without"] {
        trovato(&db, &["site", "create", site, "--owner", "owner"]).await;
    }
    trovato(&db, &["site", "plugin", "enable", "with", PLUGIN]).await;
    for site in ["with", "without"] {
        trovato(
            &db,
            &[
                "site",
                "role",
                "add",
                site,
                "reader",
                "--permission",
                "access content",
            ],
        )
        .await;
    }
    let sites: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT t.machine_name FROM audit_log a JOIN tenant t ON t.id = a.tenant_id \
         WHERE a.entity_type = 'role'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(sites, ["with"], "the sites whose log has the role");
}
