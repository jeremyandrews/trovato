#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The webhook admin pages at `/admin/config/webhooks` (B93b).
//!
//! An administrator holding `administer webhooks` lists, adds, edits, rotates
//! the secret of and deletes endpoints, sends a test event, reads each
//! endpoint's delivery log and redeliver one delivery. The pages are kernel
//! routes served only while `trovato_webhooks` is enabled.
//!
//! The fixture is `webhooks_delivery_test`'s: the compiled plugin in a real
//! `AppState`, and a receiver on `127.0.0.1` the plugin may reach only because
//! `PLUGIN_HTTP_PRIVATE_ALLOW` names it. Build the plugin first
//! (`./scripts/ci-build-plugins.sh`). Requires Postgres and Redis.
//!
//! Every test takes one turn at the app: the plugin's queue and its enabled
//! state are shared.

mod common;

use std::sync::{Arc, Mutex, OnceLock};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use common::{TestApp, defer_cleanup, hold_until_cleanup, run_test, user_holding};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{PgPool, Row};
use trovato_test_utils::env::EnvGuard;
use trovato_test_utils::ports::ReservedPort;
use uuid::Uuid;

const PLUGIN: &str = "trovato_webhooks";
const BASE: &str = "/admin/config/webhooks";
const FORM: &str = "webhook_form";
const ACTIONS: &str = "webhook_actions_form";
const DELETE_FORM: &str = "webhook_delete_form";

/// One request the receiver saw.
#[derive(Debug, Clone)]
struct Hit {
    headers: std::collections::HashMap<String, String>,
    body: String,
    path: String,
}

struct Receiver {
    port: u16,
    hits: Mutex<Vec<Hit>>,
}

async fn receive(
    State(receiver): State<Arc<Receiver>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    receiver.hits.lock().unwrap().push(Hit {
        path: uri.path().to_string(),
        headers: headers
            .iter()
            .map(|(n, v)| {
                (
                    n.as_str().to_ascii_lowercase(),
                    v.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect(),
        body: String::from_utf8_lossy(&body).to_string(),
    });
    StatusCode::OK
}

struct Fixture {
    app: TestApp,
    receiver: Arc<Receiver>,
}

static FIXTURE: OnceLock<Fixture> = OnceLock::new();
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            let reserved = handle.block_on(async { ReservedPort::new() });
            let port = reserved.port();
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
    TestApp::with_config(|config| {
        config.plugins_dirs = vec![common::project_root().join("plugins")];
    })
    .await
}

async fn clean_queue(pool: &PgPool) {
    sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
        .bind(PLUGIN)
        .execute(pool)
        .await
        .unwrap();
}

/// The fixture, the plugin enabled, and this test's turn.
async fn turn() -> &'static Fixture {
    let fixture = fixture();
    hold_until_cleanup(TURN.lock().await);
    // The plugin's queue is shared by every process and test file that drains it.
    common::hold_across_processes(&fixture.app.db, "trovato_webhooks_queue").await;
    common::ensure_plugin_tables(&fixture.app, PLUGIN);
    fixture.app.state.set_plugin_enabled(PLUGIN, true);
    clean_queue(&fixture.app.db).await;
    defer_cleanup({
        let pool = fixture.app.db.clone();
        move || async move { clean_queue(&pool).await }
    });
    fixture
}

/// An administrator of webhooks, signed in: their cookies.
async fn admin_cookies(fixture: &Fixture) -> String {
    user_holding(&fixture.app, "b93b-admin", &["administer webhooks"])
        .await
        .1
}

async fn get(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// POST `body` urlencoded; the status and the `Location`, if any.
async fn post(
    app: &TestApp,
    path: &str,
    cookies: &str,
    body: String,
) -> (StatusCode, Option<String>, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&bytes).to_string(),
    )
}

