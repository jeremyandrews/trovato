#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B345: a plugin's write through the `db` host functions clears this
//! server's in-process cache before the call returns.
//!
//! The fixture `test_search_enqueue` retitles an item from `tap_cron`, once
//! with `execute-raw` and once with the structured `update`. The generation
//! watcher is set to poll hourly, so it cannot clear in time: the kernel's
//! next read of the item shows the new title only if the write itself cleared
//! this server's cache. Before the fix the old, cached title came back until
//! the next 250 ms poll.
//!
//! Requires Postgres, Redis and the fixture `.wasm` (built by CI before the
//! test job).

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{TestApp, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::cron::CronResult;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PLUGINS: &[&str] = &["test_search_enqueue"];

/// Serializes enabling the fixtures and building the app, as
/// `background_item_api_test` does with the same lock.
const FIXTURE_LOCK: i64 = 0x0040_0000_0001;

static PLUGIN_APP: tokio::sync::OnceCell<TestApp> = tokio::sync::OnceCell::const_new();

/// A fresh plugins directory holding a copy of each of [`PLUGINS`].
fn plugins_dir() -> PathBuf {
    let parent = std::env::temp_dir().join(format!("trovato-b345-{}", Uuid::now_v7().simple()));
    for name in PLUGINS {
        let source = common::project_root().join("plugins").join(name);
        let target = parent.join(name);
        std::fs::create_dir_all(&target).expect("create the plugin directory");
        std::fs::copy(
            source.join(format!("{name}.wasm")),
            target.join(format!("{name}.wasm")),
        )
        .unwrap_or_else(|e| {
            panic!(
                "copy {name}.wasm: {e}\n\
                 build it first: cargo build -p {name} --target wasm32-wasip1 --release \
                 && cp target/wasm32-wasip1/release/{name}.wasm plugins/{name}/"
            )
        });
        std::fs::copy(
            source.join(format!("{name}.info.toml")),
            target.join(format!("{name}.info.toml")),
        )
        .expect("copy the manifest");
        if source.join("migrations").is_dir() {
            let migrations = target.join("migrations");
            std::fs::create_dir_all(&migrations).unwrap();
            for entry in std::fs::read_dir(source.join("migrations")).unwrap() {
                let entry = entry.unwrap();
                std::fs::copy(entry.path(), migrations.join(entry.file_name())).unwrap();
            }
        }
    }
    parent
}

/// The app with both plugins enabled, built once for this file.
async fn plugin_app() -> &'static TestApp {
    PLUGIN_APP
        .get_or_init(|| async {
            trovato_test_utils::env::load_dotenv();
            let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
            common::ensure_database_migrated(&url).await;
            let pool = PgPool::connect(&url).await.expect("connect");
            let mut lock = pool.acquire().await.expect("a lock connection");
            sqlx::query("SELECT pg_advisory_lock($1)")
                .bind(FIXTURE_LOCK)
                .execute(&mut *lock)
                .await
                .expect("take the fixture lock");
            let mut saved = Vec::new();
            for name in PLUGINS {
                let status: Option<(i16, String, i64, bool)> = sqlx::query_as(
                    "SELECT status, version, updated_at, tap_install_called \
                     FROM plugin_status WHERE name = $1",
                )
                .bind(name)
                .fetch_optional(&pool)
                .await
                .expect("read the plugin status");
                saved.push((*name, status));
                trovato_kernel::plugin::status::install_plugin(&pool, name, "1.0.0")
                    .await
                    .expect("enable the fixture");
            }

            let dir = plugins_dir();
            let plugins = dir.clone();
            // The watcher must not clear for us: see the module docs.
            trovato_kernel::cache::generation::set_poll_interval_for_tests(Duration::from_secs(
                3600,
            ));
            let app = TestApp::with_config(move |config| config.plugins_dirs = vec![plugins]).await;
            // A watcher's first poll runs at once. Let it finish before any
            // test primes the cache, so no later poll can clear for us.
            tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;

            for (name, status) in saved {
                match status {
                    Some((status, version, updated_at, called)) => {
                        sqlx::query(
                            "UPDATE plugin_status SET status = $1, version = $2, \
                             updated_at = $3, tap_install_called = $4 WHERE name = $5",
                        )
                        .bind(status)
                        .bind(version)
                        .bind(updated_at)
                        .bind(called)
                        .bind(name)
                        .execute(&pool)
                        .await
                        .expect("restore the plugin status");
                    }
                    None => {
                        sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                            .bind(name)
                            .execute(&pool)
                            .await
                            .expect("remove the plugin status");
                    }
                }
            }
            sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(FIXTURE_LOCK)
                .execute(&mut *lock)
                .await
                .expect("release the fixture lock");
            drop(lock);
            pool.close().await;
            std::fs::remove_dir_all(&dir).ok();
            app
        })
        .await
}

