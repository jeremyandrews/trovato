#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B297c: a plugin that declares `doc-convert` converts a stored file, through
//! the real host interface on the real app.
//!
//! `plugins/test_doc_convert` takes `{"file_id": ...}` on `tap_queue_worker`
//! and reports what `host::convert_file` answered. The suite drives it as a
//! request user (the file's owner, then another user) and as the background
//! principal, both by dispatching the tap and through the real queue worker
//! (`CronService::drain_plugin_queues`, whose services carry the conversion
//! service), with the plugin as shipped (it declares `item_background`) and
//! with a copy of the same module whose manifest drops that capability.
//!
//! Every file a test stores is deleted again and counted.
//!
//! Requires Postgres, Redis and the fixture `.wasm` (built by CI before the
//! test job).

mod common;
mod doc_fixtures;

use common::{TestApp, defer_cleanup, run_test, user_holding};
use doc_fixtures::DOCX_MIME;
use serde_json::{Value, json};
use trovato_kernel::tap::{RequestState, UserContext};
use trovato_sdk::host_errors;
use uuid::Uuid;

const PLUGIN: &str = "test_doc_convert";

/// Held while an app is built, in every process on the database, so one
/// app's disabling of the fixture cannot land between another's enabling and
/// its load.
static BUILD_TURN: common::SiteLock = common::SiteLock::new("plugin:test_doc_convert:status");

/// One turn at the fixture's queue and its `queue_result` key, in every
/// process on the database: a drain takes any process's job, and the answer
/// lands in one key.
static QUEUE_TURN: common::SiteLock = common::SiteLock::new("plugin:test_doc_convert");

static CAPABLE: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static WITHOUT_CAPABILITY: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn build(extra_dir: Option<std::path::PathBuf>) -> TestApp {
    let handle = common::shared_runtime_handle();
    std::thread::spawn(move || {
        handle.block_on(BUILD_TURN.hold_while(async move {
            trovato_test_utils::env::load_dotenv();
            let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
            common::ensure_database_migrated(&url).await;
            let pool = sqlx::PgPool::connect(&url).await.expect("connect");
            trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
                .await
                .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
            let app = TestApp::with_config(move |config| {
                if std::env::var_os("PLUGINS_DIR").is_none() {
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                }
                if let Some(dir) = extra_dir {
                    config.plugins_dirs.push(dir);
                    config.plugin_overrides.push(PLUGIN.to_string());
                }
            })
            .await;
            // Loaded in this app; disabled again so no other app loads it.
            sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
                .bind(PLUGIN)
                .execute(&pool)
                .await
                .expect("disable the fixture");
            pool.close().await;
            app
        }))
    })
    .join()
    .expect("app init thread panicked")
}

/// The fixture as shipped, declaring `item_background`.
fn capable() -> &'static TestApp {
    CAPABLE.get_or_init(|| build(None))
}

/// The same module with `item_background` removed from its manifest.
fn without_capability() -> &'static TestApp {
    WITHOUT_CAPABILITY.get_or_init(|| {
        let dir = common::plugin_copy::copy_with_manifest(PLUGIN, |manifest| {
            assert!(manifest.contains("item_background = true"));
            manifest.replace("item_background = true", "")
        });
        // The module is compiled into the app; the copy is not needed again.
        let app = build(Some(dir.clone()));
        let _ = std::fs::remove_dir_all(&dir);
        app
    })
}

async fn call(app: &TestApp, user: UserContext, file_id: &str, options: &str) -> Value {
    let state = RequestState::new(user, app.state.tap_services().clone());
    let input = json!({ "file_id": file_id, "options": options });
    let result = app
        .state
        .tap_dispatcher()
        .dispatch_to_plugin("tap_queue_worker", &input.to_string(), PLUGIN, state)
        .await
        .expect("the fixture ran");
    serde_json::from_str(&result.output).expect("the fixture answers JSON")
}

fn as_user(id: Uuid) -> UserContext {
    UserContext::authenticated(id, vec!["access content".to_string()])
}

