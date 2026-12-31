#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato_spam` — AI comment moderation, end to end through the real plugin.
//!
//! Drives the real WASM plugin through the real kernel path: `tap_comment_insert`
//! → the queue host function → `plugin_queue` → the v2 drain →
//! `tap_queue_worker` → the `ai-request` host function. The plugin path has no
//! stubs; the provider is a loopback stub where a test needs one.
//!
//! What matters most is the **failure posture**. With a provider that fails (a
//! loopback stub), the plugin leaves the comment where it was, and the job
//! survives to be retried. A verdict that does arrive moves only the comment it
//! was reached about: not one edited since, and not one a moderator has
//! already decided on. With no AI provider at all the job finishes and the
//! comment is untouched; `fresh_install_defaults_test` proves that through a
//! comment posted on a fresh install.
//!
//! Every test runs inside [`serial`], which puts the AI settings back and
//! removes the items and comments the test seeded, whether it passed or not.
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

use trovato_kernel::content::ItemService;
use trovato_kernel::cron::CronService;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::plugin::{DbPolicy, PluginConfig, PluginInfo, PluginRuntime};
use trovato_kernel::services::ai_provider::{AiProviderService, allow_loopback_provider_for_tests};
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};

/// The plugin under test, and its `plugin_queue.plugin_name`.
const PLUGIN: &str = "trovato_spam";

/// The plugin that writes down each comment tap it hears, loaded beside it.
const RECORDER: &str = "test_comment_taps";

/// The queue it declares.
const QUEUE: &str = "comment_moderation";

/// Stored comment statuses, as the kernel's `CommentStatus` defines them.
const STATUS_PUBLISHED: i16 = 1;
const STATUS_PENDING: i16 = 2;
const STATUS_SPAM: i16 = 3;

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

fn serial<F: std::future::Future<Output = ()> + Send + 'static>(body: F) {
    let _guard = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    // No `TestApp` here installs it, and a reqwest client needs it: alone (the
    // target's own binary, not CI's bundle), every test panicked "No provider
    // set".
    trovato_kernel::tls::install_crypto_provider();
    RT.block_on(TURN.hold_while(AI_SETTINGS.hold_while(async move {
        let pool = pool().await;
        let saved = snapshot_ai_settings(&pool).await;
        // On a task of its own, so a failed assertion still reaches the
        // cleanup below before it is raised again.
        let outcome = tokio::spawn(body).await;
        restore_ai_settings(&pool, saved).await;
        remove_seeded(&pool).await;
        if let Err(error) = outcome {
            std::panic::resume_unwind(error.into_panic());
        }
    })));
}

/// The site wide AI providers, which every test here reads (no provider, or the
/// stub a test points at) and which other targets write: held alone for each
/// test, the lock every file that changes the AI settings shares.
static AI_SETTINGS: common::SiteLock = common::SiteLock::new("ai_settings");

/// The default tenant's AI settings rows a test may overwrite, so they are put
/// back exactly as they were. Another tenant's rows are never touched.
const AI_KEYS: [&str; 2] = ["ai_providers", "ai_defaults"];

async fn snapshot_ai_settings(pool: &PgPool) -> Vec<(&'static str, Option<serde_json::Value>)> {
    let mut saved = Vec::new();
    for key in AI_KEYS {
        saved.push((
            key,
            SiteConfig::get(pool, key).await.expect("read AI settings"),
        ));
    }
    saved
}

