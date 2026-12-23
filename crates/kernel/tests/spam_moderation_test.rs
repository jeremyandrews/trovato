#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato_spam` — AI comment moderation, end to end through the real plugin.
//!
//! Drives the real WASM plugin through the real kernel path: `tap_comment_insert`
//! → the queue host function → `plugin_queue` → the v2 drain →
//! `tap_queue_worker` → the `ai-request` host function. The plugin path has no
//! stubs; the provider is a loopback stub where a test needs one.
//!
//! What matters most is the **failure posture**. With no AI provider
//! configured, classification cannot happen: the plugin leaves the comment
//! where it was and finishes the job, so a site that turned the plugin on
//! without a provider does not fill its dead letter queue. With a provider that
//! fails (a loopback stub), the plugin still leaves the comment where it was,
//! and the job survives to be retried.
//!
//! Build the plugin first:
//! `cargo build -p trovato_spam --target wasm32-wasip1 --release \
//!   && cp target/wasm32-wasip1/release/trovato_spam.wasm plugins/trovato_spam/`
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use sqlx::{PgPool, Row};

use trovato_kernel::cron::CronService;
use trovato_kernel::models::{CommentStatus, SiteConfig};
use trovato_kernel::plugin::{DbPolicy, PluginConfig, PluginInfo, PluginRuntime};
use trovato_kernel::services::ai_provider::{AiProviderService, allow_loopback_provider_for_tests};
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};

/// The plugin under test, and its `plugin_queue.plugin_name`.
const PLUGIN: &str = "trovato_spam";

/// The queue it declares.
const QUEUE: &str = "comment_moderation";

/// Stored comment statuses, as the kernel's `CommentStatus` defines them.
const STATUS_PUBLISHED: i16 = 1;
const STATUS_PENDING: i16 = 2;

/// The drain claims by `plugin_name`, so these tests would steal each other's
/// rows. Serialized at the OS-thread level, as the queue-v2 suite is.
static SERIAL: Mutex<()> = Mutex::new(());

/// The same turn against every other process on the database: the flake
/// gate's second copy of this binary drains and deletes the same
/// `trovato_spam` rows, which [`SERIAL`] never saw (its `clean_queue` took this
/// copy's job before the assertion read it). [`SERIAL`] is the in-process half.
static TURN: common::SiteLock = common::SiteLock::new("plugin:trovato_spam");

static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build test runtime")
});

fn serial<F: std::future::Future<Output = ()>>(body: F) {
    let _guard = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    // No `TestApp` here installs it, and a reqwest client needs it: alone (the
    // target's own binary, not CI's bundle), every test panicked "No provider
    // set".
    trovato_kernel::tls::install_crypto_provider();
    RT.block_on(TURN.hold_while(AI_SETTINGS.hold_while(body)));
}

/// The site wide AI providers, which every test here reads (no provider, or the
/// stub a test points at) and which other targets write: held alone for each
/// test, the lock every file that changes the AI settings shares.
static AI_SETTINGS: common::SiteLock = common::SiteLock::new("ai_settings");