/// A user who owns a stored DOCX, and the file's id. Everything the owner
/// stored is deleted when the test ends.
async fn owner_with_docx(app: &TestApp) -> (Uuid, Uuid) {
    let (owner, _cookies) = user_holding(app, "b297c-plugin", &[]).await;
    let pool = app.db.clone();
    let files = app.state.files().clone();
    defer_cleanup(move || async move { purge(&pool, &files, owner).await });
    let stored = app
        .state
        .files()
        .upload(owner, "report.docx", DOCX_MIME, &doc_fixtures::docx())
        .await
        .expect("upload the DOCX");
    (owner, stored.id)
}

async fn purge(pool: &sqlx::PgPool, files: &trovato_kernel::file::FileService, owner: Uuid) {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM file_managed WHERE owner_id = $1")
        .bind(owner)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for id in ids {
        files.delete(id).await.ok();
    }
}

async fn finish(app: &TestApp, owner: Uuid) {
    purge(&app.db, app.state.files(), owner).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM file_managed WHERE owner_id = $1")
        .bind(owner)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(left, 0, "the test left files behind");
}

#[test]
fn the_fixture_declares_doc_convert_and_item_background() {
    let dir = common::project_root().join("plugins").join(PLUGIN);
    let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml")))
        .expect("manifest");
    let caps = info.capabilities.expect("capabilities declared");
    assert!(caps.host_interfaces.contains(&"doc-convert".to_string()));
    assert!(caps.item_background);
}

