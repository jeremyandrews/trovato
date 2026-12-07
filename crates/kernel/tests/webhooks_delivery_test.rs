#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato_webhooks`: signed, queued, retried delivery, through the real plugin.
//!
//! Loads the compiled `trovato_webhooks` module into a real `AppState`, runs a
//! receiver on `127.0.0.1` that the plugin may reach only because
//! `PLUGIN_HTTP_PRIVATE_ALLOW` names it, inserts endpoint rows, writes content
//! through the real services and drains the plugin queue the way cron does.
//!
//! Build the plugin first (`./scripts/ci-build-plugins.sh`). Requires Postgres
//! and Redis.
//!
//! Every test takes one turn at the receiver and the plugin's queue (the drain
//! claims by plugin name, so two tests draining at once would deliver each
//! other's jobs), and finds its own deliveries by the id of the entity it
//! wrote.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use common::{TestApp, defer_cleanup, hold_until_cleanup, run_test};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{PgPool, Row};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateComment, CreateItem};
use trovato_kernel::tap::UserContext;
use trovato_test_utils::env::EnvGuard;
use trovato_test_utils::ports::ReservedPort;
use uuid::Uuid;

const PLUGIN: &str = "trovato_webhooks";

/// One request the receiver saw.
#[derive(Debug, Clone)]
struct Hit {
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

/// The receiver: records every request and answers from a script per path.
struct Receiver {
    port: u16,
    hits: Mutex<Vec<Hit>>,
    /// Statuses to answer a path with, in order; 200 once they run out.
    script: Mutex<HashMap<String, Vec<u16>>>,
}

impl Receiver {
    fn hits_on(&self, path: &str) -> Vec<Hit> {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|hit| hit.path == path)
            .cloned()
            .collect()
    }

    fn answer(&self, path: &str, statuses: &[u16]) {
        self.script
            .lock()
            .unwrap()
            .insert(path.to_string(), statuses.to_vec());
    }
}

async fn receive(
    State(receiver): State<Arc<Receiver>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let path = uri.path().to_string();
    receiver.hits.lock().unwrap().push(Hit {
        path: path.clone(),
        headers: headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect(),
        body: String::from_utf8_lossy(&body).to_string(),
    });
    let mut script = receiver.script.lock().unwrap();
    let status = match script.get_mut(&path) {
        Some(statuses) if !statuses.is_empty() => statuses.remove(0),
        _ => 200,
    };
    StatusCode::from_u16(status).unwrap()
}

struct Fixture {
    app: TestApp,
    receiver: Arc<Receiver>,
}

static FIXTURE: OnceLock<Fixture> = OnceLock::new();

/// One turn at the plugin's queue and the receiver.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            let reserved = handle.block_on(async { ReservedPort::new() });
            let port = reserved.port();
            // `Config` reads the allowlist once, at construction; the guard
            // restores the variable as soon as the app exists.
            let mut env = EnvGuard::new();
            env.set(
                "PLUGIN_HTTP_PRIVATE_ALLOW",
                format!("{PLUGIN}@127.0.0.1:{port}"),
            );
            let app = handle.block_on(build_app());
            drop(env);

            let receiver = Arc::new(Receiver {
                port,
                hits: Mutex::new(Vec::new()),
                script: Mutex::new(HashMap::new()),
            });
            let listener = handle.block_on(reserved.listen());
            let router = Router::new().fallback(receive).with_state(receiver.clone());
            handle.spawn(async move {
                axum::serve(listener, router).await.ok();
            });
            Fixture { app, receiver }
        })
        .join()
        .expect("webhooks fixture thread panicked")
    })
}

async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = PgPool::connect(&database_url).await.expect("connect");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .expect("install the plugin");
    sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
        .bind(PLUGIN)
        .execute(&pool)
        .await
        .expect("enable the plugin");
    pool.close().await;
    let app = TestApp::with_config(|config| {
        config.plugins_dirs = vec![common::project_root().join("plugins")];
    })
    .await;
    app
}

