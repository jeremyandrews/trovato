#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Embedding writes belong to the `trovato_semantic` plugin (B359e).
//!
//! With the plugin off (the shared app loads no plugin) a site does no
//! embedding work: a save queues nothing, writes no embedding or state row,
//! and a cron tick makes no call to the AI provider. With the plugin on, a
//! save marks the item `pending` and queues a job, the plugin queue's drain
//! embeds it through the `ai-request` host call and stores the vector with
//! `db.store-embedding`, and the cron sweep and the admin backfill fill the
//! items that have none.
//!
//! The write path needs pgvector, which a stock Postgres does not have, so
//! the plugin tests run both ways: with pgvector they check the whole chain,
//! and without it they check that nothing is queued and nothing is sent to
//! the provider. Build the plugin first with `./scripts/ci-build-plugins.sh`.
//!
//! These tests replace the kernel's old `embed_async_test` (the producer, the
//! native drain, coalescing, retry and dead letter, backfill and the deleted
//! item case), which exercised code that is now the plugin's.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use axum::routing::post;
use common::{TestApp, run_test, shared_app};
use serde_json::json;
use trovato_kernel::cron::CronResult;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item, SiteConfig};
use trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Serializes the tests: they share the AI provider configuration and the
/// plugin's queue. The turn is held across processes, and shared by every test
/// file that changes the AI settings (`SiteLock` "ai_settings").
static SERIAL: common::SiteLock = common::SiteLock::new("ai_settings");

/// Take this file's turn with the plugin's queue and tables, and put back,
/// when the test ends, the plugin's rows as the turn found them.
///
/// The cron sweep and the backfill reach every item in the database, not only
/// the test's own: on a database holding other targets' items they queue
/// embed jobs and write state rows for all of them, and a drain embeds them.
/// Left behind, those jobs are served by the next test's drain, which then
/// counts provider calls it did not cause and may run out of budget before
/// its own item (B575k). The lock is held until the rows are put back.
async fn serial_turn(app: &TestApp) {
    SERIAL.hold().await;
    for key in [SWEEP_CURSOR, BACKFILL_CURSOR] {
        preserve_config(app, key).await;
    }
    let found = PluginRows::park(app).await;
    let db = app.db.clone();
    common::defer_cleanup(move || async move { found.restore(&db).await });
}

/// The plugin's rows a test could disturb, as they stood before it: every
/// queued job of the plugin, every embedding state row, and every embedding
/// under the stub's model, the only model the stub provider writes. Each is a
/// JSON array of whole rows. `None` where the table does not exist.
struct PluginRows {
    jobs: serde_json::Value,
    states: Option<serde_json::Value>,
    embeddings: Option<serde_json::Value>,
}

impl PluginRows {
    /// Record the rows and take the plugin's queued jobs out of the queue, so
    /// the test's drain serves only jobs the test queued.
    async fn park(app: &TestApp) -> Self {
        let jobs = sqlx::query_scalar(
            "SELECT COALESCE(jsonb_agg(to_jsonb(q)), '[]'::jsonb) FROM plugin_queue q \
             WHERE plugin_name = $1",
        )
        .bind(PLUGIN)
        .fetch_one(&app.db)
        .await
        .unwrap();
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(PLUGIN)
            .execute(&app.db)
            .await
            .unwrap();
        let states = if table_exists(app, "item_embed_state").await {
            Some(
                sqlx::query_scalar(
                    "SELECT COALESCE(jsonb_agg(to_jsonb(s)), '[]'::jsonb) FROM item_embed_state s",
                )
                .fetch_one(&app.db)
                .await
                .unwrap(),
            )
        } else {
            None
        };
        let embeddings = if table_exists(app, "item_embeddings").await {
            Some(
                sqlx::query_scalar(
                    "SELECT COALESCE(jsonb_agg(to_jsonb(e)), '[]'::jsonb) FROM item_embeddings e \
                     WHERE model = $1",
                )
                .bind(MODEL)
                .fetch_one(&app.db)
                .await
                .unwrap(),
            )
        } else {
            None
        };
        Self {
            jobs,
            states,
            embeddings,
        }
    }