async fn restore_ai_settings(pool: &PgPool, saved: Vec<(&'static str, Option<serde_json::Value>)>) {
    for (key, value) in saved {
        match value {
            Some(value) => SiteConfig::set(pool, key, value)
                .await
                .expect("restore AI settings"),
            None => {
                sqlx::query("DELETE FROM site_config WHERE key = $1 AND tenant_id = $2")
                    .bind(key)
                    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                    .execute(pool)
                    .await
                    .expect("remove the AI settings a test wrote");
            }
        }
    }
}

/// Every `(comment, item)` pair [`seed_comment`] created, removed by [`serial`]
/// when the test ends, passed or failed.
static SEEDED: Mutex<Vec<(uuid::Uuid, uuid::Uuid)>> = Mutex::new(Vec::new());

async fn remove_seeded(pool: &PgPool) {
    let seeded = std::mem::take(&mut *SEEDED.lock().unwrap_or_else(|p| p.into_inner()));
    let (comments, items): (Vec<uuid::Uuid>, Vec<uuid::Uuid>) = seeded.into_iter().unzip();
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(&comments)
        .execute(pool)
        .await
        .expect("remove seeded comments");
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(&items)
        .execute(pool)
        .await
        .expect("remove seeded items");
    sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
        .bind(&items)
        .execute(pool)
        .await
        .expect("remove the seeded items' search queue rows");
    clean_queue(pool).await;
}

/// A loopback OpenAI compatible provider. It records every request body it
/// receives, and answers each chat completion with `answer` as the model's
/// words, or with a 500 when `answer` is `None`. Abort the returned task to
/// close its listener.
async fn stub_provider(
    answer: Option<&'static str>,
) -> (
    String,
    Arc<Mutex<Vec<serde_json::Value>>>,
    tokio::task::JoinHandle<()>,
) {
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
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base_url = format!("http://{addr}");
    allow_loopback_provider_for_tests(&base_url);
    (base_url, seen, server)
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

/// Run `body` with a stub provider configured, and stop the stub afterwards
/// even when `body` panics. [`serial`] puts the AI settings back.
async fn with_stub_provider<F, Fut>(pool: &PgPool, answer: Option<&'static str>, body: F)
where
    F: FnOnce(Arc<Mutex<Vec<serde_json::Value>>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (base_url, seen, server) = stub_provider(answer).await;
    point_provider_at(pool, &base_url).await;
    let outcome = tokio::spawn(body(seen)).await;
    server.abort();
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// Queue a classification job for `comment_id` the way the plugin does, for a
/// comment created in `status_at_insert` with [`SEEDED_BODY`].
async fn queue_job(pool: &PgPool, comment_id: uuid::Uuid, status_at_insert: i16) {
    sqlx::query(
        "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(PLUGIN)
    .bind(QUEUE)
    .bind(serde_json::json!({
        "comment_id": comment_id,
        "body": SEEDED_BODY,
        "author_id": uuid::Uuid::nil(),
        "item_id": uuid::Uuid::now_v7(),
        "status_at_insert": status_at_insert,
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
            for name in [PLUGIN, RECORDER] {
                runtime
                    .load_plugin(&plugins_dir().join(name))
                    .unwrap_or_else(|e| {
                        panic!(
                            "failed to load '{name}': {e:#}\n\
                             build it: ./scripts/ci-build-plugins.sh"
                        )
                    });
            }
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
    // What enabling the plugin runs: its worker's account may moderate.
    sqlx::raw_sql(include_str!(
        "../../../plugins/trovato_spam/migrations/001_system_moderates_comments.sql"
    ))
    .execute(&pool)
    .await
    .expect("run the plugin's migration");
    pool
}

/// The item service as a running site has it, over the test's plugins.
fn items(pool: &PgPool, disp: &Arc<TapDispatcher>) -> Arc<ItemService> {
    let services =
        RequestServices::for_background(pool.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(disp.runtime().clone());
    Arc::new(ItemService::new(
        pool.clone(),
        Arc::clone(disp),
        services,
        std::time::Duration::from_secs(60),
        Default::default(),
    ))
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
    cron.set_item_service(items(&pool, &disp));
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

/// The body every seeded comment, and the job queued for it, carries.
const SEEDED_BODY: &str = "Buy cheap watches at example.com";

/// Seed an item type, an item and a comment, and return the comment id. The
/// item and comment are removed when the test ends (see [`remove_seeded`]).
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
    SEEDED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push((comment_id, item_id));
    common::comments::Seed {
        id: comment_id,
        format: "filtered_html",
        status,
        created: now,
        ..common::comments::Seed::new(item_id, author, SEEDED_BODY)
    }
    .store(pool)
    .await;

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
        queue_job(&pool, comment_id, STATUS_PENDING).await;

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
        queue_job(&pool, comment_id, STATUS_PENDING).await;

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

/// Change a seeded comment the way a person would, between the job being
/// queued and the verdict arriving: a save that writes a revision.
async fn set_comment(pool: &PgPool, id: uuid::Uuid, column_value: (&str, serde_json::Value)) {
    let set = match column_value.0 {
        "body" => "fields = jsonb_set(fields, '{body,value}', $2)",
        "status" => "status = ($2)::int::smallint",
        other => panic!("not a change this file makes: {other}"),
    };
    let revision = uuid::Uuid::now_v7();
    for sql in [
        format!("UPDATE item SET {set} WHERE id = $1 AND $3::uuid IS NOT NULL"),
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
         tenant_id) SELECT $3, id, author_id, title, status, fields, changed, tenant_id \
         FROM item WHERE id = $1 AND $2::jsonb IS NOT NULL"
            .to_string(),
        "UPDATE item SET current_revision_id = $3 WHERE id = $1 AND $2::jsonb IS NOT NULL"
            .to_string(),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(&column_value.1)
            .bind(revision)
            .execute(pool)
            .await
            .expect("change the comment");
    }
}

/// A verdict is about the text that was classified. A pending comment its
/// author edits after it was queued is not published on the verdict for its
/// earlier text; one left as it was is.
#[test]
fn a_publish_verdict_does_not_publish_a_comment_edited_since_it_was_queued() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let untouched = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, untouched, STATUS_PENDING).await;
        let edited = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, edited, STATUS_PENDING).await;
        set_comment(
            &pool,
            edited,
            ("body", serde_json::json!("Now with a link to a casino")),
        )
        .await;

        let drained = pool.clone();
        with_stub_provider(&pool, Some("publish"), move |_| async move {
            let pool = drained;
            let stats = cron_with(pool.clone(), dispatcher())
                .drain_plugin_queues()
                .await
                .expect("drain");
            assert_eq!(stats.succeeded, 2, "both verdicts arrive: {stats:?}");
            assert_eq!(
                comment_status(&pool, untouched).await,
                STATUS_PUBLISHED,
                "the comment the verdict was about is published"
            );
            assert_eq!(
                comment_status(&pool, edited).await,
                STATUS_PENDING,
                "an edited comment waits for a human, not for a verdict on other text"
            );
        })
        .await;
    });
}

/// What the recording plugin heard about comment `id`, and forgets.
async fn heard(pool: &PgPool, id: uuid::Uuid) -> Vec<serde_json::Value> {
    let key = format!("plugin.{RECORDER}.c.{}", id.simple());
    let raw = SiteConfig::get(pool, &key)
        .await
        .expect("read what it heard");
    sqlx::query("DELETE FROM site_config WHERE key = $1")
        .bind(&key)
        .execute(pool)
        .await
        .expect("forget it");
    match raw {
        Some(serde_json::Value::String(raw)) => serde_json::from_str(&raw).expect("JSON"),
        Some(serde_json::Value::Array(calls)) => calls,
        _ => Vec::new(),
    }
}

/// The `public` count of the item comment `id` is on, and whether the item
/// waits for the static search index.
async fn host_state(pool: &PgPool, id: uuid::Uuid) -> (i64, bool) {
    sqlx::query_as(
        "SELECT COALESCE((SELECT a.value FROM item_aggregate a WHERE a.name = 'comments' \
                  AND a.key = i.host_id::text AND a.scope = 'public'), 0), \
                EXISTS (SELECT 1 FROM search_index_queue q WHERE q.item_id = i.host_id) \
         FROM item i WHERE i.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("the comment's item")
}

/// A verdict is saved as any change of a comment is: the other plugins hear
/// `tap_comment_update`, the item's count moves, the item (never the comment)
/// is queued for the search index, and the comment gains a revision. One about
/// a comment moderated or edited since does none of it.
#[test]
fn a_verdict_is_a_comment_update_like_any_other() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let judged = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, judged, STATUS_PENDING).await;
        let edited = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, edited, STATUS_PENDING).await;
        set_comment(&pool, edited, ("body", serde_json::json!("Another text"))).await;
        sqlx::query(
            "DELETE FROM search_index_queue WHERE item_id IN \
             (SELECT host_id FROM item WHERE id = ANY($1))",
        )
        .bind(vec![judged, edited])
        .execute(&pool)
        .await
        .expect("nothing waits yet");
        assert_eq!(host_state(&pool, judged).await, (0, false));

        let drained = pool.clone();
        with_stub_provider(&pool, Some("publish"), move |_| async move {
            let pool = drained;
            cron_with(pool.clone(), dispatcher())
                .drain_plugin_queues()
                .await
                .expect("drain");
            assert_eq!(comment_status(&pool, judged).await, STATUS_PUBLISHED);
            let calls = heard(&pool, judged).await;
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert_eq!(calls[0]["tap"], "update", "{calls:?}");
            assert_eq!(calls[0]["payload"]["status"], STATUS_PUBLISHED);
            assert_eq!(host_state(&pool, judged).await, (1, true));
            let queued: i64 =
                sqlx::query_scalar("SELECT count(*) FROM search_index_queue WHERE item_id = $1")
                    .bind(judged)
                    .fetch_one(&pool)
                    .await
                    .expect("read the queue");
            assert_eq!(queued, 0, "a comment is no page of its own");
            let revisions = |id: uuid::Uuid| {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM item_revision WHERE item_id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
            };
            assert_eq!(revisions(judged).await.expect("count"), 2);

            assert_eq!(comment_status(&pool, edited).await, STATUS_PENDING);
            assert!(heard(&pool, edited).await.is_empty(), "nothing was saved");
            assert_eq!(host_state(&pool, edited).await, (0, false));
            assert_eq!(
                revisions(edited).await.expect("count"),
                2,
                "seeded and edited"
            );
        })
        .await;
    });
}