/// The fixture, with the plugin's tables, and this test's turn.
async fn turn() -> &'static Fixture {
    let fixture = fixture();
    common::ensure_plugin_tables(&fixture.app, PLUGIN);
    hold_until_cleanup(TURN.lock().await);
    clean_queue(&fixture.app.db).await;
    defer_cleanup({
        let pool = fixture.app.db.clone();
        move || async move { clean_queue(&pool).await }
    });
    fixture
}

async fn clean_queue(pool: &PgPool) {
    sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
        .bind(PLUGIN)
        .execute(pool)
        .await
        .unwrap();
}

/// An endpoint row, removed (with its deliveries) when the test ends.
struct Endpoint {
    id: Uuid,
    secret: String,
}

impl Endpoint {
    /// The path the receiver sees for this endpoint.
    fn path(&self) -> String {
        format!("/hook/{}", self.id)
    }
}

async fn endpoint(
    fixture: &Fixture,
    events: &[&str],
    secret: &str,
    active: bool,
    url: Option<String>,
) -> Endpoint {
    let id = Uuid::now_v7();
    let url =
        url.unwrap_or_else(|| format!("http://127.0.0.1:{}/hook/{id}", fixture.receiver.port));
    sqlx::query(
        "INSERT INTO webhook (id, name, url, events, secret, active) \
         VALUES ($1, 'test endpoint', $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(url)
    .bind(json!(events))
    .bind(secret)
    .bind(active)
    .execute(&fixture.app.db)
    .await
    .expect("insert endpoint");
    let pool = fixture.app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM webhook WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    Endpoint {
        id,
        secret: secret.to_string(),
    }
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A published page, removed when the test ends.
async fn page(fixture: &Fixture) -> Uuid {
    let item = fixture
        .app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: format!("webhook test {}", Uuid::now_v7().simple()),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({"body": {"value": "Hello", "format": "plain_text"}})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("webhook test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create page");
    let pool = fixture.app.db.clone();
    let id = item.id;
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// Queue rows of the plugin that are about `entity`.
async fn jobs_about(pool: &PgPool, entity: Uuid) -> Vec<Value> {
    sqlx::query(
        "SELECT payload FROM plugin_queue \
         WHERE plugin_name = $1 AND payload->'payload'->'entity'->>'id' = $2",
    )
    .bind(PLUGIN)
    .bind(entity.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| row.get::<Value, _>("payload"))
    .collect()
}

struct DeliveryRow {
    event: String,
    status: Option<String>,
    status_code: Option<i16>,
    response: Option<String>,
    attempts: i16,
    duration_ms: Option<i64>,
    payload: Value,
}

async fn deliveries(pool: &PgPool, endpoint: &Endpoint) -> Vec<DeliveryRow> {
    sqlx::query(
        "SELECT event, status, status_code, response, attempts, duration_ms::bigint AS duration_ms, payload \
         FROM webhook_delivery WHERE webhook_id = $1 ORDER BY created",
    )
    .bind(endpoint.id.to_string())
    .fetch_all(pool)
    .await
    .expect("read deliveries")
    .into_iter()
    .map(|row| DeliveryRow {
        event: row.get("event"),
        status: row.get("status"),
        status_code: row.get("status_code"),
        response: row.get("response"),
        attempts: row.get("attempts"),
        duration_ms: row.get("duration_ms"),
        payload: serde_json::from_str(&row.get::<String, _>("payload")).unwrap(),
    })
    .collect()
}

async fn drain(fixture: &Fixture) {
    fixture
        .app
        .state
        .cron()
        .drain_plugin_queues()
        .await
        .expect("drain the plugin queues");
}

/// Make every job of the plugin claimable now, as the backoff would.
async fn skip_backoff(pool: &PgPool) {
    sqlx::query("UPDATE plugin_queue SET next_attempt_at = 0 WHERE plugin_name = $1")
        .bind(PLUGIN)
        .execute(pool)
        .await
        .unwrap();
}

fn sign(secret: &str, timestamp: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{timestamp}.{body}").as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

// ---------------------------------------------------------------------------

/// (a) and (b): creating a published item sends one signed POST, and only once
/// the queue drains.
#[test]
fn an_item_insert_is_delivered_signed_after_the_queue_drains() {
    run_test(async {
        let fixture = turn().await;
        let secret = "s3cret-for-a";
        let hook = endpoint(fixture, &["item.insert"], secret, true, None).await;

        let item = page(fixture).await;

        // (b) The write has returned; nothing was sent from it.
        assert!(
            fixture.receiver.hits_on(&hook.path()).is_empty(),
            "nothing may be sent from the request"
        );
        let jobs = jobs_about(&fixture.app.db, item).await;
        assert_eq!(jobs.len(), 1, "one job for the one endpoint: {jobs:?}");

        drain(fixture).await;

        let hits = fixture.receiver.hits_on(&hook.path());
        assert_eq!(hits.len(), 1, "one POST: {hits:?}");
        let hit = &hits[0];
        assert_eq!(hit.headers["content-type"], "application/json");
        assert_eq!(hit.headers["user-agent"], "Trovato-Webhooks");
        assert_eq!(hit.headers["x-trovato-event"], "item.insert");
        let timestamp = &hit.headers["x-trovato-timestamp"];
        assert_eq!(
            hit.headers["x-trovato-signature"],
            sign(secret, timestamp, &hit.body),
            "the signature is the HMAC-SHA256 of `<timestamp>.<body>`"
        );

        let body: Value = serde_json::from_str(&hit.body).unwrap();
        assert_eq!(body["event"], "item.insert");
        assert_eq!(body["delivery"], hit.headers["x-trovato-delivery"].as_str());
        let sent_at: i64 = timestamp.parse().unwrap();
        let event_at = body["timestamp"].as_i64().unwrap();
        assert!(
            event_at <= sent_at && sent_at - event_at < 120,
            "timestamp is unix seconds"
        );
        assert_eq!(body["entity"]["type"], "item");
        assert_eq!(body["entity"]["id"], item.to_string());
        assert_eq!(body["entity"]["content_type"], "page");
        let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        assert!(
            !hit.body.contains("webhook test"),
            "no field values in the payload (keys {keys:?})"
        );

        let rows = deliveries(&fixture.app.db, &hook).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event, "item.insert");
        assert_eq!(rows[0].status.as_deref(), Some("sent"));
        assert_eq!(rows[0].status_code, Some(200));
        assert_eq!(rows[0].attempts, 1);
        assert!(rows[0].duration_ms.is_some());
        assert_eq!(rows[0].payload["entity"]["id"], item.to_string());
        let stored = serde_json::to_string(&rows[0].payload).unwrap();
        assert!(
            !stored.contains(secret) && !stored.contains(&hit.headers["x-trovato-signature"]),
            "neither the secret nor the signature is stored"
        );
        assert!(
            jobs_about(&fixture.app.db, item).await.is_empty(),
            "a delivered job leaves the queue"
        );
    });
}

/// Item updates and deletes, and comments, are events too.
#[test]
fn update_delete_and_comment_events_are_delivered() {
    run_test(async {
        let fixture = turn().await;
        let hook = endpoint(
            fixture,
            &["item.update", "item.delete", "comment.insert"],
            "s3cret-events",
            true,
            None,
        )
        .await;
        let item = page(fixture).await; // item.insert: not subscribed

        let user = admin();
        fixture
            .app
            .state
            .items()
            .update(
                item,
                trovato_kernel::models::UpdateItem {
                    title: Some("changed".to_string()),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &user,
            )
            .await
            .expect("update page");
        let comment = fixture
            .app
            .state
            .comments()
            .create(
                CreateComment {
                    item_id: item,
                    parent_id: None,
                    author_id: Uuid::nil(),
                    subject: None,
                    body: "hello".to_string(),
                    body_format: Some("plain_text".to_string()),
                    status: Some(1),
                },
                &user,
            )
            .await
            .expect("create comment");
        fixture
            .app
            .state
            .items()
            .delete(item, &user)
            .await
            .expect("delete page");
        drain(fixture).await;

        let mut events: Vec<(String, String)> = fixture
            .receiver
            .hits_on(&hook.path())
            .iter()
            .map(|hit| {
                let body: Value = serde_json::from_str(&hit.body).unwrap();
                (
                    body["event"].as_str().unwrap().to_string(),
                    body["entity"]["id"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        events.sort();
        let mut expected = vec![
            ("comment.insert".to_string(), comment.id.to_string()),
            ("item.delete".to_string(), item.to_string()),
            ("item.update".to_string(), item.to_string()),
        ];
        expected.sort();
        assert_eq!(events, expected);
    });
}

/// (c) A 500 then a 200 retries and succeeds, with two attempts recorded.
#[test]
fn a_server_error_is_retried_until_it_succeeds() {
    run_test(async {
        let fixture = turn().await;
        let hook = endpoint(fixture, &["item.insert"], "s3cret-for-c", true, None).await;
        fixture.receiver.answer(&hook.path(), &[500, 200]);

        let item = page(fixture).await;
        drain(fixture).await;

        let rows = deliveries(&fixture.app.db, &hook).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status.as_deref(), Some("retrying"));
        assert_eq!(rows[0].status_code, Some(500));
        assert_eq!(rows[0].attempts, 1);
        assert_eq!(
            jobs_about(&fixture.app.db, item).await.len(),
            1,
            "the job waits for its backoff"
        );

        skip_backoff(&fixture.app.db).await;
        drain(fixture).await;

        let hits = fixture.receiver.hits_on(&hook.path());
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].headers["x-trovato-delivery"], hits[1].headers["x-trovato-delivery"],
            "a retry is the same delivery"
        );
        let rows = deliveries(&fixture.app.db, &hook).await;
        assert_eq!(rows.len(), 1, "one row per delivery");
        assert_eq!(rows[0].status.as_deref(), Some("sent"));
        assert_eq!(rows[0].status_code, Some(200));
        assert_eq!(rows[0].attempts, 2);
        assert!(jobs_about(&fixture.app.db, item).await.is_empty());
    });
}

/// (d) A 404 is permanent: dead lettered on the first attempt, with the status
/// in the reason.
#[test]
fn a_not_found_dead_letters_on_the_first_attempt() {
    run_test(async {
        let fixture = turn().await;
        let hook = endpoint(fixture, &["item.insert"], "s3cret-for-d", true, None).await;
        fixture.receiver.answer(&hook.path(), &[404]);

        let item = page(fixture).await;
        drain(fixture).await;

        assert_eq!(fixture.receiver.hits_on(&hook.path()).len(), 1);
        let reason: Option<String> = sqlx::query_scalar(
            "SELECT dead_reason FROM plugin_queue \
             WHERE plugin_name = $1 AND status = 'dead' \
               AND payload->'payload'->'entity'->>'id' = $2",
        )
        .bind(PLUGIN)
        .bind(item.to_string())
        .fetch_one(&fixture.app.db)
        .await
        .expect("the job is dead lettered");
        assert!(
            reason.as_deref().unwrap_or_default().contains("404"),
            "reason: {reason:?}"
        );
        let rows = deliveries(&fixture.app.db, &hook).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status.as_deref(), Some("failed"));
        assert_eq!(rows[0].status_code, Some(404));
        assert_eq!(rows[0].attempts, 1);
    });
}

/// (e) An endpoint that is subscribed to other events, inactive, or without a
/// secret receives nothing.
#[test]
fn endpoints_that_should_not_hear_do_not() {
    run_test(async {
        let fixture = turn().await;
        let other = endpoint(fixture, &["user.delete"], "s3cret-e1", true, None).await;
        let inactive = endpoint(fixture, &["item.insert"], "s3cret-e2", false, None).await;
        let unsigned = endpoint(fixture, &["item.insert"], "", true, None).await;

        let item = page(fixture).await;
        drain(fixture).await;

        for hook in [&other, &inactive, &unsigned] {
            assert!(
                fixture.receiver.hits_on(&hook.path()).is_empty(),
                "{} must receive nothing",
                hook.path()
            );
        }
        assert!(
            !jobs_about(&fixture.app.db, item)
                .await
                .iter()
                .any(|job| job["webhook_id"] == other.id.to_string()
                    || job["webhook_id"] == inactive.id.to_string()),
            "no job for an endpoint that is not subscribed or not active"
        );
        // An empty secret is never signed with: any delivery row says failed.
        for row in deliveries(&fixture.app.db, &unsigned).await {
            assert_eq!(row.status.as_deref(), Some("failed"));
        }
        assert!(deliveries(&fixture.app.db, &other).await.is_empty());
        assert!(deliveries(&fixture.app.db, &inactive).await.is_empty());
        let _ = (other.secret, inactive.secret, unsigned.secret);
    });
}

/// (f) A private address that is not on the allowlist is refused, and the
/// delivery is recorded as failed with that reason.
#[test]
fn a_private_address_off_the_allowlist_is_refused() {
    run_test(async {
        let fixture = turn().await;
        // Same host, a port the allowlist does not name.
        let url = format!(
            "http://127.0.0.1:{}/hook/off-list",
            fixture.receiver.port + 1
        );
        let hook = endpoint(fixture, &["item.insert"], "s3cret-for-f", true, Some(url)).await;

        let item = page(fixture).await;
        drain(fixture).await;

        let rows = deliveries(&fixture.app.db, &hook).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status.as_deref(), Some("failed"));
        assert_eq!(rows[0].status_code, None);
        assert!(
            !rows[0].response.as_deref().unwrap_or_default().is_empty(),
            "the reason is recorded"
        );
        let dead: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plugin_queue WHERE plugin_name = $1 AND status = 'dead' \
             AND payload->'payload'->'entity'->>'id' = $2",
        )
        .bind(PLUGIN)
        .bind(item.to_string())
        .fetch_one(&fixture.app.db)
        .await
        .unwrap();
        assert_eq!(dead, 1, "a refused address is permanent");
    });
}

/// (g) A site with no endpoints queues nothing on a write.
#[test]
fn a_site_with_no_endpoints_queues_nothing() {
    run_test(async {
        let fixture = turn().await;
        let none: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM webhook WHERE active")
            .fetch_one(&fixture.app.db)
            .await
            .unwrap();
        if none > 0 {
            // Another binary's endpoint is in the shared database; this
            // test's claim is about a site without one.
            return;
        }
        let item = page(fixture).await;
        assert!(jobs_about(&fixture.app.db, item).await.is_empty());
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM plugin_queue WHERE plugin_name = $1")
                .bind(PLUGIN)
                .fetch_one(&fixture.app.db)
                .await
                .unwrap();
        assert_eq!(queued, 0, "no endpoint, no job");
    });
}

/// `tap_cron` deletes deliveries older than 30 days.
#[test]
fn cron_prunes_old_deliveries() {
    run_test(async {
        let fixture = turn().await;
        let hook = endpoint(fixture, &["item.insert"], "s3cret-prune", true, None).await;
        let now = chrono::Utc::now().timestamp();
        for (age_days, label) in [(40, "old"), (1, "recent")] {
            sqlx::query(
                "INSERT INTO webhook_delivery (webhook_id, event, payload, created) \
                 VALUES ($1, $2, '{}', $3)",
            )
            .bind(hook.id.to_string())
            .bind(label)
            .bind(now - age_days * 86_400)
            .execute(&fixture.app.db)
            .await
            .unwrap();
        }
        let mut ran = false;
        for _ in 0..60 {
            if !matches!(
                fixture.app.state.cron().run().await,
                trovato_kernel::cron::CronResult::Skipped
            ) {
                ran = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        assert!(ran, "cron never ran");
        let left: Vec<String> =
            sqlx::query_scalar("SELECT event FROM webhook_delivery WHERE webhook_id = $1")
                .bind(hook.id.to_string())
                .fetch_all(&fixture.app.db)
                .await
                .unwrap();
        assert_eq!(left, vec!["recent".to_string()]);
    });
}