/// Run the cron cycle until `done` holds. The cron lock is site wide and other
/// suites run cron too: a skipped cycle is another holder, not a failure.
async fn cron_until<F, Fut>(app: &TestApp, what: &str, mut done: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..240 {
        let ran = !matches!(app.state.cron().run().await, CronResult::Skipped);
        if done().await {
            return;
        }
        if !ran {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    panic!("cron never {what}");
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A published page titled `title`, removed when the test ends.
async fn create_page(app: &TestApp, title: &str) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("plugin write cache fixture".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create a page")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM search_index_queue WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            sqlx::query(sql).bind(id).execute(&pool).await.ok();
        }
    });
    id
}

async fn answer_for(pool: &PgPool, nonce: &str) -> Option<Value> {
    let stored = SiteConfig::get(pool, "plugin.test_search_enqueue.result")
        .await
        .ok()??;
    let answer: Value = match stored {
        Value::String(text) => serde_json::from_str(&text).ok()?,
        other => other,
    };
    (answer.get("nonce").and_then(Value::as_str) == Some(nonce)).then_some(answer)
}

/// Have the fixture retitle `id` from `from` to `to`, and return its answer.
async fn plugin_retitle(app: &TestApp, id: Uuid, from: &str, to: &str, structured: bool) -> Value {
    let nonce = Uuid::now_v7().simple().to_string();
    let step = json!({
        "nonce": nonce, "id": id.to_string(), "from": from, "title": to,
        "structured": structured, "enqueue": false,
    });
    SiteConfig::set(
        &app.db,
        "plugin.test_search_enqueue.step",
        json!(step.to_string()),
    )
    .await
    .expect("set the step");
    cron_until(app, "ran the plugin step", || async {
        answer_for(&app.db, &nonce).await.is_some()
    })
    .await;
    answer_for(&app.db, &nonce).await.unwrap()
}

/// The fixture has one step slot, for the whole network and for every file that
/// uses it (`search_index_writers_test` takes the same name), so the tests take
/// turns, in this process and the other.
static TURN: common::SiteLock = common::SiteLock::new("search_enqueue_step");

async fn assert_retitled(app: &TestApp, structured: bool) {
    TURN.hold().await;
    let before = format!("Before {}", Uuid::now_v7().simple());
    let after = format!("After {}", Uuid::now_v7().simple());
    let id = create_page(app, &before).await;

    // Load it through the kernel, so the server caches it.
    let cached = app.state.items().load(id).await.unwrap().unwrap();
    assert_eq!(cached.title, before);

    let answer = plugin_retitle(app, id, &before, &after, structured).await;
    assert_eq!(answer["updated"], 1, "{answer}");

    // The very next read, with the watcher an hour from its next poll.
    let read = app.state.items().load(id).await.unwrap().unwrap();
    assert_eq!(read.title, after, "the writing server served its old row");
}

#[test]
fn a_plugin_execute_raw_write_clears_this_servers_item_cache_at_once() {
    run_test(async {
        let app = plugin_app().await;
        assert_retitled(app, false).await;
    });
}

#[test]
fn a_plugin_structured_write_clears_this_servers_item_cache_at_once() {
    run_test(async {
        let app = plugin_app().await;
        assert_retitled(app, true).await;
    });
}