/// A loopback OpenAI compatible provider. It records every request body it
/// receives, and answers each chat completion with `answer` as the model's
/// words, or with a 500 when `answer` is `None`.
async fn stub_provider(
    answer: Option<&'static str>,
) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let handler = move |axum::Json(body): axum::Json<serde_json::Value>| {
        let record = Arc::clone(&record);
        async move {
            record.lock().unwrap_or_else(|p| p.into_inner()).push(body);
            match answer {
                Some(content) => (
                    axum::http::StatusCode::OK,
                    axum::Json(serde_json::json!({
                        "model": "stub-model",
                        "choices": [{"message": {"role": "assistant", "content": content},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                    })),
                ),
                None => (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(serde_json::json!({"error": {"message": "stub failure"}})),
                ),
            }
        }
    };
    let app = axum::Router::new().route("/chat/completions", axum::routing::post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base_url = format!("http://{addr}");
    allow_loopback_provider_for_tests(&base_url);
    (base_url, seen)
}

/// Point every operation the plugin might ask for at `base_url`, the way the
/// admin AI screen stores it.
async fn point_provider_at(pool: &PgPool, base_url: &str) {
    SiteConfig::set(
        pool,
        "ai_providers",
        serde_json::json!([{
            "id": "spam-stub",
            "label": "Spam stub",
            "protocol": "open_ai_compatible",
            "base_url": base_url,
            "api_key_env": "",
            "models": [
                {"operation": "chat", "model": "stub-model"},
                {"operation": "moderation", "model": "stub-model"}
            ],
            "rate_limit_rpm": 0,
            "enabled": true,
        }]),
    )
    .await
    .expect("write ai_providers");
    SiteConfig::set(
        pool,
        "ai_defaults",
        serde_json::json!({"chat": "spam-stub", "moderation": "spam-stub"}),
    )
    .await
    .expect("write ai_defaults");
}

/// Remove the provider a test wrote.
async fn clear_providers(pool: &PgPool) {
    for key in ["ai_providers", "ai_defaults"] {
        sqlx::query("DELETE FROM site_config WHERE key = $1")
            .bind(key)
            .execute(pool)
            .await
            .expect("clear the AI provider settings");
    }
}

/// Run `body` with a stub provider configured, and remove the provider
/// afterwards even when `body` panics.
async fn with_stub_provider<F, Fut>(pool: &PgPool, answer: Option<&'static str>, body: F)
where
    F: FnOnce(Arc<Mutex<Vec<serde_json::Value>>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (base_url, seen) = stub_provider(answer).await;
    point_provider_at(pool, &base_url).await;
    let outcome = tokio::spawn(body(seen)).await;
    clear_providers(pool).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// Queue a classification job for `comment_id` the way the plugin does.
async fn queue_job(pool: &PgPool, comment_id: uuid::Uuid) {
    sqlx::query(
        "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(PLUGIN)
    .bind(QUEUE)
    .bind(serde_json::json!({
        "comment_id": comment_id,
        "body": "Buy cheap watches at example.com",
        "author_id": uuid::Uuid::nil(),
        "item_id": uuid::Uuid::now_v7(),
    }))
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await
    .expect("queue a classification job");
}

/// One runtime for the binary: each `PluginRuntime` reserves a large
/// pooling-allocator slab.
static DISPATCHER: OnceLock<Arc<TapDispatcher>> = OnceLock::new();

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

fn dispatcher() -> Arc<TapDispatcher> {
    DISPATCHER
        .get_or_init(|| {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
            runtime
                .load_plugin(&plugins_dir().join(PLUGIN))
                .unwrap_or_else(|e| {
                    panic!(
                        "failed to load '{PLUGIN}': {e:#}\n\
                         build it: cargo build -p {PLUGIN} --target wasm32-wasip1 --release \
                         && cp target/wasm32-wasip1/release/{PLUGIN}.wasm plugins/{PLUGIN}/"
                    )
                });
            let runtime = Arc::new(runtime);
            let registry = Arc::new(TapRegistry::from_plugins(&runtime));
            Arc::new(TapDispatcher::new(runtime, registry))
        })
        .clone()
}

async fn pool() -> PgPool {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string());
    let pool = PgPool::connect(&url).await.expect("connect test DB");
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run migrations");
    pool
}

/// A background `RequestState` with the services the plugin needs: a real pool
/// (for the queue push and the verdict write) and a present-but-empty AI provider
/// service, so an `ai_request` reaches provider resolution and fails there.
fn background_state(pool: &PgPool, runtime: Arc<PluginRuntime>) -> RequestState {
    let ai_providers = Some(Arc::new(AiProviderService::new(pool.clone())));
    let services =
        RequestServices::for_background(pool.clone(), ai_providers, None, reqwest::Client::new())
            .with_plugin_runtime(runtime);
    RequestState::new(UserContext::system_unloaded(), services)
}

/// A cron service as a running site builds it: the tap dispatcher and the AI
/// provider service wired in, so a worker's `ai_request` resolves a provider
/// from the site's settings (none, or the stub a test configured).
fn cron_with(pool: PgPool, disp: Arc<TapDispatcher>) -> Arc<CronService> {
    let redis = redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis client");
    let mut cron = CronService::new(redis, pool.clone());
    cron.set_tap_dispatcher(disp);
    cron.set_ai_providers(Arc::new(AiProviderService::new(pool)));
    Arc::new(cron)
}

async fn clean_queue(pool: &PgPool) {
    sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
        .bind(PLUGIN)
        .execute(pool)
        .await
        .unwrap();
}

/// Seed an item type, an item and a comment, and return the comment id.
///
/// Written with plain SQL rather than the services, because this binary builds its
/// own runtime and pool rather than using the shared `TestApp`.
async fn seed_comment(pool: &PgPool, status: i16) -> uuid::Uuid {
    // ONE fixture type for the whole file, not one per call. The name used to
    // carry a per-call suffix, which bought nothing — nothing here reads the
    // type back and the comment is found by its id — while leaving another
    // `item_type` row behind on every run, and every content type shows on
    // `/admin/structure/types` and `/admin/content/add`. This file builds its
    // own runtime rather than using `run_test`, so it has no `defer_cleanup` to
    // register with; not creating the row is better than cleaning it up.
    let item_type = "spam_test_fixture";
    let now = chrono::Utc::now().timestamp();

    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Spam Test', 'fixture', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(item_type)
    .execute(pool)
    .await
    .expect("seed item type");

    // An author that certainly exists: the first user in the table, else the nil
    // UUID's row created here.
    let author: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users ORDER BY created LIMIT 1")
        .fetch_optional(pool)
        .await
        .expect("look for a user")
        .unwrap_or(uuid::Uuid::nil());

    let item_id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, promote, sticky, fields, stage_id, language) \
         VALUES ($1, $2, 'Spam Test Item', 1, $3, $4, $4, 0, 0, '{}'::jsonb, $5, 'en')",
    )
    .bind(item_id)
    .bind(item_type)
    .bind(author)
    .bind(now)
    .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
    .execute(pool)
    .await
    .expect("seed item");

    let comment_id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO comment (id, item_id, parent_id, author_id, body, body_format, status, created, changed) \
         VALUES ($1, $2, NULL, $3, 'Buy cheap watches at example.com', 'filtered_html', $4, $5, $5)",
    )
    .bind(comment_id)
    .bind(item_id)
    .bind(author)
    .bind(status)
    .bind(now)
    .execute(pool)
    .await
    .expect("seed comment");

    comment_id
}

async fn comment_status(pool: &PgPool, id: uuid::Uuid) -> i16 {
    sqlx::query_scalar("SELECT status FROM comment WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read comment status")
}

/// The rows this plugin has queued.
async fn queued_jobs(pool: &PgPool) -> Vec<(String, serde_json::Value, i32)> {
    sqlx::query("SELECT queue_name, payload, attempts FROM plugin_queue WHERE plugin_name = $1")
        .bind(PLUGIN)
        .fetch_all(pool)
        .await
        .expect("read queue")
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("queue_name"),
                row.get::<serde_json::Value, _>("payload"),
                row.get::<i32, _>("attempts"),
            )
        })
        .collect()
}