#[test]
fn the_owner_converts_their_file_and_the_images_are_saved() {
    run_test(async {
        let app = capable();
        let (owner, file) = owner_with_docx(app).await;

        let out = call(app, as_user(owner), &file.to_string(), "").await;
        let ok = out.get("ok").unwrap_or_else(|| panic!("a refusal: {out}"));
        let markdown = ok["markdown"].as_str().unwrap();
        assert!(markdown.contains("# Annual Report"), "{markdown}");
        let images = ok["images"].as_array().unwrap();
        assert_eq!(images.len(), 1);
        let image: Uuid = images[0].as_str().unwrap().parse().unwrap();
        let row = app
            .state
            .files()
            .get(image)
            .await
            .unwrap()
            .expect("the image is a file");
        assert_eq!(row.owner_id, owner);
        assert!(ok["report"]["words"].as_u64().unwrap() > 0);

        // Options reach the service: a tighter size limit refuses the file.
        let out = call(
            app,
            as_user(owner),
            &file.to_string(),
            r#"{"max_input_bytes": 16}"#,
        )
        .await;
        assert_eq!(out["error"], "too-large", "{out}");
        assert_eq!(out["code"], host_errors::ERR_DOC_TOO_LARGE);

        // Options that are not options are refused, not ignored.
        let out = call(app, as_user(owner), &file.to_string(), r#"{"nope": 1}"#).await;
        assert_eq!(out["code"], host_errors::ERR_PARAM_DESERIALIZE, "{out}");

        finish(app, owner).await;
    });
}

#[test]
fn a_user_who_cannot_view_the_file_is_denied() {
    run_test(async {
        let app = capable();
        let (owner, file) = owner_with_docx(app).await;
        let stranger = Uuid::now_v7();

        let out = call(app, as_user(stranger), &file.to_string(), "").await;
        assert_eq!(out["error"], "denied", "{out}");
        assert_eq!(out["code"], host_errors::ERR_DOC_DENIED);

        // Nothing was converted for them: no image was saved.
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM file_managed WHERE owner_id = $1")
            .bind(owner)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(rows, 1, "only the source file");

        // A file that does not exist is the same answer to a request user, so
        // the call does not confirm an id.
        let out = call(app, as_user(owner), &Uuid::now_v7().to_string(), "").await;
        assert_eq!(out["error"], "denied", "{out}");
        let out = call(app, as_user(owner), "not-a-uuid", "").await;
        assert_eq!(out["error"], "not-found", "{out}");

        finish(app, owner).await;
    });
}

#[test]
fn a_background_call_needs_item_background() {
    run_test(async {
        // Declared: the queue worker, acting as the `system` account, converts
        // a file its role lets it be served (`access files`).
        let app = capable();
        let (owner, file) = owner_with_docx(app).await;
        let system = trovato_kernel::services::system_account::context(&app.db)
            .await
            .expect("the system account");
        let out = call(app, system.clone(), &file.to_string(), "").await;
        let ok = out.get("ok").unwrap_or_else(|| panic!("a refusal: {out}"));
        assert!(ok["markdown"].as_str().unwrap().contains("Annual Report"));
        // Being background reads nothing by itself: a `system` principal whose
        // role grants nothing may not read another account's file.
        let out = call(app, UserContext::system_unloaded(), &file.to_string(), "").await;
        assert_eq!(out["error"], "denied", "{out}");
        assert_eq!(out["code"], host_errors::ERR_DOC_DENIED);
        // A file that does not exist is the same answer, as for a request user.
        let out = call(app, system, &Uuid::now_v7().to_string(), "").await;
        assert_eq!(out["error"], "denied", "{out}");
        finish(app, owner).await;

        // Not declared: the same call is denied.
        let app = without_capability();
        let (owner, file) = owner_with_docx(app).await;
        let out = call(app, UserContext::system_unloaded(), &file.to_string(), "").await;
        assert_eq!(out["error"], "denied", "{out}");
        assert_eq!(out["code"], host_errors::ERR_DOC_DENIED);
        // A request in the same app still works for the owner.
        let out = call(app, as_user(owner), &file.to_string(), "").await;
        assert!(out.get("ok").is_some(), "{out}");
        finish(app, owner).await;
    });
}

// =============================================================================
// Through the real queue worker
// =============================================================================

const QUEUE: &str = "b297c_convert";

fn queue_result_key() -> String {
    format!("plugin.{PLUGIN}.queue_result")
}

/// Queue one conversion for `tap_queue_worker`, drain the queue until the
/// fixture has answered it, and return the answer. The services this runs
/// with are the ones `CronService` builds for background dispatch, not the
/// request path's.
async fn through_queue(app: &TestApp, file_id: &str) -> Value {
    QUEUE_TURN.hold().await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1 AND queue_name = $2")
            .bind(PLUGIN)
            .bind(QUEUE)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM site_config WHERE key = $1")
            .bind(queue_result_key())
            .execute(&pool)
            .await
            .ok();
    });
    let nonce = Uuid::now_v7().simple().to_string();
    sqlx::query(
        "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(PLUGIN)
    .bind(QUEUE)
    .bind(json!({ "nonce": nonce, "file_id": file_id, "options": "" }))
    .bind(chrono::Utc::now().timestamp())
    .execute(&app.db)
    .await
    .expect("queue the job");
    for _ in 0..240 {
        app.state
            .cron()
            .drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        let stored = trovato_kernel::models::SiteConfig::get(&app.db, &queue_result_key())
            .await
            .ok()
            .flatten();
        let answer: Option<Value> = match stored {
            Some(Value::String(text)) => serde_json::from_str(&text).ok(),
            other => other,
        };
        if let Some(answer) = answer
            && answer.get("nonce").and_then(Value::as_str) == Some(nonce.as_str())
        {
            return answer;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("tap_queue_worker never answered the conversion job");
}

/// The queue worker's services carry the conversion service, and
/// `item_background` decides whether the background principal may use it.
#[test]
fn the_real_queue_worker_converts_only_with_item_background() {
    run_test(async {
        let app = capable();
        let (owner, file) = owner_with_docx(app).await;
        let answer = through_queue(app, &file.to_string()).await;
        let ok = answer
            .get("ok")
            .unwrap_or_else(|| panic!("the queue worker was refused: {answer}"));
        assert!(ok["markdown"].as_str().unwrap().contains("# Annual Report"));
        finish(app, owner).await;

        let app = without_capability();
        let (owner, file) = owner_with_docx(app).await;
        let answer = through_queue(app, &file.to_string()).await;
        assert_eq!(answer["error"], "denied", "{answer}");
        assert_eq!(answer["code"], host_errors::ERR_DOC_DENIED);
        finish(app, owner).await;
    });
}