/// An endpoint row, removed (with its deliveries) when the test ends.
async fn endpoint(fixture: &Fixture, secret: &str, active: bool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO webhook (id, name, url, events, secret, active) \
         VALUES ($1, 'b93b seeded', $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(format!(
        "http://127.0.0.1:{}/hook/{id}",
        fixture.receiver.port
    ))
    .bind(json!(["item.insert"]))
    .bind(secret)
    .bind(active)
    .execute(&fixture.app.db)
    .await
    .expect("insert endpoint");
    forget(fixture, id);
    id
}

/// Remove an endpoint and its deliveries when the test ends.
fn forget(fixture: &Fixture, id: Uuid) {
    let pool = fixture.app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM webhook_delivery WHERE webhook_id = $1")
            .bind(id.to_string())
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM webhook WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

/// A delivery row of `endpoint`, as the plugin writes one.
async fn delivery(fixture: &Fixture, endpoint: Uuid, status: &str) -> String {
    let id = Uuid::new_v4().to_string();
    let payload = json!({
        "event": "item.insert",
        "delivery": id,
        "timestamp": 1_760_000_000,
        "entity": {"type": "item", "id": Uuid::nil().to_string(), "content_type": "page"},
    });
    sqlx::query(
        "INSERT INTO webhook_delivery \
         (id, webhook_id, event, payload, status, status_code, attempts, duration_ms, response, created) \
         VALUES ($1, $2, 'item.insert', $3, $4, 200, 1, 12, 'ok from receiver', $5)",
    )
    .bind(&id)
    .bind(endpoint.to_string())
    .bind(payload.to_string())
    .bind(status)
    .bind(chrono::Utc::now().timestamp())
    .execute(&fixture.app.db)
    .await
    .expect("insert delivery");
    id
}

/// The endpoint row named `name`: its id, URL, events, secret and active flag.
async fn row_named(fixture: &Fixture, name: &str) -> Option<(Uuid, String, Value, String, bool)> {
    let row = sqlx::query("SELECT id, url, events, secret, active FROM webhook WHERE name = $1")
        .bind(name)
        .fetch_optional(&fixture.app.db)
        .await
        .unwrap()?;
    Some((
        row.get("id"),
        row.get("url"),
        row.get("events"),
        row.get("secret"),
        row.get("active"),
    ))
}

/// Remove, when the test ends, whatever endpoint is named `name`.
fn forget_named(fixture: &Fixture, name: &str) {
    let pool = fixture.app.db.clone();
    let name = name.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM webhook_delivery WHERE webhook_id IN \
             (SELECT id::text FROM webhook WHERE name = $1)",
        )
        .bind(&name)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM webhook WHERE name = $1")
            .bind(&name)
            .execute(&pool)
            .await;
    });
}

fn unique_name() -> String {
    format!("b93b-{}", &Uuid::now_v7().simple().to_string()[20..])
}

/// Submit the add form with `fields` (already urlencoded) on top of its token.
async fn submit_add(
    fixture: &Fixture,
    cookies: &str,
    fields: &str,
) -> (StatusCode, Option<String>, String) {
    let (status, page) = get(&fixture.app, &format!("{BASE}/add"), cookies).await;
    assert_eq!(status, StatusCode::OK);
    let body = format!("{}&{fields}", common::form_fields(&page, FORM));
    post(&fixture.app, &format!("{BASE}/add"), cookies, body).await
}

fn allowed_url(fixture: &Fixture) -> String {
    urlencoding::encode(&format!(
        "http://127.0.0.1:{}/hook/{}",
        fixture.receiver.port,
        Uuid::now_v7()
    ))
    .to_string()
}

fn add_fields(fixture: &Fixture, name: &str, events: &[&str]) -> String {
    let mut fields = format!("name={name}&url={}&active=1", allowed_url(fixture));
    for event in events {
        fields.push_str(&format!("&events%5B%5D={event}"));
    }
    fields
}