/// A new comment is queued for classification, carrying what the classifier needs.
#[test]
fn a_new_comment_is_queued_for_classification() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let comment_id = seed_comment(&pool, STATUS_PENDING).await;
        let disp = dispatcher();
        let state = background_state(&pool, disp.runtime().clone());

        let comment = serde_json::json!({
            "id": comment_id,
            "item_id": uuid::Uuid::now_v7(),
            "author_id": uuid::Uuid::nil(),
            "body": "Buy cheap watches at example.com",
            "status": STATUS_PENDING,
        });

        let result = disp
            .dispatch_to_plugin("tap_comment_insert", &comment.to_string(), PLUGIN, state)
            .await
            .expect("the plugin implements tap_comment_insert");

        let output: serde_json::Value =
            serde_json::from_str(&result.output).expect("plugin output is JSON");
        assert_eq!(
            output.get("queued").and_then(|v| v.as_bool()),
            Some(true),
            "output was {}",
            result.output
        );

        let jobs = queued_jobs(&pool).await;
        assert_eq!(jobs.len(), 1, "one classification job, got {jobs:?}");
        let (queue_name, payload, _) = &jobs[0];
        assert_eq!(queue_name, QUEUE);
        assert_eq!(
            payload.get("comment_id").and_then(|v| v.as_str()),
            Some(comment_id.to_string().as_str()),
            "the job must name the comment it is about"
        );
        assert!(
            payload.get("body").and_then(|v| v.as_str()).is_some(),
            "the job must carry the comment body for the classifier"
        );

        clean_queue(&pool).await;
    });
}

