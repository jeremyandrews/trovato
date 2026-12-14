#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `message.send` slot (B318, `docs/design/slots.md`).
//!
//! One contract suite, run against both providers of the slot: the built in
//! provider, which refuses every send so a site with no provider never
//! pretends to deliver, and the Twilio plugin (against a mock HTTP server on
//! `127.0.0.1`, reached through `allow_loopback_http_for_tests`). The rest holds
//! the chain (a certain refusal falls over, an ambiguous failure is retried from
//! the top, a permanent refusal stops), the recipient and body checks, the two
//! caps, and the `message` host interface.
//!
//! Needs PostgreSQL and Redis, and the plugins built by
//! `scripts/ci-build-plugins.sh`.
//!
//! These tests cannot compile on `main`: `services::message`, `MessageConfig`
//! and `RequestServices::with_message` do not exist there.

mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use common::{defer_cleanup, run_test, shared_app};
use sqlx::PgPool;
use trovato_kernel::config::MessageConfig;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::services::mail_transport::TransportError;
use trovato_kernel::services::mail_worker::DrainScope;
use trovato_kernel::services::message::{
    BuiltinMessageTransport, ChainMessageTransport, Delivered, MessageError, MessageService,
    MessageTransport, MessageWorker, OutgoingMessage, PluginMessageTransport,
};
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};
use uuid::Uuid;

const TWILIO: &str = "trovato_message_twilio";
const SENDER_FIXTURE: &str = "test_message_send";
const SID: &str = "ACb318000000000000000000000000000";
const TOKEN: &str = "b318-token-not-real";

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

/// The Twilio plugin reads its settings from `site_config`, which every test
/// shares, so tests that use it take turns.
static TWILIO_TURN: std::sync::LazyLock<Arc<tokio::sync::Mutex<()>>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

fn dispatcher() -> Arc<TapDispatcher> {
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    for name in [TWILIO, SENDER_FIXTURE] {
        runtime
            .load_plugin(&plugins_dir().join(name))
            .unwrap_or_else(|e| {
                panic!("load '{name}': {e:#}\nbuild it first: ./scripts/ci-build-plugins.sh")
            });
    }
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    Arc::new(TapDispatcher::new(runtime, registry))
}

fn background_services(db: &PgPool, dispatcher: &Arc<TapDispatcher>) -> RequestServices {
    RequestServices::for_background(db.clone(), None, None, reqwest::Client::new())
        .with_plugin_runtime(Arc::clone(dispatcher.runtime()))
}

fn twilio_transport(db: &PgPool) -> Arc<PluginMessageTransport> {
    let dispatcher = dispatcher();
    let services = background_services(db, &dispatcher);
    Arc::new(PluginMessageTransport::new(TWILIO, dispatcher, services))
}

/// Set a Twilio site variable for this test. Only the default tenant's row is
/// touched, and cleanup puts back what was there before.
async fn set_variable(db: &PgPool, name: &str, value: &str) {
    let key = format!("plugin.{TWILIO}.{name}");
    let tenant = trovato_kernel::models::DEFAULT_TENANT_ID;
    let before: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2")
            .bind(tenant)
            .bind(&key)
            .fetch_optional(db)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, $2, to_jsonb($3::text)) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(tenant)
    .bind(&key)
    .bind(value)
    .execute(db)
    .await
    .unwrap();
    let db = db.clone();
    defer_cleanup(move || async move {
        match before {
            Some(v) => {
                sqlx::query("UPDATE site_config SET value = $3 WHERE tenant_id = $1 AND key = $2")
                    .bind(tenant)
                    .bind(key)
                    .bind(v)
                    .execute(&db)
                    .await
                    .ok()
            }
            None => sqlx::query("DELETE FROM site_config WHERE tenant_id = $1 AND key = $2")
                .bind(tenant)
                .bind(key)
                .execute(&db)
                .await
                .ok(),
        };
    });
}

// ---------------------------------------------------------------------------
// A mock Twilio
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Captured {
    path: String,
    authorization: Option<String>,
    form: Vec<(String, String)>,
}

impl Captured {
    fn field(&self, name: &str) -> Option<&str> {
        self.form
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone)]
struct MockState {
    seen: Arc<Mutex<Vec<Captured>>>,
    script: Arc<Mutex<VecDeque<(u16, String)>>>,
    fallback: Arc<Mutex<(u16, String)>>,
}