fn sign(secret: &str, timestamp: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{timestamp}.{body}").as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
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

async fn queued(fixture: &Fixture) -> Vec<Value> {
    sqlx::query("SELECT payload FROM plugin_queue WHERE plugin_name = $1 ORDER BY id")
        .bind(PLUGIN)
        .fetch_all(&fixture.app.db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get::<Value, _>("payload"))
        .collect()
}

// ---------------------------------------------------------------------------

/// (a) Who may open the pages, and what a disabled plugin answers.
#[test]
fn the_pages_open_for_an_administrator_and_for_nobody_else() {
    run_test(async {
        let fixture = turn().await;
        let id = endpoint(fixture, "seeded-secret", true).await;
        let admin = admin_cookies(fixture).await;
        let (_, plain) = user_holding(&fixture.app, "b93b-plain", &["access content"]).await;
        let paths = [
            BASE.to_string(),
            format!("{BASE}/add"),
            format!("{BASE}/{id}/edit"),
            format!("{BASE}/{id}/deliveries"),
            format!("{BASE}/{id}/delete"),
        ];

        for path in &paths {
            let (status, html) = get(&fixture.app, path, &admin).await;
            assert_eq!(status, StatusCode::OK, "{path} for an administrator");
            assert!(
                !html.contains("seeded-secret"),
                "{path} never shows a secret"
            );
            let (status, _) = get(&fixture.app, path, "").await;
            assert_ne!(status, StatusCode::OK, "{path} for a visitor");
            let (status, _) = get(&fixture.app, path, &plain).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{path} without the permission"
            );
        }

        fixture.app.state.set_plugin_enabled(PLUGIN, false);
        for path in &paths {
            let (status, _) = get(&fixture.app, path, &admin).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{path} with the plugin disabled"
            );
        }
        let (status, ..) = post(&fixture.app, &format!("{BASE}/add"), &admin, String::new()).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "a post with the plugin disabled"
        );
    });
}

/// (b) Add stores a generated secret, shows it once, never again.
#[test]
fn a_new_endpoint_gets_a_generated_secret_shown_once() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let name = unique_name();
        forget_named(fixture, &name);

        let fields = add_fields(fixture, &name, &["item.insert", "user.delete"]);
        let (status, location, _) = submit_add(fixture, &admin, &fields).await;
        assert!(status.is_redirection(), "saved: {status}");
        let (id, _, events, secret, active) = row_named(fixture, &name).await.expect("stored");
        assert_eq!(events, json!(["item.insert", "user.delete"]));
        assert!(active);
        assert_eq!(secret.len(), 64, "32 random bytes as hex");
        assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));

        let (status, page) = get(&fixture.app, location.as_deref().unwrap(), &admin).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains(&secret), "the next page shows the secret");

        for path in [
            BASE.to_string(),
            format!("{BASE}/{id}/edit"),
            format!("{BASE}/{id}/deliveries"),
            location.unwrap(),
        ] {
            let (_, page) = get(&fixture.app, &path, &admin).await;
            assert!(!page.contains(&secret), "{path} never shows it again");
        }

        // Editing keeps the secret and never offers it.
        let (_, edit) = get(&fixture.app, &format!("{BASE}/{id}/edit"), &admin).await;
        let body = format!(
            "{}&name={name}&url={}&active=1&events%5B%5D=item.update",
            common::form_fields(&edit, FORM),
            allowed_url(fixture)
        );
        let (status, _, _) = post(&fixture.app, &format!("{BASE}/{id}/edit"), &admin, body).await;
        assert!(status.is_redirection(), "edit saved: {status}");
        let (_, _, events, kept, _) = row_named(fixture, &name).await.unwrap();
        assert_eq!(events, json!(["item.update"]));
        assert_eq!(kept, secret, "an edit leaves the secret alone");
    });
}