    /// Put every recorded row back exactly, and remove the plugin's jobs,
    /// state rows and stub model embeddings the test added.
    async fn restore(self, db: &sqlx::PgPool) {
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(PLUGIN)
            .execute(db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO plugin_queue \
             SELECT * FROM jsonb_populate_recordset(NULL::plugin_queue, $1)",
        )
        .bind(&self.jobs)
        .execute(db)
        .await
        .unwrap();
        if let Some(embeddings) = self.embeddings {
            sqlx::query("DELETE FROM item_embeddings WHERE model = $1")
                .bind(MODEL)
                .execute(db)
                .await
                .unwrap();
            // An item deleted meanwhile took its embeddings with it.
            sqlx::query(
                "INSERT INTO item_embeddings \
                 SELECT e.* FROM jsonb_populate_recordset(NULL::item_embeddings, $1) e \
                 WHERE EXISTS (SELECT 1 FROM item WHERE item.id = e.item_id)",
            )
            .bind(&embeddings)
            .execute(db)
            .await
            .unwrap();
        }
        if let Some(states) = self.states {
            sqlx::query(
                "DELETE FROM item_embed_state WHERE item_key NOT IN \
                 (SELECT item_key FROM jsonb_populate_recordset(NULL::item_embed_state, $1))",
            )
            .bind(&states)
            .execute(db)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO item_embed_state \
                 SELECT * FROM jsonb_populate_recordset(NULL::item_embed_state, $1) \
                 ON CONFLICT (item_key) DO UPDATE SET state = EXCLUDED.state, \
                 model = EXCLUDED.model, content_hash = EXCLUDED.content_hash, \
                 embedded_at = EXCLUDED.embedded_at, last_error = EXCLUDED.last_error, \
                 updated_at = EXCLUDED.updated_at, tenant_id = EXCLUDED.tenant_id",
            )
            .bind(&states)
            .execute(db)
            .await
            .unwrap();
        }
    }
}

/// The plugin's name, which is also its queue owner.
const PLUGIN: &str = "trovato_semantic";

/// The model the stub provider answers with.
const MODEL: &str = "stub-embed";

/// A loopback embeddings provider. `fail` makes it answer 500. Returns its
/// base URL and the count of embedding requests it has served.
async fn stub_provider(fail: bool) -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let handler = move || {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            if fail {
                (StatusCode::INTERNAL_SERVER_ERROR, "{}".to_string())
            } else {
                (
                    StatusCode::OK,
                    json!({
                        "object": "list",
                        "model": MODEL,
                        "data": [{"index": 0, "embedding": [1.0, 0.0, 0.0]}],
                        "usage": {"prompt_tokens": 1, "total_tokens": 1}
                    })
                    .to_string(),
                )
            }
        }
    };
    let app = axum::Router::new().route("/embeddings", post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), hits)
}

/// Put `config` back as it is now when the test ends.
async fn preserve_config(app: &TestApp, key: &'static str) {
    let old = SiteConfig::get(&app.db, key).await.unwrap();
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        match old {
            Some(value) => SiteConfig::set(&db, key, value).await.unwrap(),
            None => {
                SiteConfig::delete(&db, key).await.unwrap();
            }
        }
    });
}

/// Point the embedding provider at a stub for this test.
async fn use_provider(app: &TestApp, base: &str) {
    for key in ["ai_providers", "ai_defaults", "ai_switch"] {
        preserve_config(app, key).await;
    }
    allow_loopback_provider_for_tests(base);
    SiteConfig::set(
        &app.db,
        "ai_providers",
        json!([{"id": "b359e", "label": "Stub", "protocol": "open_ai_compatible",
                "base_url": base, "api_key_env": "",
                "models": [{"operation": "embedding", "model": MODEL}],
                "rate_limit_rpm": 0, "enabled": true}]),
    )
    .await
    .unwrap();
    SiteConfig::set(&app.db, "ai_defaults", json!({"embedding": "b359e"}))
        .await
        .unwrap();
    SiteConfig::delete(&app.db, "ai_switch").await.unwrap();
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Save a page through the item service, as an editor does, and remove it
/// (with its queue rows) when the test ends.
async fn save_page(app: &TestApp, title: &str) -> Uuid {
    let user = admin();
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".into(),
                title: title.to_string(),
                author_id: user.id,
                status: Some(1),
                fields: Some(json!({"body": {"value": format!("{title} body")}})),
                stage_id: Some(LIVE_STAGE_ID),
                promote: None,
                sticky: None,
                language: None,
                log: None,
            },
            &user,
        )
        .await
        .unwrap();
    forget_on_exit(app, item.id);
    item.id
}

