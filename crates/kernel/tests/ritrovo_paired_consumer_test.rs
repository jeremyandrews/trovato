#![allow(clippy::unwrap_used, clippy::expect_used)]
//! P11d paired-consumer check: the **unmodified** `ritrovo_importer` runs
//! against this kernel's plugin-queue v2.
//!
//! The gate is the *compiled artifact*: `plugins/ritrovo_importer/ritrovo_importer.wasm`
//! is loaded into this kernel and driven through the v2 drain.
//!
//! ## Provenance of the artifact
//!
//! **Built from public sources, never committed.** The artifact used to be committed
//! to this repository. A16 removed it, because nothing compiled belongs in the
//! tree, and `scripts/ci-build-plugins.sh` builds it instead, the same script
//! every CI job and `scripts/pre-commit-check.sh` use for the in-tree plugins:
//!
//! | | |
//! |---|---|
//! | sources | commit [`RITROVO_COMMIT`] of <https://github.com/jeremyandrews/ritrovo> |
//! | SDK | this repository at `50c46ee`, which that commit pins by `rev` |
//! | lockfile | `tests/fixtures/ritrovo-importer/Cargo.lock`, built `--locked` |
//!
//! Ritrovo does not commit a lockfile, so without the one kept here every build
//! of that commit would resolve its crates afresh. The artifact is still not byte
//! for byte the same on every machine (it embeds the builder's cargo paths in
//! panic locations), which is why the script records what it built: a
//! `BUILT_FROM` file beside the artifact naming the commit and the artifact's
//! sha256. `built_importer_wasm_is_the_pinned_ritrovo_commit` asserts both, so a
//! artifact from anywhere else, or a script and test that disagree on the commit,
//! fails the suite.
//!
//! Before A16 the committed artifact was `e3361482…f96e37e`, built from the same
//! commit on 2026-08-21.
//!
//! ## What this test still guarantees, and what it no longer does
//!
//! It is a **paired-consumer check**: a real external plugin, built from public
//! sources against the published SDK, loads on this kernel and runs through the v2
//! drain. That is what it verifies:
//!
//! 1. **ABI unchanged** — the importer instantiates on the new kernel, i.e. all
//!    of its declared host imports (`db`, `http`, `logging`, `queue`) still
//!    resolve. `queue_push` is byte-identical (D-48), so this holds.
//! 2. **Declared concurrency read** — its `tap_queue_info` still returns the
//!    `ritrovo_import` queue at concurrency 4 (which the drain now honors,
//!    clamped to the kernel cap).
//! 3. **Worker semantics preserved** — the v2 drain dispatches the real worker
//!    and, on a returned (business-error) result, deletes the job exactly as v1
//!    did; a returned error is a *success*, not a retry.
//!
//! `ritrovo_state`-based self-scheduling runs in `tap_cron`, whose dispatch path
//! in the cron cycle is unchanged by P11d (the drain runs after it, as before),
//! so it is unaffected.
//!
//! **What it no longer guarantees**, said plainly because the previous artifact did
//! guarantee it by accident: this artifact is built against the *current* SDK, so it
//! no longer demonstrates that a plugin compiled against an *older* SDK still loads.
//! The old artifact did, and could not be rebuilt or audited by anyone — a freeze
//! guarantee whose subject is a black box is weak evidence. This one becomes the older
//! artifact naturally as the kernel moves on, with provenance a reader can check, which
//! is the better trade. The version-compatibility rule itself (`major ==`, `minor <=`)
//! is covered by `plugin/info_parser.rs`'s own tests.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use sqlx::PgPool;

use trovato_kernel::cron::CronService;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};

const IMPORTER: &str = "ritrovo_importer";

/// The Ritrovo commit the importer is built from. `scripts/ci-build-plugins.sh`
/// holds the same value and writes it into `BUILT_FROM`; the provenance test
/// below fails if the two disagree.
const RITROVO_COMMIT: &str = "8e72d373c4c606ddb4c00ebb51d6c75e34aa37bd";

