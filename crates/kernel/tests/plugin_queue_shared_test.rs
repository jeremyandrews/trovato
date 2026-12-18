#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B81a: **shared plugin queues**. A plugin declares a queue shared with named
//! plugins in its `tap_queue_info`; those plugins reach it with `push-to`, and
//! every other push is refused. The real `test_queue_owner` and
//! `test_queue_sender` fixtures run through the real dispatcher and drain.
//!
//! Build the fixtures first: `./scripts/ci-build-plugins.sh`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::{PgPool, Row};

use trovato_kernel::cron::CronService;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};
use trovato_sdk::host_errors::ERR_QUEUE_PUSH_REFUSED;

const OWNER: &str = "test_queue_owner";
const SENDER: &str = "test_queue_sender";
/// Every name a job of this test could be stored under, including the wrong ones.
const PLUGINS: [&str; 3] = [OWNER, SENDER, "no_such_plugin"];

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

fn dispatcher() -> Arc<TapDispatcher> {
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    for name in [OWNER, SENDER] {
        runtime
            .load_plugin(&plugins_dir().join(name))
            .unwrap_or_else(|e| panic!("load {name}: {e:#}; run ./scripts/ci-build-plugins.sh"));
    }
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    Arc::new(TapDispatcher::new(runtime, registry))
}

async fn pool() -> PgPool {
    trovato_test_utils::env::load_dotenv();
    // No fallback: this test migrates, deletes and drains the database it is
    // given, so it never guesses at the application database.
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL names the test database");
    let pool = PgPool::connect(&url).await.expect("connect test DB");
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run migrations");
    pool
}

async fn clean(pool: &PgPool) {
    sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = ANY($1)")
        .bind(PLUGINS)
        .execute(pool)
        .await
        .unwrap();
}

/// Run `tap_cron` of `plugin` with `input` and return the `code` it reports.
async fn call(disp: &Arc<TapDispatcher>, pool: &PgPool, plugin: &str, input: &str) -> i64 {
    let state = RequestState::new(
        UserContext::system_unloaded(),
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(disp.runtime().clone()),
    );
    let out = disp
        .dispatch_to_plugin("tap_cron", input, plugin, state)
        .await
        .expect("plugin implements tap_cron");
    let v: serde_json::Value = serde_json::from_str(&out.output).unwrap();
    v["code"].as_i64().unwrap()
}

fn push_to(owner: &str, queue: &str, payload: serde_json::Value) -> String {
    serde_json::json!({ "owner": owner, "queue": queue, "payload": payload }).to_string()
}

/// Rows any of the test's plugin names has, as (queue, sender).
async fn rows(pool: &PgPool) -> Vec<(String, Option<String>)> {
    sqlx::query(
        "SELECT queue_name, sender FROM plugin_queue WHERE plugin_name = ANY($1) ORDER BY id",
    )
    .bind(PLUGINS)
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("queue_name"), r.get("sender")))
    .collect()
}

/// Drain the owner's queues, then return the worker's `last_error`, which the
/// fixture sets to exactly the input it was handed.
async fn drain_and_read_input(
    disp: &Arc<TapDispatcher>,
    pool: &PgPool,
    queue: &str,
) -> serde_json::Value {
    let redis = redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis client");
    let mut cron = CronService::new(redis, pool.clone());
    cron.set_tap_dispatcher(disp.clone());
    cron.drain_plugin_queues().await.unwrap();
    let text: String = sqlx::query_scalar(
        "SELECT last_error FROM plugin_queue WHERE plugin_name = $1 AND queue_name = $2",
    )
    .bind(OWNER)
    .bind(queue)
    .fetch_one(pool)
    .await
    .unwrap();
    serde_json::from_str(&text).unwrap()
}

static OWNER_QUEUE: common::SiteLock = common::SiteLock::new("plugin_queue_shared_owner");

/// One test body: the queue is the owner's alone, so the cases share it in turn.
#[test]
fn shared_queue_push_to() {
    common::run_test(shared_queue_push_to_body());
}

async fn shared_queue_push_to_body() {
    // The owner's queue is network-wide: one copy at a time.
    OWNER_QUEUE.hold().await;
    let pool = pool().await;
    clean(&pool).await;
    // Runs on a failing assert too, so no claimable job outlives the test.
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move { clean(&cleanup_pool).await });
    let disp = dispatcher();

    // A listed sender reaches the owner's worker with the sender envelope. The
    // payload tries to name a sender itself; only the kernel's counts.
    let code = call(
        &disp,
        &pool,
        SENDER,
        &push_to(
            OWNER,
            "shared",
            serde_json::json!({ "sender": "evil", "n": 7 }),
        ),
    )
    .await;
    assert_eq!(code, 0);
    assert_eq!(
        rows(&pool).await,
        vec![("shared".to_string(), Some(SENDER.to_string()))]
    );
    let seen = drain_and_read_input(&disp, &pool, "shared").await;
    assert_eq!(
        seen,
        serde_json::json!({
            "sender": SENDER,
            "queue": "shared",
            "payload": { "sender": "evil", "n": 7 }
        })
    );
    clean(&pool).await;

    // Refusals: a queue that does not list the caller, one that lists someone
    // else, one the owner does not declare, and an owner that is not loaded.
    for (owner, queue) in [
        (OWNER, "private"),
        (OWNER, "other"),
        (OWNER, "undeclared"),
        ("no_such_plugin", "shared"),
    ] {
        let code = call(
            &disp,
            &pool,
            SENDER,
            &push_to(owner, queue, serde_json::json!({})),
        )
        .await;
        assert_eq!(code, i64::from(ERR_QUEUE_PUSH_REFUSED), "{owner}/{queue}");
    }
    assert!(
        rows(&pool).await.is_empty(),
        "a refused push stores nothing"
    );

    // The owner's own `push` is unchanged: no sender, the bare payload.
    assert_eq!(call(&disp, &pool, OWNER, "{}").await, 0);
    assert_eq!(rows(&pool).await, vec![("own".to_string(), None)]);
    let seen = drain_and_read_input(&disp, &pool, "own").await;
    assert_eq!(seen, serde_json::json!({ "n": 1 }));

    clean(&pool).await;
}