struct MockTwilio {
    port: u16,
    state: MockState,
    task: tokio::task::JoinHandle<()>,
}

const OK_BODY: &str = r#"{"sid":"SM00000000000000000000000000000001","status":"queued"}"#;

fn messages_path() -> String {
    format!("/2010-04-01/Accounts/{SID}/Messages.json")
}

impl MockTwilio {
    async fn start() -> Self {
        let state = MockState {
            seen: Arc::default(),
            script: Arc::default(),
            fallback: Arc::new(Mutex::new((201, OK_BODY.to_string()))),
        };
        async fn handle(
            State(s): State<MockState>,
            uri: Uri,
            headers: HeaderMap,
            body: String,
        ) -> (StatusCode, String) {
            s.seen.lock().unwrap().push(Captured {
                path: uri.path().to_string(),
                authorization: headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
                form: url::form_urlencoded::parse(body.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect(),
            });
            let (status, body) = s
                .script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| s.fallback.lock().unwrap().clone());
            (StatusCode::from_u16(status).unwrap(), body)
        }
        let app = axum::Router::new()
            .fallback(axum::routing::post(handle))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        trovato_kernel::host::allow_loopback_http_for_tests(&format!(
            "http://127.0.0.1:{port}{}",
            messages_path()
        ));
        Self { port, state, task }
    }

    fn answer_with(&self, status: u16, body: &str) {
        *self.state.fallback.lock().unwrap() = (status, body.to_string());
    }

    fn seen(&self) -> Vec<Captured> {
        self.state.seen.lock().unwrap().clone()
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}{}", self.port, messages_path())
    }
}