/// Remove an item and every queue row naming it when the test ends.
fn forget_on_exit(app: &TestApp, id: Uuid) {
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM plugin_queue WHERE payload->>'item_id' = $1")
            .bind(id.to_string())
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await
            .unwrap();
    });
}

/// The queue rows naming `id`, as `(plugin_name, status)`.
async fn jobs_for(app: &TestApp, id: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT plugin_name, status FROM plugin_queue WHERE payload->>'item_id' = $1")
        .bind(id.to_string())
        .fetch_all(&app.db)
        .await
        .unwrap()
}

async fn table_exists(app: &TestApp, table: &str) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT to_regclass($1) IS NOT NULL")
        .bind(table)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The embedding rows of `id`, zero where the table does not exist.
async fn embeddings_of(app: &TestApp, id: Uuid) -> i64 {
    if !table_exists(app, "item_embeddings").await {
        return 0;
    }
    sqlx::query_scalar("SELECT count(*) FROM item_embeddings WHERE item_id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The state row of `id`, `None` where there is none or no table.
async fn state_of(app: &TestApp, id: Uuid) -> Option<(String, Option<String>)> {
    if !table_exists(app, "item_embed_state").await {
        return None;
    }
    common::semantic::embed_status(&app.db, id).await
}

/// Make every ready job of the plugin due now, then drain the plugin queues.
async fn drain(app: &TestApp) {
    sqlx::query("UPDATE plugin_queue SET next_attempt_at = 0 WHERE plugin_name = $1")
        .bind(PLUGIN)
        .execute(&app.db)
        .await
        .unwrap();
    app.state.cron().drain_plugin_queues().await.unwrap();
}

/// Run a whole cron tick, waiting out another run's lock.
async fn cron_tick(app: &TestApp) {
    for _ in 0..60 {
        match app.state.cron().run().await {
            CronResult::Skipped => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            CronResult::Completed { .. } => return,
            CronResult::Failed(error) => panic!("cron failed: {error}"),
        }
    }
    panic!("cron never ran");
}

/// Where the plugin's variable holding the sweep's place is stored.
const SWEEP_CURSOR: &str = "plugin.trovato_semantic.trovato_semantic_sweep_cursor";

/// Where the plugin's variable holding the backfill's place is stored.
const BACKFILL_CURSOR: &str = "plugin.trovato_semantic.trovato_semantic_backfill_cursor";

/// Forget the sweep's place, so its next tick starts at the newest items.
async fn reset_sweep(app: &TestApp) {
    SiteConfig::delete(&app.db, SWEEP_CURSOR).await.unwrap();
}

/// Forget the backfill's place, so it starts at the newest items. A backfill
/// that stopped at the end of a short page keeps that page's offset, and the
/// next one then reads only the oldest items, never the test's own.
async fn reset_backfill(app: &TestApp) {
    SiteConfig::delete(&app.db, BACKFILL_CURSOR).await.unwrap();
}

// ── The plugin off ───────────────────────────────────────────────────────────

/// A site that has not enabled the plugin does no embedding work: a save
/// queues no job and writes no state or embedding row, and a cron tick sends
/// nothing to the AI provider, though one is configured.
#[test]
fn with_the_plugin_off_nothing_embeds_on_save_or_cron() {
    run_test(async {
        let app = shared_app().await;
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;

        let id = save_page(app, &format!("b359e off {}", Uuid::now_v7().simple())).await;
        // Nothing is queued or recorded even for a moment: a job queued and
        // dropped before the ticks would hide the work.
        assert!(
            jobs_for(app, id).await.is_empty(),
            "no job right after the save"
        );
        assert_eq!(
            state_of(app, id).await,
            None,
            "no state right after the save"
        );
        cron_tick(app).await;
        // A second tick, in case the first only queued.
        cron_tick(app).await;

        assert!(
            jobs_for(app, id).await.is_empty(),
            "a save with the plugin off queues no embed job"
        );
        assert_eq!(state_of(app, id).await, None, "no embedding state row");
        assert_eq!(embeddings_of(app, id).await, 0, "no embedding row");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "no embedding request reaches the provider"
        );
    });
}

// ── The plugin on ────────────────────────────────────────────────────────────

/// Saving an item queues its embed job and marks it pending; the drain embeds
/// it and the state becomes indexed. Without pgvector there is nowhere to
/// store a vector, so nothing is queued and the provider is never asked.
#[test]
fn a_save_queues_the_embedding_and_the_drain_writes_it() {
    run_test(async {
        let app = common::semantic::app();
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;
        let vector = common::semantic::pgvector_available(&app.db).await;

        let id = save_page(app, &format!("b359e save {}", Uuid::now_v7().simple())).await;
        if !vector {
            println!("pgvector unavailable: checking that nothing is queued");
            assert!(jobs_for(app, id).await.is_empty());
            drain(app).await;
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            return;
        }

        let queued = jobs_for(app, id).await;
        assert_eq!(queued, vec![(PLUGIN.to_string(), "ready".to_string())]);
        let (state, _) = state_of(app, id).await.expect("a state row");
        assert_eq!(state, "pending");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the save never waits on the provider"
        );

        drain(app).await;

        assert_eq!(embeddings_of(app, id).await, 1, "the vector is stored");
        let (state, model) = state_of(app, id).await.expect("a state row");
        assert_eq!(state, "indexed");
        assert_eq!(model.as_deref(), Some(MODEL));
        assert!(jobs_for(app, id).await.is_empty(), "the job is consumed");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    });
}