static SERIAL: Mutex<()> = Mutex::new(());
static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build test runtime")
});
static IMPORTER_DISPATCHER: OnceLock<Arc<TapDispatcher>> = OnceLock::new();

fn serial<F: std::future::Future<Output = ()>>(body: F) {
    let _guard = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    // The background services build an HTTP client, which needs the TLS
    // crypto provider; the shared fixture installs it, this file has its own.
    trovato_kernel::tls::install_crypto_provider();
    RT.block_on(body);
}

/// Stage the built importer wasm + a manifest (mirroring the real one) in a
/// temp fixture dir and load it. The manifest declares exactly the importer's
/// real host interfaces, so a missing/changed host import would fail the load.
fn importer_dispatcher() -> Arc<TapDispatcher> {
    IMPORTER_DISPATCHER
        .get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
            let wasm_src = repo_root
                .join("plugins")
                .join(IMPORTER)
                .join(format!("{IMPORTER}.wasm"));
            assert!(
                wasm_src.exists(),
                "importer wasm missing at {wasm_src:?}; run ./scripts/ci-build-plugins.sh"
            );

            let fixture = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(IMPORTER);
            std::fs::create_dir_all(&fixture).unwrap();
            std::fs::copy(&wasm_src, fixture.join(format!("{IMPORTER}.wasm"))).unwrap();
            std::fs::write(
                fixture.join(format!("{IMPORTER}.info.toml")),
                // Mirrors ritrovo_importer.info.toml in the taps and
                // capabilities the load and dispatch depend on; migrations are
                // omitted (not needed to dispatch these taps) and the two
                // version fields are the fixture's own, declaring the current
                // project version rather than Ritrovo's independent one.
                r#"name = "ritrovo_importer"
description = "Import tech conferences from confs.tech into Trovato"
version = "0.99.0"
api_version = "0.99"
default_enabled = false
dependencies = []

[taps]
implements = ["tap_page", "tap_cron", "tap_queue_info", "tap_queue_worker"]
weight = 0

[capabilities]
host_interfaces = ["db", "http", "logging", "queue"]
raw_sql = true
"#,
            )
            .unwrap();

            let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
            // A load failure here would itself be the paired-consumer STOP signal:
            // it means a host import the unmodified importer needs no longer resolves.
            runtime
                .load_plugin(&fixture)
                .expect("unmodified ritrovo_importer wasm must load on this kernel (ABI check)");
            let runtime = Arc::new(runtime);
            let registry = Arc::new(TapRegistry::from_plugins(&runtime));
            Arc::new(TapDispatcher::new(runtime, registry))
        })
        .clone()
}

async fn fresh_pool() -> PgPool {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string());
    let pool = PgPool::connect(&url).await.expect("connect test DB");
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run migrations");
    pool
}

fn cron_with(pool: PgPool, disp: Arc<TapDispatcher>) -> Arc<CronService> {
    let redis = redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis client");
    let mut cron = CronService::new(redis, pool);
    cron.set_tap_dispatcher(disp);
    Arc::new(cron)
}

fn bg_state(disp: &Arc<TapDispatcher>, pool: PgPool) -> RequestState {
    RequestState::new(
        UserContext::system_unloaded(),
        RequestServices::for_background(pool, None, None, reqwest::Client::new())
            .with_plugin_runtime(disp.runtime().clone()),
    )
}

/// (1) ABI + (2) declared-concurrency: the unmodified importer loads and its
/// `tap_queue_info` still declares `ritrovo_import` at concurrency 4.
#[test]
fn importer_loads_and_declares_concurrency_4() {
    serial(async {
        let pool = fresh_pool().await;
        let disp = importer_dispatcher();

        // Load already succeeded (asserted in the loader); confirm the queue tap.
        let result = disp
            .dispatch_to_plugin("tap_queue_info", "{}", IMPORTER, bg_state(&disp, pool))
            .await
            .expect("importer implements tap_queue_info");
        let info: serde_json::Value = serde_json::from_str(&result.output).unwrap();
        let queues = info.as_array().expect("tap_queue_info returns an array");
        assert_eq!(queues.len(), 1);
        assert_eq!(queues[0]["name"], "ritrovo_import");
        assert_eq!(queues[0]["concurrency"], 4);
    });
}