impl Drop for MockTwilio {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Twilio set up against a mock: holds the turn until cleanup has run.
async fn twilio_backend(db: &PgPool) -> MockTwilio {
    common::hold_until_cleanup(TWILIO_TURN.clone().lock_owned().await);
    let mock = MockTwilio::start().await;
    set_variable(db, "account_sid", SID).await;
    set_variable(db, "auth_token", TOKEN).await;
    set_variable(db, "from", "+15005550006").await;
    set_variable(db, "api_url", &mock.url()).await;
    mock
}

// ---------------------------------------------------------------------------
// Scripted in process providers
// ---------------------------------------------------------------------------

/// A provider that answers from a script and remembers what it was handed.
struct Scripted {
    name: &'static str,
    answer: Mutex<Result<Delivered, TransportError>>,
    seen: Mutex<Vec<OutgoingMessage>>,
}

impl Scripted {
    fn new(name: &'static str, answer: Result<Delivered, TransportError>) -> Arc<Self> {
        Arc::new(Self {
            name,
            answer: Mutex::new(answer),
            seen: Mutex::new(Vec::new()),
        })
    }
    fn accepting(name: &'static str) -> Arc<Self> {
        Self::new(
            name,
            Ok(Delivered {
                provider: name.to_string(),
                reference: Some("ref-1".to_string()),
            }),
        )
    }
    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

#[async_trait]
impl MessageTransport for Scripted {
    async fn deliver(&self, message: &OutgoingMessage) -> Result<Delivered, TransportError> {
        self.seen.lock().unwrap().push(message.clone());
        self.answer.lock().unwrap().clone()
    }
    fn sender_name(&self) -> String {
        self.name.to_string()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A site of its own for one test, removed afterwards with its messages.
async fn site(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name, data) VALUES ($1, $2, $3, '{}')")
        .bind(id)
        .bind(format!("B318 site {}", id.simple()))
        .bind(format!("b318_{}", id.simple()))
        .execute(pool)
        .await
        .expect("create a test site");
    let pool = pool.clone();
    defer_cleanup(move || async move {
        // The outbox rows go with the site (`ON DELETE CASCADE`).
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    id
}

fn config(daily: i64, hourly: i64) -> MessageConfig {
    MessageConfig {
        daily_limit: daily,
        recipient_hourly_limit: hourly,
        max_attempts: 5,
        ..MessageConfig::default()
    }
}

fn service(
    pool: &PgPool,
    transport: Option<Arc<dyn MessageTransport>>,
    cfg: MessageConfig,
) -> Arc<MessageService> {
    Arc::new(MessageService::new(pool.clone(), transport, cfg))
}

/// A number no test shares with another.
fn number() -> String {
    let n = Uuid::now_v7().as_u128() % 10_000_000_000;
    format!("+4477{n:010}")
}

#[derive(sqlx::FromRow)]
struct Row {
    status: String,
    attempts: i32,
    last_error: Option<String>,
    sent_via: Option<String>,
    reference: Option<String>,
    sender: Option<String>,
    recipient: String,
    origin: String,
    wait: f64,
}

async fn row(pool: &PgPool, id: i64) -> Row {
    sqlx::query_as(
        "SELECT status, attempts, last_error, sent_via, provider_reference AS reference, \
                sender, recipient, origin, \
                EXTRACT(EPOCH FROM (next_attempt_at - now()))::float8 AS wait \
         FROM message_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn count(pool: &PgPool, tenant: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// The contract, against both providers
// ---------------------------------------------------------------------------

/// The built in provider refuses every send: nothing is queued, and the error
/// says there is no provider, so a site without one never pretends to deliver.
#[test]
fn the_built_in_provider_refuses_every_send_and_queues_nothing() {
    run_test(async {
        let app = shared_app().await;
        let tenant = site(&app.db).await;
        // `builtin` alone is no transport at all.
        let svc = service(&app.db, None, config(200, 5));
        let e = svc
            .queue(tenant, &number(), "Hello", "test")
            .await
            .unwrap_err();
        assert!(matches!(e, MessageError::NoProvider), "{e:?}");
        assert!(
            e.to_string().contains("no message provider configured"),
            "{e}"
        );
        assert_eq!(count(&app.db, tenant).await, 0, "nothing is queued");

        // And the provider itself, asked directly, refuses, certain nothing was
        // accepted (so it never ends a chain it is named in).
        let builtin = BuiltinMessageTransport;
        let message = OutgoingMessage {
            message_id: "msg-1".into(),
            to: number(),
            body: "Hello".into(),
            sender: None,
        };
        let refused = builtin.deliver(&message).await.unwrap_err();
        assert!(!refused.permanent && refused.not_accepted, "{refused}");
        assert!(
            refused.message.contains("no message provider configured"),
            "{refused}"
        );
        assert_eq!(builtin.sender_name(), "builtin");
    });
}

#[test]
fn the_twilio_plugin_meets_the_message_send_contract() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let mock = twilio_backend(db).await;
        let tenant = site(db).await;
        let svc = service(db, Some(twilio_transport(db)), config(200, 50));
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let name = "Twilio plugin";

        // Accepted: sent once, recorded with this provider, with the reference.
        let to = number();
        let id = svc.queue(tenant, &to, "Hello there", "cli").await.unwrap();
        let stats = worker.drain().await.unwrap();
        let r = row(db, id).await;
        assert_eq!(stats.sent, 1, "{name}: {stats:?} {:?}", r.last_error);
        assert_eq!(r.status, "sent");
        assert_eq!(r.origin, "cli");
        assert_eq!(r.sent_via.as_deref(), Some("plugin:trovato_message_twilio"));
        assert_eq!(
            r.reference.as_deref(),
            Some("SM00000000000000000000000000000001")
        );
        let seen: Vec<_> = mock
            .seen()
            .into_iter()
            .filter(|c| c.field("To") == Some(to.as_str()))
            .collect();
        assert_eq!(seen.len(), 1, "delivered exactly once");
        assert_eq!(seen[0].path, messages_path());
        assert_eq!(seen[0].field("Body"), Some("Hello there"));
        assert_eq!(seen[0].field("From"), Some("+15005550006"));
        use base64::Engine as _;
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{SID}:{TOKEN}"))
        );
        assert_eq!(seen[0].authorization.as_deref(), Some(expected.as_str()));
        assert!(
            !seen[0].form.iter().any(|(_, v)| v.contains(TOKEN)),
            "the token is never in the form"
        );

        // Temporary (503, 401, 429): retried with backoff, never failed, never sent.
        for status in [503_u16, 401, 429] {
            mock.answer_with(status, r#"{"code":20003,"message":"try later"}"#);
            let id = svc
                .queue(tenant, &number(), "Retry me", "cli")
                .await
                .unwrap();
            let stats = worker.drain().await.unwrap();
            assert_eq!(stats.retried, 1, "{name} {status}: {stats:?}");
            let r = row(db, id).await;
            assert_eq!(r.status, "queued", "{status}");
            assert_eq!(r.attempts, 1);
            assert!(r.wait > 0.0, "backoff, not an immediate retry ({})", r.wait);
            assert!(r.last_error.is_some(), "the reason is kept");
            assert_eq!(r.sent_via, None);
        }

        // 400 with a code that is about the account, not the message: temporary.
        mock.answer_with(
            400,
            r#"{"code":21606,"message":"The From phone number is not valid"}"#,
        );
        let id = svc
            .queue(tenant, &number(), "Account", "cli")
            .await
            .unwrap();
        assert_eq!(worker.drain().await.unwrap().retried, 1);
        assert_eq!(row(db, id).await.status, "queued");

        // Permanent (400 with a code refusing the number): stopped at once.
        mock.answer_with(
            400,
            r#"{"code":21211,"message":"The 'To' number is not a valid phone number"}"#,
        );
        let id = svc.queue(tenant, &number(), "Nope", "cli").await.unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.failed, 1, "{name}: {stats:?}");
        let r = row(db, id).await;
        assert_eq!(r.status, "failed");
        assert_eq!(r.attempts, 1, "not retried");
        assert!(r.last_error.unwrap().starts_with("failed:"));
    });
}

#[test]
fn the_operator_sender_id_reaches_the_provider_and_the_row() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let mock = twilio_backend(db).await;
        let tenant = site(db).await;
        let mut cfg = config(200, 50);
        cfg.sender = Some("+15005550001".to_string());
        let svc = service(db, Some(twilio_transport(db)), cfg);
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let to = number();
        let id = svc.queue(tenant, &to, "Who am I", "cli").await.unwrap();
        assert_eq!(worker.drain().await.unwrap().sent, 1);
        assert_eq!(row(db, id).await.sender.as_deref(), Some("+15005550001"));
        let seen: Vec<_> = mock
            .seen()
            .into_iter()
            .filter(|c| c.field("To") == Some(to.as_str()))
            .collect();
        assert_eq!(seen[0].field("From"), Some("+15005550001"));
    });
}