/// A job whose item changed after it was queued is dropped without a provider
/// call; the newer save's job embeds the current text.
#[test]
fn a_superseded_job_is_dropped_without_a_provider_call() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;

        let id = save_page(app, &format!("b359e stale {}", Uuid::now_v7().simple())).await;
        sqlx::query("DELETE FROM plugin_queue WHERE payload->>'item_id' = $1")
            .bind(id.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, 'embed', $2, 0)",
        )
        .bind(PLUGIN)
        .bind(json!({"item_id": id, "content_hash": "not the current hash"}))
        .execute(&app.db)
        .await
        .unwrap();

        drain(app).await;

        assert!(
            jobs_for(app, id).await.is_empty(),
            "the stale job is consumed"
        );
        assert_eq!(embeddings_of(app, id).await, 0);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    });
}

/// A job for an item that is gone is consumed without a provider call.
#[test]
fn a_job_for_a_deleted_item_is_dropped() {
    run_test(async {
        let app = common::semantic::app();
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;
        let gone = Uuid::now_v7();
        forget_on_exit(app, gone);
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, 'embed', $2, 0)",
        )
        .bind(PLUGIN)
        .bind(json!({"item_id": gone, "content_hash": "x"}))
        .execute(&app.db)
        .await
        .unwrap();

        drain(app).await;

        assert!(jobs_for(app, gone).await.is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    });
}

/// A provider that fails fails the job; the queue retries it and finally dead
/// letters it, and the item's state shows the failure.
#[test]
fn a_provider_failure_dead_letters_and_marks_the_item_failed() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        serial_turn(app).await;
        let (base, hits) = stub_provider(true).await;
        use_provider(app, &base).await;

        let id = save_page(app, &format!("b359e fail {}", Uuid::now_v7().simple())).await;
        sqlx::query("UPDATE plugin_queue SET max_attempts = 2 WHERE payload->>'item_id' = $1")
            .bind(id.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        for _ in 0..4 {
            drain(app).await;
        }

        let jobs = jobs_for(app, id).await;
        assert_eq!(jobs, vec![(PLUGIN.to_string(), "dead".to_string())]);
        let (state, _) = state_of(app, id).await.expect("a state row");
        assert_eq!(state, "failed");
        assert_eq!(embeddings_of(app, id).await, 0);
        assert!(hits.load(Ordering::SeqCst) >= 2, "the job was retried");
    });
}

/// With the AI feature off the item stays pending and the job is consumed:
/// a missing setting is not a failure.
#[test]
fn with_ai_search_off_the_item_stays_pending() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;
        SiteConfig::set(&app.db, "ai_switch", json!({"features_off": ["search"]}))
            .await
            .unwrap();

        let id = save_page(
            app,
            &format!("b359e off-switch {}", Uuid::now_v7().simple()),
        )
        .await;
        drain(app).await;

        assert!(jobs_for(app, id).await.is_empty(), "the job is consumed");
        let (state, _) = state_of(app, id).await.expect("a state row");
        assert_eq!(state, "pending");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    });
}