/// (c) The URL rule: https, or http to a destination the operator allowed.
#[test]
fn a_url_the_plugin_could_not_reach_is_refused() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let name = unique_name();
        forget_named(fixture, &name);

        for bad in [
            "ftp://example.com/hook",
            "http://example.com/hook",
            "http://127.0.0.1:1/hook",
            "not a url",
            "javascript:alert(1)",
        ] {
            let fields = format!(
                "name={name}&url={}&active=1&events%5B%5D=item.insert",
                urlencoding::encode(bad)
            );
            let (status, _, html) = submit_add(fixture, &admin, &fields).await;
            assert_eq!(status, StatusCode::OK, "{bad} shows the form again");
            assert!(
                html.contains("aria-invalid=\"true\""),
                "{bad} marks the field"
            );
            assert!(html.contains("URL"), "{bad} says what is wrong");
            assert!(
                row_named(fixture, &name).await.is_none(),
                "{bad} stored nothing"
            );
        }

        let fields = format!(
            "name={name}&url={}&active=1&events%5B%5D=item.insert",
            urlencoding::encode("https://example.com/hook")
        );
        let (status, ..) = submit_add(fixture, &admin, &fields).await;
        assert!(status.is_redirection(), "https is accepted: {status}");
        let fields = add_fields(fixture, &format!("{name}-b"), &["item.insert"]);
        forget_named(fixture, &format!("{name}-b"));
        let (status, ..) = submit_add(fixture, &admin, &fields).await;
        assert!(
            status.is_redirection(),
            "an allowed http destination: {status}"
        );
    });
}

/// (d) An endpoint listens for something.
#[test]
fn an_empty_event_list_is_refused() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let name = unique_name();
        forget_named(fixture, &name);

        let fields = add_fields(fixture, &name, &[]);
        let (status, _, html) = submit_add(fixture, &admin, &fields).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("aria-invalid=\"true\""));
        assert!(row_named(fixture, &name).await.is_none());

        let fields = add_fields(fixture, &name, &["item.nonsense"]);
        let (status, ..) = submit_add(fixture, &admin, &fields).await;
        assert_eq!(status, StatusCode::OK, "an event nobody sends is refused");
        assert!(row_named(fixture, &name).await.is_none());
    });
}

/// (e) Rotating replaces the secret and shows the new one once.
#[test]
fn rotating_replaces_the_secret_and_shows_the_new_one_once() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let id = endpoint(fixture, "old-secret-value", true).await;

        let (_, list) = get(&fixture.app, BASE, &admin).await;
        let body = common::form_fields(&list, ACTIONS);
        let (status, location, _) =
            post(&fixture.app, &format!("{BASE}/{id}/rotate"), &admin, body).await;
        assert!(status.is_redirection(), "rotated: {status}");

        let secret: String = sqlx::query_scalar("SELECT secret FROM webhook WHERE id = $1")
            .bind(id)
            .fetch_one(&fixture.app.db)
            .await
            .unwrap();
        assert_ne!(secret, "old-secret-value");
        assert_eq!(secret.len(), 64);

        let (_, page) = get(&fixture.app, location.as_deref().unwrap(), &admin).await;
        assert!(page.contains(&secret), "the next page shows the new secret");
        let (_, again) = get(&fixture.app, location.as_deref().unwrap(), &admin).await;
        assert!(!again.contains(&secret), "and only once");
        assert!(!again.contains("old-secret-value"));
    });
}

/// (f) A test event is queued, and arrives signed once the queue drains.
#[test]
fn a_test_event_is_queued_and_delivered_signed() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let secret = "ping-secret-b93b";
        let id = endpoint(fixture, secret, true).await;
        let path = format!("/hook/{id}");

        let (_, list) = get(&fixture.app, BASE, &admin).await;
        let body = common::form_fields(&list, ACTIONS);
        let (status, ..) = post(&fixture.app, &format!("{BASE}/{id}/test"), &admin, body).await;
        assert!(status.is_redirection(), "queued: {status}");

        let jobs = queued(fixture).await;
        assert_eq!(jobs.len(), 1, "one job: {jobs:?}");
        assert_eq!(jobs[0]["webhook_id"], id.to_string());
        assert_eq!(jobs[0]["event"], "webhook.ping");
        assert_eq!(jobs[0]["payload"]["event"], "webhook.ping");
        assert!(jobs[0]["payload"]["entity"].is_null());
        assert!(jobs[0]["payload"]["delivery"].is_string());
        assert!(jobs[0]["payload"]["timestamp"].is_i64());
        let before = fixture
            .receiver
            .hits
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.path == path)
            .count();
        assert_eq!(before, 0, "nothing is sent from the request");

        drain(fixture).await;
        let hits: Vec<Hit> = fixture
            .receiver
            .hits
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.path == path)
            .cloned()
            .collect();
        assert_eq!(hits.len(), 1, "{hits:?}");
        let hit = &hits[0];
        assert_eq!(hit.headers["x-trovato-event"], "webhook.ping");
        assert_eq!(
            hit.headers["x-trovato-signature"],
            sign(secret, &hit.headers["x-trovato-timestamp"], &hit.body)
        );

        let (_, log) = get(&fixture.app, &format!("{BASE}/{id}/deliveries"), &admin).await;
        assert!(log.contains("webhook.ping"), "the log lists the ping");
        assert!(log.contains("sent"));
    });
}