// ---------------------------------------------------------------------------
// The chain
// ---------------------------------------------------------------------------

#[test]
fn a_temporary_refusal_falls_over_to_the_next_provider() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let mock = twilio_backend(db).await;
        mock.answer_with(503, r#"{"code":20500,"message":"down"}"#);
        let tenant = site(db).await;
        let second = Scripted::accepting("plugin:second");
        let chain = ChainMessageTransport::new(vec![
            twilio_transport(db) as Arc<dyn MessageTransport>,
            Arc::clone(&second) as Arc<dyn MessageTransport>,
        ]);
        let svc = service(db, Some(Arc::new(chain)), config(200, 50));
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let to = number();
        let id = svc.queue(tenant, &to, "Over", "cli").await.unwrap();
        assert_eq!(worker.drain().await.unwrap().sent, 1);
        let r = row(db, id).await;
        assert_eq!(r.sent_via.as_deref(), Some("plugin:second"));
        assert_eq!(r.reference.as_deref(), Some("ref-1"));
        assert_eq!(second.calls(), 1);
        let to_twilio = mock
            .seen()
            .iter()
            .filter(|c| c.field("To") == Some(to.as_str()))
            .count();
        assert_eq!(to_twilio, 1, "the first provider was tried once");
    });
}

#[test]
fn an_ambiguous_failure_is_retried_from_the_top_and_never_falls_over() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let mock = twilio_backend(db).await;
        // A dead port is not a certain refusal:
        // the message may have been taken. Point at a port nothing listens on.
        let dead = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            format!("http://127.0.0.1:{port}{}", messages_path())
        };
        trovato_kernel::host::allow_loopback_http_for_tests(&dead);
        set_variable(db, "api_url", &dead).await;
        let tenant = site(db).await;
        let second = Scripted::accepting("plugin:second");
        let chain = ChainMessageTransport::new(vec![
            twilio_transport(db) as Arc<dyn MessageTransport>,
            Arc::clone(&second) as Arc<dyn MessageTransport>,
        ]);
        let svc = service(db, Some(Arc::new(chain)), config(200, 50));
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let id = svc.queue(tenant, &number(), "Maybe", "cli").await.unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.retried, 1, "{stats:?}");
        assert_eq!(second.calls(), 0, "never sent twice");
        let r = row(db, id).await;
        assert_eq!(r.status, "queued");
        assert!(r.wait > 0.0);
        assert!(mock.seen().is_empty());
    });
}