/// The cron sweep queues an item the plugin has never seen (saved before it
/// was enabled), and the drain then embeds it.
#[test]
fn the_cron_sweep_fills_an_item_with_no_embedding() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;

        // Written straight to the table: no tap runs, as for an item that
        // predates the plugin.
        let item = Item::create(
            &app.db,
            CreateItem {
                item_type: "page".into(),
                title: format!("b359e sweep {}", Uuid::now_v7().simple()),
                author_id: Uuid::nil(),
                status: Some(1),
                fields: None,
                stage_id: Some(LIVE_STAGE_ID),
                promote: None,
                sticky: None,
                language: None,
                log: None,
            },
        )
        .await
        .unwrap();
        forget_on_exit(app, item.id);
        assert_eq!(state_of(app, item.id).await, None);

        reset_sweep(app).await;
        let outcome = app
            .state
            .cron()
            .dispatch_background_tap("tap_cron", PLUGIN, "{}")
            .await
            .expect("a dispatcher");
        println!("{outcome:?}");
        let (state, _) = state_of(app, item.id)
            .await
            .expect("the sweep saw the item");
        assert_eq!(state, "pending");
        assert_eq!(jobs_for(app, item.id).await.len(), 1);

        // A pending item whose job is gone (lost, or consumed with no provider)
        // is queued again once its row is an hour old, and not before.
        sqlx::query("DELETE FROM plugin_queue WHERE payload->>'item_id' = $1")
            .bind(item.id.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        reset_sweep(app).await;
        app.state
            .cron()
            .dispatch_background_tap("tap_cron", PLUGIN, "{}")
            .await
            .expect("a dispatcher");
        assert!(
            jobs_for(app, item.id).await.is_empty(),
            "a fresh pending row is left alone"
        );
        sqlx::query(
            "UPDATE item_embed_state SET updated_at = updated_at - 7200 WHERE item_key = $1",
        )
        .bind(item.id.to_string())
        .execute(&app.db)
        .await
        .unwrap();
        reset_sweep(app).await;
        app.state
            .cron()
            .dispatch_background_tap("tap_cron", PLUGIN, "{}")
            .await
            .expect("a dispatcher");
        assert_eq!(
            jobs_for(app, item.id).await.len(),
            1,
            "a stale pending row is queued again"
        );

        drain(app).await;
        let (state, model) = state_of(app, item.id).await.expect("a state row");
        assert_eq!(state, "indexed");
        assert_eq!(model.as_deref(), Some(MODEL));
        assert_eq!(embeddings_of(app, item.id).await, 1);
        assert!(hits.load(Ordering::SeqCst) >= 1);
    });
}

/// The sweep embeds again an item whose embedding was made of less than it says:
/// while a plugin that guards fields is missing every field is hidden, so an
/// item embedded then is its title alone (B663). One that is a title and no
/// more, which is what every item looks like meanwhile, is left as it is.
#[test]
fn the_cron_sweep_embeds_again_what_was_hidden() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        serial_turn(app).await;
        let (base, _) = stub_provider(false).await;
        use_provider(app, &base).await;
        let whole = save_page(app, &format!("b663 whole {}", Uuid::now_v7().simple())).await;
        let bare = save_page(app, &format!("b663 bare {}", Uuid::now_v7().simple())).await;
        sqlx::query("UPDATE item SET fields = '{}' WHERE id = $1")
            .bind(bare)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(bare);
        drain(app).await;
        let hash = async |id: Uuid| -> Option<String> {
            sqlx::query_scalar("SELECT content_hash FROM item_embed_state WHERE item_key = $1")
                .bind(id.to_string())
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let sweep = async || {
            reset_sweep(app).await;
            app.state
                .cron()
                .dispatch_background_tap("tap_cron", PLUGIN, "{}")
                .await
                .expect("a dispatcher");
        };
        let made = hash(whole).await;
        sweep().await;
        assert!(jobs_for(app, whole).await.is_empty(), "it is up to date");

        // Both were embedded from another text.
        for id in [whole, bare] {
            sqlx::query(
                "UPDATE item_embed_state SET state = 'indexed', content_hash = 'other' \
                 WHERE item_key = $1",
            )
            .bind(id.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        }
        sweep().await;
        assert_eq!(jobs_for(app, whole).await.len(), 1, "its fields are back");
        assert!(
            jobs_for(app, bare).await.is_empty(),
            "a title is no more text"
        );
        drain(app).await;
        assert_eq!(state_of(app, whole).await.unwrap().0, "indexed");
        assert_eq!(
            hash(whole).await,
            made,
            "embedded from the whole text again"
        );
    });
}