/// (g) Redeliver queues the stored payload again under a new delivery id.
#[test]
fn redeliver_queues_the_stored_payload_under_a_new_delivery_id() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let id = endpoint(fixture, "redeliver-secret", true).await;
        let old = delivery(fixture, id, "failed").await;

        let (status, log) = get(&fixture.app, &format!("{BASE}/{id}/deliveries"), &admin).await;
        assert_eq!(status, StatusCode::OK);
        assert!(log.contains("ok from receiver"), "the response is shown");
        let body = common::form_fields(&log, ACTIONS);
        let (status, ..) = post(
            &fixture.app,
            &format!("{BASE}/{id}/deliveries/{old}/redeliver"),
            &admin,
            body,
        )
        .await;
        assert!(status.is_redirection(), "queued: {status}");

        let jobs = queued(fixture).await;
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0]["webhook_id"], id.to_string());
        assert_eq!(jobs[0]["event"], "item.insert");
        let payload = &jobs[0]["payload"];
        let fresh = payload["delivery"].as_str().unwrap();
        assert_ne!(fresh, old, "a new delivery id");
        assert!(Uuid::parse_str(fresh).is_ok());
        assert_eq!(payload["entity"]["content_type"], "page");

        // A delivery of another endpoint is not this endpoint's to redeliver.
        let other = endpoint(fixture, "other", true).await;
        let (_, list) = get(&fixture.app, BASE, &admin).await;
        let body = common::form_fields(&list, ACTIONS);
        let (status, ..) = post(
            &fixture.app,
            &format!("{BASE}/{other}/deliveries/{old}/redeliver"),
            &admin,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(queued(fixture).await.len(), 1);
    });
}

/// (h) Delete asks first, then removes the endpoint and its deliveries.
#[test]
fn delete_asks_first_and_removes_the_endpoint_and_its_deliveries() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let id = endpoint(fixture, "doomed", true).await;
        delivery(fixture, id, "sent").await;

        let (status, page) = get(&fixture.app, &format!("{BASE}/{id}/delete"), &admin).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            common::form_in(&page, DELETE_FORM).is_some(),
            "a confirmation form"
        );
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM webhook WHERE id = $1)")
                .bind(id)
                .fetch_one(&fixture.app.db)
                .await
                .unwrap();
        assert!(exists, "asking deletes nothing");

        let body = common::form_fields(&page, DELETE_FORM);
        let (status, ..) = post(&fixture.app, &format!("{BASE}/{id}/delete"), &admin, body).await;
        assert!(status.is_redirection(), "deleted: {status}");
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM webhook WHERE id = $1)")
                .bind(id)
                .fetch_one(&fixture.app.db)
                .await
                .unwrap();
        assert!(!exists);
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM webhook_delivery WHERE webhook_id = $1")
                .bind(id.to_string())
                .fetch_one(&fixture.app.db)
                .await
                .unwrap();
        assert_eq!(left, 0, "its deliveries went with it");
    });
}

/// Every write route of the pages, for an endpoint and one of its deliveries.
fn write_paths(id: Uuid, delivery: &str) -> Vec<String> {
    vec![
        format!("{BASE}/add"),
        format!("{BASE}/{id}/edit"),
        format!("{BASE}/{id}/delete"),
        format!("{BASE}/{id}/rotate"),
        format!("{BASE}/{id}/test"),
        format!("{BASE}/{id}/deliveries/{delivery}/redeliver"),
    ]
}