#[test]
fn an_ambiguous_chain_row_resumes_from_the_first_provider_when_due_again() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let first = Scripted::new("plugin:first", Err(TransportError::temporary("unsure")));
        let second = Scripted::accepting("plugin:second");
        let chain = ChainMessageTransport::new(vec![
            Arc::clone(&first) as Arc<dyn MessageTransport>,
            Arc::clone(&second) as Arc<dyn MessageTransport>,
        ]);
        let svc = service(db, Some(Arc::new(chain)), config(200, 50));
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let id = svc.queue(tenant, &number(), "Top", "cli").await.unwrap();
        assert_eq!(worker.drain().await.unwrap().retried, 1);
        assert_eq!((first.calls(), second.calls()), (1, 0));
        // Due again, and the first provider now refuses for certain: the
        // attempt starts at the first provider, then falls over to the second.
        *first.answer.lock().unwrap() = Err(TransportError::temporary_not_accepted("no"));
        sqlx::query("UPDATE message_outbox SET next_attempt_at = now() WHERE id = $1")
            .bind(id)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(worker.drain().await.unwrap().sent, 1);
        assert_eq!((first.calls(), second.calls()), (2, 1));
        let r = row(db, id).await;
        assert_eq!(r.status, "sent");
        assert_eq!(r.sent_via.as_deref(), Some("plugin:second"));
    });
}

#[test]
fn a_gateway_timeout_may_have_reached_twilio_so_it_never_falls_over() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let mock = twilio_backend(db).await;
        mock.answer_with(504, "");
        let tenant = site(db).await;
        let second = Scripted::accepting("plugin:second");
        let chain = ChainMessageTransport::new(vec![
            twilio_transport(db) as Arc<dyn MessageTransport>,
            Arc::clone(&second) as Arc<dyn MessageTransport>,
        ]);
        let svc = service(db, Some(Arc::new(chain)), config(200, 50));
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let id = svc.queue(tenant, &number(), "Slow", "cli").await.unwrap();
        assert_eq!(worker.drain().await.unwrap().retried, 1);
        assert_eq!(second.calls(), 0, "a 504 is not a certain refusal");
        assert_eq!(row(db, id).await.status, "queued");
    });
}

#[test]
fn a_permanent_refusal_stops_the_chain() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let mock = twilio_backend(db).await;
        mock.answer_with(400, r#"{"code":21610,"message":"unsubscribed"}"#);
        let tenant = site(db).await;
        let second = Scripted::accepting("plugin:second");
        let chain = ChainMessageTransport::new(vec![
            twilio_transport(db) as Arc<dyn MessageTransport>,
            Arc::clone(&second) as Arc<dyn MessageTransport>,
        ]);
        let svc = service(db, Some(Arc::new(chain)), config(200, 50));
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let id = svc.queue(tenant, &number(), "No", "cli").await.unwrap();
        assert_eq!(worker.drain().await.unwrap().failed, 1);
        assert_eq!(row(db, id).await.status, "failed");
        assert_eq!(second.calls(), 0);
    });
}

#[test]
fn the_message_id_is_stable_across_retries() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let flaky = Scripted::new("plugin:flaky", Err(TransportError::temporary("later")));
        let svc = service(
            db,
            Some(Arc::clone(&flaky) as Arc<dyn MessageTransport>),
            config(200, 50),
        );
        let worker = MessageWorker::new(&svc, DrainScope::Tenant(tenant));
        let id = svc.queue(tenant, &number(), "Again", "cli").await.unwrap();
        worker.drain().await.unwrap();
        // Make it due again, as the backoff would.
        sqlx::query("UPDATE message_outbox SET next_attempt_at = now() WHERE id = $1")
            .bind(id)
            .execute(db)
            .await
            .unwrap();
        worker.drain().await.unwrap();
        let seen = flaky.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].message_id, seen[1].message_id);
        assert_eq!(seen[0].message_id, svc.message_id(id));
    });
}

// ---------------------------------------------------------------------------
// Recipients and bodies
// ---------------------------------------------------------------------------