/// The backfill queues the items that are not indexed under the model in use
/// (the model change case), and leaves the ones that are.
#[test]
fn the_backfill_queues_items_not_indexed_under_the_current_model() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;

        let current = save_page(
            app,
            &format!("b359e backfill a {}", Uuid::now_v7().simple()),
        )
        .await;
        let older = save_page(
            app,
            &format!("b359e backfill b {}", Uuid::now_v7().simple()),
        )
        .await;
        drain(app).await;
        assert_eq!(state_of(app, current).await.unwrap().0, "indexed");
        // The second item was embedded under a model that is no longer in use.
        sqlx::query("UPDATE item_embed_state SET model = 'retired-model' WHERE item_key = $1")
            .bind(older.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        assert!(jobs_for(app, current).await.is_empty() && jobs_for(app, older).await.is_empty());

        let mut request = trovato_sdk::types::ApiRequest::new(
            "backfill",
            "POST",
            "/admin/config/search/semantic/backfill",
            Uuid::nil().to_string(),
            true,
        );
        request.form_values = Some(serde_json::Map::new());
        reset_backfill(app).await;
        let outcome = app
            .state
            .cron()
            .dispatch_background_tap(
                "tap_page",
                PLUGIN,
                &serde_json::to_string(&request).unwrap(),
            )
            .await
            .expect("a dispatcher");
        println!("{outcome:?}");

        assert!(
            jobs_for(app, current).await.is_empty(),
            "an item indexed under the current model is left alone"
        );
        assert_eq!(
            jobs_for(app, older).await.len(),
            1,
            "an item under another model is queued again"
        );
        assert!(
            hits.load(Ordering::SeqCst) >= 2,
            "the probe and the first embed"
        );
    });
}

/// A turn leaves the plugin's rows as it found them: a job queued before it is
/// not served by its drain and comes back whole, and an embedding and a state
/// row the turn's sweep and drain rewrote come back with every column as it
/// was.
#[test]
fn a_turn_puts_back_the_plugin_rows_it_found() {
    run_test(async {
        let app = common::semantic::app();
        if !common::semantic::pgvector_available(&app.db).await {
            println!("pgvector unavailable: skipped");
            return;
        }
        SERIAL.hold().await;
        preserve_config(app, SWEEP_CURSOR).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;

        // An item that predates the turn, with a ready job, a pending state
        // row old enough for the sweep, and an embedding under the stub's
        // model that differs from what the stub answers.
        let item = Item::create(
            &app.db,
            CreateItem {
                item_type: "page".into(),
                title: format!("b575k found {}", Uuid::now_v7().simple()),
                author_id: Uuid::nil(),
                status: Some(1),
                fields: None,
                stage_id: Some(LIVE_STAGE_ID),
                promote: None,
                sticky: None,
                language: None,
                log: None,
            },
        )
        .await
        .unwrap();
        forget_on_exit(app, item.id);
        let db = app.db.clone();
        let key = item.id.to_string();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_embed_state WHERE item_key = $1")
                .bind(&key)
                .execute(&db)
                .await
                .unwrap();
        });
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, 'embed', $2, 0)",
        )
        .bind(PLUGIN)
        .bind(json!({"item_id": item.id, "content_hash": "queued before the turn"}))
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_embed_state (item_key, state, updated_at) \
             VALUES ($1, 'pending', 1)",
        )
        .bind(item.id.to_string())
        .execute(&app.db)
        .await
        .unwrap();
        common::semantic::store_embedding(&app.db, item.id, "_content", MODEL, &[0.0, 0.0, 1.0])
            .await;
        let rows = |sql: &'static str| {
            let db = app.db.clone();
            let id = item.id.to_string();
            async move {
                sqlx::query_scalar::<_, serde_json::Value>(sql)
                    .bind(id)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let job = || {
            rows(
                "SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]') FROM plugin_queue t \
                  WHERE payload->>'item_id' = $1",
            )
        };
        let state = || {
            rows(
                "SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]') FROM item_embed_state t \
                  WHERE item_key = $1",
            )
        };
        let embedding = || {
            rows(
                "SELECT COALESCE(jsonb_agg(to_jsonb(t)), '[]') FROM item_embeddings t \
                  WHERE item_id::text = $1",
            )
        };
        let (job_before, state_before, embedding_before) =
            (job().await, state().await, embedding().await);
        assert_eq!(job_before.as_array().map(Vec::len), Some(1));

        let found = PluginRows::park(app).await;
        assert_eq!(job().await, json!([]), "the job is out of the queue");
        reset_sweep(app).await;
        app.state
            .cron()
            .dispatch_background_tap("tap_cron", PLUGIN, "{}")
            .await
            .expect("a dispatcher");
        drain(app).await;
        assert!(hits.load(Ordering::SeqCst) >= 1, "the sweep's job embedded");
        assert_ne!(state().await, state_before, "the drain rewrote the state");
        assert_ne!(embedding().await, embedding_before, "and the embedding");

        found.restore(&app.db).await;
        assert_eq!(job().await, job_before, "the job is back as it was");
        assert_eq!(state().await, state_before, "the state row is back");
        assert_eq!(embedding().await, embedding_before, "the embedding is back");
    });
}