/// (3) Worker semantics: the v2 drain dispatches the real importer worker; a
/// returned (business-error) result is a success (job deleted), exactly as v1 —
/// no retry, no loss, no trap.
#[test]
fn importer_worker_runs_through_v2_drain() {
    serial(async {
        let pool = fresh_pool().await;
        let disp = importer_dispatcher();
        // The importer's queue rows are shared by every process on the
        // database, and the drain takes whatever is queued: a second copy of
        // this test (the flake gate's other lane) would consume this job or
        // add its own. `SERIAL` orders this process only, so the turn is also
        // a session advisory lock, released when the connection closes, a
        // failed assertion included.
        let mut turn = pool
            .acquire()
            .await
            .expect("a connection for the lock")
            .detach();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended('ritrovo_import_queue', 0))")
            .execute(&mut turn)
            .await
            .expect("take the importer queue lock");

        // Clean any prior importer rows, then enqueue a job whose payload is
        // missing required fields → the worker returns a business error early
        // (before any DB access), which the drain treats as success.
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(IMPORTER)
            .execute(&pool)
            .await
            .unwrap();
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at)
             VALUES ($1, 'ritrovo_import', '{\"topic\":null}'::jsonb, $2)",
        )
        .bind(IMPORTER)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();

        let cron = cron_with(pool.clone(), disp);
        let stats = cron.drain_plugin_queues().await.unwrap();

        assert_eq!(stats.succeeded, 1, "worker returned → job consumed");
        assert_eq!(stats.retried, 0, "a returned result is not retried");
        assert_eq!(stats.dead_lettered, 0);
        let remaining: i64 =
            sqlx::query_scalar("SELECT count(*) FROM plugin_queue WHERE plugin_name = $1")
                .bind(IMPORTER)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            remaining, 0,
            "job deleted after worker returned (v1 parity)"
        );
        // Closing the session releases the lock.
        let _ = sqlx::Connection::close(turn).await;
    });
}

/// The built artifact is the one this file's provenance header describes.
///
/// Nothing else in the suite would notice a different `.wasm` here: the other
/// two tests assert behavior the importer has had across several builds, so a
/// artifact built from another commit could pass them while making the header
/// false. `scripts/ci-build-plugins.sh` writes `BUILT_FROM` beside the artifact
/// with the commit it built and the artifact's sha256; this checks both.
#[test]
fn built_importer_wasm_is_the_pinned_ritrovo_commit() {
    use sha2::{Digest, Sha256};

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let dir = repo_root.join("plugins").join(IMPORTER);
    let built_from = std::fs::read_to_string(dir.join("BUILT_FROM"))
        .expect("read plugins/ritrovo_importer/BUILT_FROM; run ./scripts/ci-build-plugins.sh");
    let field = |key: &str| {
        built_from
            .lines()
            .find_map(|line| line.strip_prefix(key).map(|v| v.trim().to_string()))
            .unwrap_or_else(|| panic!("BUILT_FROM has no `{key}` line: {built_from:?}"))
    };
    assert_eq!(
        field("commit "),
        RITROVO_COMMIT,
        "the importer was built from another Ritrovo commit than this file's \
         provenance header names; change RITROVO_COMMIT here and in \
         scripts/ci-build-plugins.sh together"
    );
    let bytes = std::fs::read(dir.join(format!("{IMPORTER}.wasm"))).expect("read importer wasm");
    let digest = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(
        digest,
        field("sha256 "),
        "plugins/ritrovo_importer/{IMPORTER}.wasm is not the artifact \
         scripts/ci-build-plugins.sh built and recorded in BUILT_FROM"
    );
}