#[test]
fn a_recipient_that_does_not_normalise_to_e164_is_refused_before_queueing() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let svc = service(db, Some(Scripted::accepting("p")), config(200, 50));
        for bad in [
            "",
            "07911 123456",
            "not a number",
            "+0123456789",
            "+12",
            "+1234567890123456",
            "415-555-0100",
        ] {
            let e = svc.queue(tenant, bad, "Hi", "cli").await.unwrap_err();
            assert!(matches!(e, MessageError::InvalidRecipient), "{bad}: {e:?}");
        }
        assert_eq!(count(db, tenant).await, 0);

        // A number with a country prefix is stored in its E.164 form.
        let id = svc
            .queue(tenant, "+44 (7700) 900-123", "Hi", "cli")
            .await
            .unwrap();
        assert_eq!(row(db, id).await.recipient, "+447700900123");
        let id = svc.queue(tenant, "0044 7700 900124", "Hi", "cli").await;
        assert_eq!(row(db, id.unwrap()).await.recipient, "+447700900124");
    });
}

#[test]
fn a_body_must_be_text_of_at_most_1600_characters() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let svc = service(db, Some(Scripted::accepting("p")), config(200, 50));
        for bad in [String::new(), "   ".to_string(), "x".repeat(1601)] {
            let e = svc.queue(tenant, &number(), &bad, "cli").await.unwrap_err();
            assert!(matches!(e, MessageError::InvalidBody(_)), "{e:?}");
        }
        // 1600 characters, counted as characters and not bytes.
        svc.queue(tenant, &number(), &"é".repeat(1600), "cli")
            .await
            .unwrap();
        assert_eq!(count(db, tenant).await, 1);
    });
}

// ---------------------------------------------------------------------------
// The caps
// ---------------------------------------------------------------------------

#[test]
fn the_daily_cap_holds_and_is_enforced_before_queueing() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let other = site(db).await;
        let svc = service(db, Some(Scripted::accepting("p")), config(3, 50));
        for _ in 0..3 {
            svc.queue(tenant, &number(), "ok", "cli").await.unwrap();
        }
        let e = svc
            .queue(tenant, &number(), "one too many", "cli")
            .await
            .unwrap_err();
        assert!(matches!(e, MessageError::DailyLimit(3)), "{e:?}");
        assert!(e.to_string().contains('3'), "{e}");
        assert_eq!(count(db, tenant).await, 3, "nothing past the cap is queued");
        // Per site: another site is not held back.
        svc.queue(other, &number(), "fine", "cli").await.unwrap();
    });
}

#[test]
fn the_daily_cap_holds_under_concurrent_sends() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let svc = service(db, Some(Scripted::accepting("p")), config(4, 50));
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let svc = Arc::clone(&svc);
            let to = number();
            tasks.push(tokio::spawn(async move {
                svc.queue(tenant, &to, "race", "plugin:loop").await
            }));
        }
        let mut accepted = 0;
        for t in tasks {
            if t.await.unwrap().is_ok() {
                accepted += 1;
            }
        }
        assert_eq!(accepted, 4);
        assert_eq!(count(db, tenant).await, 4);
    });
}

#[test]
fn the_per_recipient_hourly_cap_holds() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let tenant = site(db).await;
        let svc = service(db, Some(Scripted::accepting("p")), config(200, 2));
        let to = number();
        svc.queue(tenant, &to, "1", "cli").await.unwrap();
        // The same number written another way is the same recipient.
        let spaced = format!("{} {}", &to[..4], &to[4..]);
        svc.queue(tenant, &spaced, "2", "cli").await.unwrap();
        let e = svc.queue(tenant, &to, "3", "cli").await.unwrap_err();
        assert!(matches!(e, MessageError::RecipientLimit(2)), "{e:?}");
        assert_eq!(count(db, tenant).await, 2);
        svc.queue(tenant, &number(), "other", "cli").await.unwrap();
    });
}

// ---------------------------------------------------------------------------
// The `message` host interface
// ---------------------------------------------------------------------------