/// Embeddings are of content. What the plugin kept of a media item before it
/// stopped hearing of them goes with the plugin's upgrade, and a job still
/// queued for one is dropped without its text reaching the provider.
#[test]
fn an_upgrade_lets_go_of_media_and_drops_its_queued_jobs() {
    run_test(async {
        let app = common::semantic::app();
        serial_turn(app).await;
        let (base, hits) = stub_provider(false).await;
        use_provider(app, &base).await;
        let vector = common::semantic::pgvector_available(&app.db).await;

        let page = save_page(app, &format!("k5b page {}", Uuid::now_v7().simple())).await;
        let suffix = Uuid::now_v7().simple().to_string()[20..].to_string();
        let media_type = format!("k5b_media_{suffix}");
        let (pool, owned) = (app.db.clone(), media_type.clone());
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
            }
        });
        sqlx::query(
            "INSERT INTO item_type (type, label, has_title, plugin, kind, settings) \
             VALUES ($1, $1, true, 'core', 'media', \
             '{\"fields\":[{\"field_name\":\"file\",\"field_type\":\"File\",\"label\":\"File\"}],\
               \"media\":{\"source\":\"file\",\"source_field\":\"file\"}}')",
        )
        .bind(&media_type)
        .execute(&app.db)
        .await
        .unwrap();
        let media = Uuid::now_v7();
        forget_on_exit(app, media);
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
             fields) VALUES ($1, $2, 'k5b photo', 1, $3, 1, 1, $4, '{}'::jsonb)",
        )
        .bind(media)
        .bind(&media_type)
        .bind(Uuid::nil())
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .unwrap();
        // As the earlier version left them: a row and a job, for the text the
        // item still has.
        sqlx::query("INSERT INTO item_embed_state (item_key, state) VALUES ($1, 'pending')")
            .bind(media.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        // The hash the plugin itself queues a job of this text under.
        let hash = "k5b photo"
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, 'embed', $2, 0)",
        )
        .bind(PLUGIN)
        .bind(json!({"item_id": media, "content_hash": format!("{hash:016x}")}))
        .execute(&app.db)
        .await
        .unwrap();

        let upgrade =
            common::project_root().join("plugins/trovato_semantic/migrations/004_content_only.sql");
        let sql = std::fs::read_to_string(upgrade).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&app.db)
            .await
            .expect("the plugin's upgrade");
        assert_eq!(state_of(app, media).await, None, "the media item's row");
        assert!(
            state_of(app, page).await.is_some(),
            "the page keeps its own"
        );

        drain(app).await;
        assert!(jobs_for(app, media).await.is_empty(), "the job is consumed");
        assert_eq!(state_of(app, media).await, None, "and leaves no row");
        // The page's own job is the only one that asked.
        assert_eq!(hits.load(Ordering::SeqCst), usize::from(vector));
    });
}