/// The posture that matters: when the provider fails, a held comment stays
/// held and the job survives to be retried. Nothing publishes on a failure.
#[test]
fn a_pending_comment_stays_pending_when_the_provider_fails() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let comment_id = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, comment_id).await;

        let drained = pool.clone();
        with_stub_provider(&pool, None, move |seen| async move {
            let pool = drained;
            let cron = cron_with(pool.clone(), dispatcher());
            let stats = cron.drain_plugin_queues().await.expect("drain");

            assert!(
                !seen.lock().unwrap().is_empty(),
                "the classification must reach the configured provider"
            );
            assert_eq!(
                comment_status(&pool, comment_id).await,
                STATUS_PENDING,
                "with the provider failing, the comment must be left exactly where it was"
            );
            assert_eq!(
                stats.succeeded, 0,
                "a classification that could not happen is not a success: {stats:?}"
            );
            assert_eq!(stats.retried, 1, "the failed attempt is retried: {stats:?}");

            // And the work is not lost: the attempt was counted and the job is
            // still there to retry.
            let jobs = queued_jobs(&pool).await;
            assert_eq!(jobs.len(), 1, "the job must survive to be retried");
            assert!(
                jobs[0].2 >= 1,
                "the failed attempt must be counted, attempts were {}",
                jobs[0].2
            );
        })
        .await;

        clean_queue(&pool).await;
    });
}

/// The classification request sends no temperature: current Anthropic models
/// refuse any temperature with a 400, so a request carrying one fails on every
/// comment. The kernel sends none when the plugin sets none.
#[test]
fn the_classification_request_carries_no_temperature() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let comment_id = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, comment_id).await;

        let drained = pool.clone();
        with_stub_provider(&pool, Some("hold"), move |seen| async move {
            let pool = drained;
            let cron = cron_with(pool.clone(), dispatcher());
            let stats = cron.drain_plugin_queues().await.expect("drain");

            let requests = seen.lock().unwrap().clone();
            assert_eq!(
                requests.len(),
                1,
                "one classification request reaches the provider: {stats:?}"
            );
            assert!(
                requests[0].get("temperature").is_none(),
                "the classification request must carry no temperature, it was {}",
                requests[0]
            );
            assert_eq!(
                stats.succeeded, 1,
                "a hold verdict finishes the job: {stats:?}"
            );
            assert_eq!(
                comment_status(&pool, comment_id).await,
                STATUS_PENDING,
                "a hold verdict leaves the comment where it was"
            );
        })
        .await;

        clean_queue(&pool).await;
    });
}

/// With no AI provider configured, a new comment keeps the status the site
/// gives new comments, and its classification job finishes on its first
/// attempt: no retry, no dead letter. A site that turns the plugin on before it
/// configures a provider gets no queue full of failures.
#[test]
fn with_no_provider_the_job_finishes_and_the_comment_is_untouched() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;
        clear_providers(&pool).await;

        let status = CommentStatus::default_for_new_comments(&pool)
            .await
            .as_i16();
        let comment_id = seed_comment(&pool, status).await;
        let disp = dispatcher();

        // The job the plugin queues for a new comment, through its own tap.
        let comment = serde_json::json!({
            "id": comment_id,
            "item_id": uuid::Uuid::now_v7(),
            "author_id": uuid::Uuid::nil(),
            "body": "Buy cheap watches at example.com",
            "status": status,
        });
        let state = background_state(&pool, disp.runtime().clone());
        disp.dispatch_to_plugin("tap_comment_insert", &comment.to_string(), PLUGIN, state)
            .await
            .expect("the plugin implements tap_comment_insert");
        assert_eq!(queued_jobs(&pool).await.len(), 1, "the comment was queued");

        let cron = cron_with(pool.clone(), disp.clone());
        let stats = cron.drain_plugin_queues().await.expect("drain");

        assert_eq!(
            (stats.succeeded, stats.retried, stats.dead_lettered),
            (1, 0, 0),
            "with no provider the job finishes on its first attempt: {stats:?}"
        );
        let left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM plugin_queue WHERE plugin_name = $1")
                .bind(PLUGIN)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, 0, "no job is left to retry and none is dead lettered");
        assert_eq!(
            comment_status(&pool, comment_id).await,
            status,
            "the comment keeps the status it was created in"
        );

        clean_queue(&pool).await;
    });
}