/// A plugin that imports the `message` interface without declaring it does not
/// load, and with it declared the interface resolves.
#[test]
fn a_plugin_without_the_message_interface_cannot_send() {
    let wat = r#"
    (module
      (import "trovato:kernel/message" "message-send"
        (func (param i32 i32 i32 i32 i32 i32) (result i32)))
      (memory (export "memory") 1))
    "#;
    for (label, caps, loads) in [
        ("none", "", false),
        (
            "other",
            "\n[capabilities]\nhost_interfaces = [\"mail\", \"logging\"]\n",
            false,
        ),
        (
            "declared",
            "\n[capabilities]\nhost_interfaces = [\"message\"]\n",
            true,
        ),
    ] {
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("runtime");
        let dir = std::env::temp_dir().join(format!(
            "trovato_b318_message_cap_{label}_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("msgplug.info.toml"),
            format!("name = \"msgplug\"\ndescription = \"x\"\nversion = \"1.0.0\"\n{caps}"),
        )
        .unwrap();
        std::fs::write(dir.join("msgplug.wasm"), wat).unwrap();
        let result = runtime.load_plugin(&dir);
        std::fs::remove_dir_all(&dir).ok();
        if loads {
            result.unwrap_or_else(|e| panic!("[{label}] declared message must load: {e:#}"));
        } else {
            let err = result
                .expect_err("an undeclared message import must not load")
                .to_string();
            assert!(
                err.contains("imports host interface 'message'")
                    && err.contains("does not declare"),
                "[{label}] {err}"
            );
        }
    }
}

/// What the fixture reports after one `message_send`: the id or the code.
async fn fixture_send(
    dispatcher: &Arc<TapDispatcher>,
    services: RequestServices,
    to: &str,
    body: &str,
) -> serde_json::Value {
    use trovato_kernel::tap::DispatchOutcome;
    let state = RequestState::new(UserContext::system_unloaded(), services);
    let input = serde_json::json!({"to": to, "body": body}).to_string();
    match dispatcher
        .dispatch_to_plugin_outcome("tap_queue_worker", &input, SENDER_FIXTURE, state)
        .await
    {
        DispatchOutcome::Ok(r) => serde_json::from_str(&r.output).unwrap(),
        other => panic!("the fixture did not run: {other:?}"),
    }
}

#[test]
fn a_plugin_with_the_interface_queues_a_message_and_gets_its_id() {
    run_test(async {
        let app = shared_app().await;
        let db = &app.db;
        let dispatcher = dispatcher();
        let tenant = trovato_kernel::models::DEFAULT_TENANT_ID;
        let svc = service(db, Some(Scripted::accepting("p")), config(10_000, 10_000));
        let to = number();
        let out = fixture_send(
            &dispatcher,
            background_services(db, &dispatcher).with_message(Arc::clone(&svc)),
            &to,
            "from a plugin",
        )
        .await;
        let id = out["id"].as_str().unwrap_or_else(|| panic!("{out}"));
        let (recipient, origin, body): (String, String, String) = sqlx::query_as(
            "SELECT recipient, origin, body FROM message_outbox \
             WHERE tenant_id = $1 AND recipient = $2",
        )
        .bind(tenant)
        .bind(&to)
        .fetch_one(db)
        .await
        .unwrap();
        let db2 = db.clone();
        let to2 = to.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM message_outbox WHERE recipient = $1")
                .bind(to2)
                .execute(&db2)
                .await
                .ok();
        });
        assert_eq!(recipient, to);
        assert_eq!(origin, "plugin:test_message_send");
        assert_eq!(body, "from a plugin");
        assert!(id.starts_with("msg-"), "{id}");

        // A refusal comes back as a code the plugin can tell apart.
        let out = fixture_send(
            &dispatcher,
            background_services(db, &dispatcher).with_message(Arc::clone(&svc)),
            "not a number",
            "x",
        )
        .await;
        assert_eq!(out["code"], -131, "{out}");

        // No provider configured: its own code, nothing queued.
        let none = service(db, None, config(10_000, 10_000));
        let to = number();
        let out = fixture_send(
            &dispatcher,
            background_services(db, &dispatcher).with_message(none),
            &to,
            "x",
        )
        .await;
        assert_eq!(out["code"], -130, "{out}");
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE recipient = $1")
            .bind(&to)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(n, 0);

        // A body no valid message could have is refused before it is copied
        // or queued.
        let big = "x".repeat(7000);
        let to = number();
        let out = fixture_send(
            &dispatcher,
            background_services(db, &dispatcher).with_message(Arc::clone(&svc)),
            &to,
            &big,
        )
        .await;
        assert_eq!(out["code"], -132, "{out}");
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE recipient = $1")
            .bind(&to)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(n, 0);

        // No message service at all (a serviceless context).
        let out = fixture_send(&dispatcher, background_services(db, &dispatcher), &to, "x").await;
        assert_eq!(out["code"], -10, "{out}");
    });
}