/// A spam verdict that arrives after a moderator approved the pending comment
/// does not take the approval back; one for a comment still pending applies.
#[test]
fn a_late_spam_verdict_does_not_reverse_a_moderator_approval() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;

        let waiting = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, waiting, STATUS_PENDING).await;
        let approved = seed_comment(&pool, STATUS_PENDING).await;
        queue_job(&pool, approved, STATUS_PENDING).await;
        set_comment(
            &pool,
            approved,
            ("status", serde_json::json!(STATUS_PUBLISHED)),
        )
        .await;

        let drained = pool.clone();
        with_stub_provider(&pool, Some("spam"), move |_| async move {
            let pool = drained;
            let stats = cron_with(pool.clone(), dispatcher())
                .drain_plugin_queues()
                .await
                .expect("drain");
            assert_eq!(stats.succeeded, 2, "both verdicts arrive: {stats:?}");
            assert_eq!(
                comment_status(&pool, waiting).await,
                STATUS_SPAM,
                "a pending comment is marked spam"
            );
            assert_eq!(
                comment_status(&pool, approved).await,
                STATUS_PUBLISHED,
                "a moderator's approval stands"
            );
        })
        .await;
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

/// The plugin reaches no table: it reads a comment and writes its verdict
/// through the item service, with the guard that a save names the revision read.
#[test]
fn the_manifest_puts_no_table_in_reach() {
    let dir = plugins_dir().join(PLUGIN);
    let info = PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml"))).expect("parse manifest");
    let policy = DbPolicy::derive(&info, &dir);

    for table in ["comment", "users", "item", "site_config", "plugin_queue"] {
        assert!(
            policy.check_table(table).is_err(),
            "{table} is not declared and must be out of reach"
        );
    }
    assert!(
        policy.check_raw_sql().is_err(),
        "this plugin must not hold raw SQL"
    );
}