/// The same for a published comment: a failed classification does not retroactively
/// hide content.
#[test]
fn a_published_comment_is_untouched_when_classification_is_unavailable() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let comment_id = seed_comment(&pool, STATUS_PUBLISHED).await;
        let disp = dispatcher();

        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(PLUGIN)
        .bind(QUEUE)
        .bind(serde_json::json!({ "comment_id": comment_id, "body": "A real remark" }))
        .bind(chrono::Utc::now().timestamp())
        .execute(&pool)
        .await
        .expect("queue a classification job");

        let cron = cron_with(pool.clone(), disp.clone());
        cron.drain_plugin_queues().await.expect("drain");

        assert_eq!(
            comment_status(&pool, comment_id).await,
            STATUS_PUBLISHED,
            "a failed classification must not unpublish anything"
        );

        clean_queue(&pool).await;
    });
}

/// A job that can never succeed is dropped rather than retried forever.
#[test]
fn a_job_with_no_comment_id_is_not_retried() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(PLUGIN)
        .bind(QUEUE)
        .bind(serde_json::json!({ "body": "orphaned job" }))
        .bind(chrono::Utc::now().timestamp())
        .execute(&pool)
        .await
        .expect("queue a malformed job");

        let cron = cron_with(pool.clone(), dispatcher());
        cron.drain_plugin_queues().await.expect("drain");

        assert!(
            queued_jobs(&pool).await.is_empty(),
            "a job that can never succeed must be dropped, not retried"
        );

        clean_queue(&pool).await;
    });
}

/// The WASM-2 claim the design rests on: a kernel table named in `db_tables` is
/// inside the plugin's effective allowlist, and nothing else is.
///
/// The plugin owns no migrations, so `comment` is in the allowlist only because the
/// manifest says so. If that were not true, the plugin would need `raw_sql = true`
/// — the wide, unchecked escape hatch — to write one column.
#[test]
fn the_manifest_puts_only_the_comment_table_in_reach() {
    let dir = plugins_dir().join(PLUGIN);
    let info = PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml"))).expect("parse manifest");
    let policy = DbPolicy::derive(&info, &dir);

    assert!(
        policy.check_table("comment").is_ok(),
        "a kernel table declared in db_tables must be reachable"
    );

    for other in ["users", "item", "site_config", "plugin_queue"] {
        assert!(
            policy.check_table(other).is_err(),
            "{other} is not declared and must be out of reach"
        );
    }

    assert!(
        policy.check_raw_sql().is_err(),
        "this plugin must not hold raw SQL: the structured update is enough, and \
         raw SQL would weaken the table guarantee"
    );
}

/// The manifest declares exactly the interfaces the flow needs, and no more.
#[test]
fn the_manifest_declares_the_interfaces_the_flow_needs() {
    let dir = plugins_dir().join(PLUGIN);
    let info = PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml"))).expect("parse manifest");
    let capabilities = info.capabilities.as_ref().expect("declared capabilities");

    for needed in ["queue", "ai-api", "db", "logging"] {
        assert!(
            capabilities.host_interfaces.iter().any(|i| i == needed),
            "{needed} is required by the classification flow"
        );
    }
    assert!(
        capabilities.ai_background,
        "the classify call happens outside a web request, so it needs the \
         background-AI capability"
    );
    assert!(
        !capabilities.host_interfaces.iter().any(|i| i == "http"),
        "the plugin makes no HTTP calls of its own"
    );
}