/// (a) Each of the six writes answers 404 with the plugin disabled, 403 without the
/// permission, and refuses an administrator's post with no CSRF token; none changes state.
#[test]
fn every_write_is_gated_by_plugin_permission_and_csrf() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let (_, plain) = user_holding(&fixture.app, "b93b-plain", &["access content"]).await;
        let id = endpoint(fixture, "gated-secret", true).await;
        let old = delivery(fixture, id, "failed").await;
        let paths = write_paths(id, &old);

        let unchanged = |label: &'static str| async move {
            let (stored, secret, active): (String, String, bool) =
                sqlx::query_as("SELECT name, secret, active FROM webhook WHERE id = $1")
                    .bind(id)
                    .fetch_one(&fixture.app.db)
                    .await
                    .unwrap_or_else(|_| panic!("{label}: the endpoint is gone"));
            assert_eq!(stored, "b93b seeded", "{label}");
            assert_eq!(secret, "gated-secret", "{label}");
            assert!(active, "{label}");
            assert!(
                queued(fixture).await.is_empty(),
                "{label}: a job was queued"
            );
        };

        for path in &paths {
            let (status, ..) = post(&fixture.app, path, &plain, String::new()).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{path} without the permission"
            );
            let (status, ..) = post(&fixture.app, path, &admin, String::new()).await;
            assert!(
                !status.is_success() && !status.is_redirection(),
                "{path} with no CSRF token: {status}"
            );
        }
        unchanged("refused posts").await;

        fixture.app.state.set_plugin_enabled(PLUGIN, false);
        for path in &paths {
            let (status, ..) = post(&fixture.app, path, &admin, String::new()).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{path} with the plugin disabled"
            );
        }
        fixture.app.state.set_plugin_enabled(PLUGIN, true);
        unchanged("disabled posts").await;
    });
}

/// Redelivering to an endpoint that is not active is refused, as a test event is.
#[test]
fn redeliver_to_an_inactive_endpoint_is_refused() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let id = endpoint(fixture, "inactive-secret", false).await;
        let old = delivery(fixture, id, "failed").await;

        let (_, log) = get(&fixture.app, &format!("{BASE}/{id}/deliveries"), &admin).await;
        let body = common::form_fields(&log, ACTIONS);
        let (status, ..) = post(
            &fixture.app,
            &format!("{BASE}/{id}/deliveries/{old}/redeliver"),
            &admin,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(queued(fixture).await.is_empty(), "nothing queued");
    });
}

/// A log page past the last shows the last page, not an empty history.
#[test]
fn a_log_page_past_the_end_shows_the_last_page() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let id = endpoint(fixture, "paged-secret", true).await;
        delivery(fixture, id, "sent").await;

        let (status, log) = get(
            &fixture.app,
            &format!("{BASE}/{id}/deliveries?page=2"),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            log.contains("ok from receiver"),
            "the existing row is shown"
        );
    });
}

/// The events the form offers are the events the plugin's write taps send.
#[test]
fn the_form_offers_exactly_the_events_the_plugin_sends() {
    run_test(async {
        let fixture = turn().await;
        let admin = admin_cookies(fixture).await;
        let source = std::fs::read_to_string(
            common::project_root().join("plugins/trovato_webhooks/src/lib.rs"),
        )
        .expect("plugin source");
        let mut sent: Vec<String> = Vec::new();
        for call in ["item_event(\"", "entity_event(\""] {
            for part in source.split(call).skip(1) {
                let name = part.split('"').next().unwrap().to_string();
                if !sent.contains(&name) {
                    sent.push(name);
                }
            }
        }
        sent.sort();
        assert_eq!(sent.len(), 9, "the plugin's events: {sent:?}");

        let (_, page) = get(&fixture.app, &format!("{BASE}/add"), &admin).await;
        for event in &sent {
            assert!(
                page.contains(&format!("value=\"{event}\"")),
                "the form offers {event}"
            );
        }
        let offered = page.matches("name=\"events").count();
        assert_eq!(offered, sent.len(), "no event the plugin does not send");
    });
}