/// The manifest declares exactly the interfaces the flow needs, and no more.
#[test]
fn the_manifest_declares_the_interfaces_the_flow_needs() {
    let dir = plugins_dir().join(PLUGIN);
    let info = PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml"))).expect("parse manifest");
    let capabilities = info.capabilities.as_ref().expect("declared capabilities");

    for needed in ["queue", "ai-api", "item-api", "logging"] {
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
        capabilities.item_background,
        "the verdict is saved outside a web request too"
    );
    for refused in ["http", "db"] {
        assert!(
            !capabilities.host_interfaces.iter().any(|i| i == refused),
            "the plugin has no use for {refused}"
        );
    }
}

/// What a comment's type adds and everybody is shown is judged with the
/// comment: an advertisement there reaches the classifier, a field only some
/// roles see does not, nor a link the kernel says a visitor is not shown, and
/// one put there after the job was queued is not published on a verdict about
/// other text.
#[test]
fn the_fields_everybody_sees_are_judged_with_the_comment() {
    serial(async {
        let pool = pool().await;
        clean_queue(&pool).await;
        let disp = dispatcher();
        let mut made = Vec::new();
        let hidden = uuid::Uuid::now_v7();
        for place in [
            serde_json::json!("Casino at example.com"),
            serde_json::Value::Null,
        ] {
            let id = seed_comment(&pool, STATUS_PENDING).await;
            let mut fields = serde_json::json!({
                "note": { "value": "Loans at example.org", "format": "filtered_html" },
                "mood": "kept from most",
                "links": [
                    { "target_item": hidden, "title": "Merger with Acme" },
                    { "target_item": uuid::Uuid::now_v7(), "title": "Open to all" },
                ],
                "near": hidden,
            });
            if !place.is_null() {
                fields["place"] = place.clone();
            }
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(id)
                .bind(&fields)
                .execute(&pool)
                .await
                .expect("give the comment its fields");
            let comment = serde_json::json!({
                "id": id, "item_id": uuid::Uuid::now_v7(), "author_id": uuid::Uuid::nil(),
                "body": SEEDED_BODY, "status": STATUS_PENDING, "fields": fields,
                "public_fields": {
                    "note": fields["note"], "place": place, "links": [{ "title": "Open to all" }],
                },
            });
            let state = background_state(&pool, disp.runtime().clone());
            disp.dispatch_to_plugin("tap_comment_insert", &comment.to_string(), PLUGIN, state)
                .await
                .expect("the plugin implements tap_comment_insert");
            made.push(id);
        }
        // The second comment is given its advertisement after it was queued.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(made[1])
            .bind(serde_json::json!({ "place": "Pills at example.net" }))
            .execute(&pool)
            .await
            .expect("add to the comment");
        let jobs = serde_json::json!(queued_jobs(&pool).await).to_string();
        assert!(jobs.contains("Casino") && jobs.contains("Loans"), "{jobs}");
        assert!(jobs.contains("Open to all"), "{jobs}");
        for kept in ["kept from most", "Merger", &hidden.to_string()] {
            assert!(!jobs.contains(kept), "{kept}: {jobs}");
        }

        let drained = pool.clone();
        with_stub_provider(&pool, Some("publish"), move |seen| async move {
            let pool = drained;
            cron_with(pool.clone(), dispatcher())
                .drain_plugin_queues()
                .await
                .expect("drain");
            let asked = serde_json::json!(*seen.lock().unwrap()).to_string();
            assert!(
                asked.contains("Casino") && asked.contains("Loans"),
                "{asked}"
            );
            for kept in ["kept from most", "Merger", &hidden.to_string()] {
                assert!(!asked.contains(kept), "{kept}: {asked}");
            }
            assert_eq!(comment_status(&pool, made[0]).await, STATUS_PUBLISHED);
            assert_eq!(
                comment_status(&pool, made[1]).await,
                STATUS_PENDING,
                "what was added since was not judged"
            );
        })
        .await;
    });
}
