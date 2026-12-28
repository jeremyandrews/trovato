#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `mail.transport` slot (B315, `docs/design/slots.md`).
//!
//! One contract suite, run against both providers of the slot: the built in
//! SMTP transport (against a loopback SMTP sink) and the Postmark plugin
//! (against a mock HTTP server on `127.0.0.1`, reached through
//! `allow_loopback_http_for_tests`). The same outcomes must come out of both:
//! accepted, a temporary failure retried with backoff, a permanent failure
//! stopped, and the `Message-ID`, `Reply-To`, HTML part, attachments and
//! `List-Unsubscribe` delivered. The rest holds the chain, the routing and the
//! failure rules of a plugin provider.
//!
//! Needs PostgreSQL and Redis, and the plugins built by
//! `scripts/ci-build-plugins.sh`.

mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use common::smtp_sink::SmtpSink;
use common::{defer_cleanup, run_test, shared_app};
use sqlx::PgPool;
use trovato_kernel::config::MailConfig;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::services::email::{Attachment, EmailService, NewMail};
use trovato_kernel::services::mail_slot::{
    ChainMailTransport, PluginMailTransport, RoutedMailTransport,
};
use trovato_kernel::services::mail_transport::{MailTransport, OutgoingMail, SmtpTransport};
use trovato_kernel::services::mail_worker::{DrainScope, Lane, MailWorker};
use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry};
use trovato_test_utils::ports::ReservedPort;
use uuid::Uuid;

const FROM: &str = "noreply@b315.example.test";
const POSTMARK: &str = "trovato_mail_postmark";
const FAULTY: &str = "test_mail_slot_faulty";

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

/// The Postmark plugin reads its settings from `site_config`, which every test
/// shares, so tests that use it take turns, in every process on the database;
/// `slots_test`, which flips the plugin's status, takes the same turn.
static POSTMARK_TURN: common::SiteLock = common::SiteLock::new("plugin:trovato_mail_postmark");

/// Both plugins loaded once, as the kernel loads them.
fn dispatcher() -> Arc<TapDispatcher> {
    dispatcher_with(&PluginConfig::default())
}

/// The same with these settings.
fn dispatcher_with(config: &PluginConfig) -> Arc<TapDispatcher> {
    let mut runtime = PluginRuntime::new(config).expect("create runtime");
    for name in [POSTMARK, FAULTY] {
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

fn plugin_transport(plugin: &str, db: &PgPool) -> Arc<PluginMailTransport> {
    plugin_transport_on(dispatcher(), plugin, db)
}

fn plugin_transport_on(
    dispatcher: Arc<TapDispatcher>,
    plugin: &str,
    db: &PgPool,
) -> Arc<PluginMailTransport> {
    let services = RequestServices::for_background(db.clone(), None, None, reqwest::Client::new())
        .with_plugin_runtime(Arc::clone(dispatcher.runtime()));
    Arc::new(PluginMailTransport::new(plugin, dispatcher, services))
}

/// Set a Postmark site variable for this test. Only the default tenant's row
/// is touched, and cleanup puts back what was there before.
async fn set_variable(db: &PgPool, name: &str, value: &str) {
    let key = format!("plugin.{POSTMARK}.{name}");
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
// A mock Postmark
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Captured {
    token: Option<String>,
    body: serde_json::Value,
}

#[derive(Clone)]
struct MockState {
    seen: Arc<Mutex<Vec<Captured>>>,
    script: Arc<Mutex<VecDeque<(u16, String)>>>,
    fallback: Arc<Mutex<(u16, String)>>,
}

struct MockPostmark {
    port: u16,
    state: MockState,
    task: tokio::task::JoinHandle<()>,
}

const OK_BODY: &str = r#"{"ErrorCode":0,"Message":"OK","MessageID":"x"}"#;

impl MockPostmark {
    async fn start() -> Self {
        let state = MockState {
            seen: Arc::default(),
            script: Arc::default(),
            fallback: Arc::new(Mutex::new((200, OK_BODY.to_string()))),
        };
        async fn handle(
            State(s): State<MockState>,
            headers: HeaderMap,
            body: String,
        ) -> (StatusCode, String) {
            s.seen.lock().unwrap().push(Captured {
                token: headers
                    .get("x-postmark-server-token")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
                body: serde_json::from_str(&body).unwrap_or(serde_json::Value::Null),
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
            .route("/email", axum::routing::post(handle))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        trovato_kernel::host::allow_loopback_http_for_tests(&format!(
            "http://127.0.0.1:{port}/email"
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
        format!("http://127.0.0.1:{}/email", self.port)
    }
}

impl Drop for MockPostmark {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// The contract suite
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Accepted,
    Temporary,
    Permanent,
}

/// What a provider's far end was handed, in terms both providers can answer.
#[derive(Debug, Default)]
struct Seen {
    message_id: Option<String>,
    reply_to: Option<String>,
    list_unsubscribe: Option<String>,
    has_html: bool,
    attachments: Vec<String>,
}

#[async_trait]
trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    /// How the worker records this provider as the sender.
    fn sender(&self) -> &'static str;
    fn transport(&self) -> Arc<dyn MailTransport>;
    /// Make the far end behave as `outcome`; the recipient to mail.
    async fn arrange(&self, outcome: Outcome) -> String;
    /// What the far end received for `recipient`.
    fn seen(&self, recipient: &str) -> Vec<Seen>;
}

fn header(data: &str, name: &str) -> Option<String> {
    let prefix = format!("{}:", name.to_ascii_lowercase());
    // Unfold continuation lines first.
    let unfolded = data.replace("\r\n ", " ").replace("\r\n\t", " ");
    unfolded
        .lines()
        .take_while(|l| !l.is_empty())
        .find(|l| l.to_ascii_lowercase().starts_with(&prefix))
        .map(|l| l[prefix.len()..].trim().to_string())
}

/// SMTP to the live sink, or to a port that closes every connection, as a
/// test chooses.
/// (A sink that is merely stopped keeps the pooled connection it already
/// holds, so it would not look like an outage.)
struct Switchable {
    live: SmtpTransport,
    dead: SmtpTransport,
    down: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl MailTransport for Switchable {
    async fn send(
        &self,
        mail: &OutgoingMail,
    ) -> Result<(), trovato_kernel::services::mail_transport::TransportError> {
        self.pick().send(mail).await
    }
    fn breaker_state(&self) -> Option<&'static str> {
        self.pick().breaker_state()
    }
}

impl Switchable {
    fn pick(&self) -> &SmtpTransport {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            &self.dead
        } else {
            &self.live
        }
    }
}

struct SmtpBackend {
    sink: SmtpSink,
    transport: Arc<Switchable>,
    /// Held for the backend's life: a port that closes every connection.
    _dead: ReservedPort,
}

impl SmtpBackend {
    async fn new() -> Self {
        let sink = SmtpSink::start().await;
        let dead = ReservedPort::new();
        Self {
            transport: Arc::new(Switchable {
                live: SmtpTransport::new("127.0.0.1", sink.port, None, None, "none").unwrap(),
                dead: SmtpTransport::new("127.0.0.1", dead.port(), None, None, "none").unwrap(),
                down: std::sync::atomic::AtomicBool::new(false),
            }),
            sink,
            _dead: dead,
        }
    }
}

#[async_trait]
impl Backend for SmtpBackend {
    fn name(&self) -> &'static str {
        "built in SMTP"
    }
    fn sender(&self) -> &'static str {
        "builtin"
    }
    fn transport(&self) -> Arc<dyn MailTransport> {
        self.transport.clone()
    }
    async fn arrange(&self, outcome: Outcome) -> String {
        self.transport.down.store(
            outcome == Outcome::Temporary,
            std::sync::atomic::Ordering::SeqCst,
        );
        let tag = Uuid::now_v7().simple();
        match outcome {
            Outcome::Permanent => format!("bounce-{tag}@b315.example.test"),
            _ => format!("reader-{tag}@b315.example.test"),
        }
    }
    fn seen(&self, recipient: &str) -> Vec<Seen> {
        self.sink
            .messages()
            .into_iter()
            .filter(|m| m.recipients.iter().any(|r| r == recipient))
            .map(|m| Seen {
                message_id: header(&m.data, "Message-ID")
                    .map(|v| v.trim_matches(['<', '>']).to_string()),
                reply_to: header(&m.data, "Reply-To"),
                list_unsubscribe: header(&m.data, "List-Unsubscribe")
                    .map(|v| v.trim_matches(['<', '>']).to_string()),
                has_html: m.data.contains("text/html"),
                attachments: if m.data.contains("filename=\"report.txt\"") {
                    vec!["report.txt".to_string()]
                } else {
                    Vec::new()
                },
            })
            .collect()
    }
}

struct PostmarkBackend {
    mock: MockPostmark,
    transport: Arc<PluginMailTransport>,
}

impl PostmarkBackend {
    async fn new(db: &PgPool) -> Self {
        // Held until this test's cleanups have run, so the next test's
        // variables are not deleted by this one's cleanup.
        POSTMARK_TURN.hold().await;
        let mock = MockPostmark::start().await;
        set_variable(db, "server_token", "test-token-not-real").await;
        set_variable(db, "api_url", &mock.url()).await;
        Self {
            mock,
            transport: plugin_transport(POSTMARK, db),
        }
    }
}

#[async_trait]
impl Backend for PostmarkBackend {
    fn name(&self) -> &'static str {
        "Postmark plugin"
    }
    fn sender(&self) -> &'static str {
        "plugin:trovato_mail_postmark"
    }
    fn transport(&self) -> Arc<dyn MailTransport> {
        self.transport.clone()
    }
    async fn arrange(&self, outcome: Outcome) -> String {
        match outcome {
            Outcome::Accepted => self.mock.answer_with(200, OK_BODY),
            Outcome::Temporary => self
                .mock
                .answer_with(503, r#"{"ErrorCode":100,"Message":"maintenance"}"#),
            Outcome::Permanent => self
                .mock
                .answer_with(422, r#"{"ErrorCode":406,"Message":"Inactive recipient"}"#),
        }
        format!("reader-{}@b315.example.test", Uuid::now_v7().simple())
    }
    fn seen(&self, recipient: &str) -> Vec<Seen> {
        self.mock
            .seen()
            .into_iter()
            .filter(|c| c.body["To"] == recipient)
            .map(|c| {
                let headers = c.body["Headers"].as_array().cloned().unwrap_or_default();
                let find = |n: &str| {
                    headers
                        .iter()
                        .find(|h| h["Name"] == n)
                        .and_then(|h| h["Value"].as_str())
                        .map(|v| v.trim_matches(['<', '>']).to_string())
                };
                Seen {
                    message_id: find("Message-ID"),
                    reply_to: c.body["ReplyTo"].as_str().map(str::to_string),
                    list_unsubscribe: find("List-Unsubscribe"),
                    has_html: c.body["HtmlBody"].is_string(),
                    attachments: c.body["Attachments"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x["Name"].as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                }
            })
            .collect()
    }
}

/// A site of its own for one test, removed afterwards with its mail.
async fn site(pool: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name, data) VALUES ($1, $2, $3, '{}')")
        .bind(id)
        .bind(format!("B315 site {}", id.simple()))
        .bind(format!("b315_{}", id.simple()))
        .execute(pool)
        .await
        .expect("create a test site");
    // The site's own `Reply-To`.
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) \
         VALUES ($1, 'site_mail', to_jsonb('owner@b315.example.test'::text))",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("set the site's address");
    let pool = pool.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM site_config WHERE tenant_id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    id
}

fn service(pool: &PgPool, transport: Arc<dyn MailTransport>, attempts: i32) -> Arc<EmailService> {
    Arc::new(EmailService::new(
        pool.clone(),
        transport,
        FROM.to_string(),
        "http://localhost:3000".to_string(),
        MailConfig {
            max_attempts: attempts,
            ..MailConfig::default()
        },
    ))
}

fn full_mail(to: &str, bulk: bool) -> NewMail {
    full_mail_as(to, bulk, "Contract")
}

fn full_mail_as(to: &str, bulk: bool, subject: &str) -> NewMail {
    let base = if bulk {
        NewMail::bulk("b315", to, subject, "Plain body", "https://blog.test/u/abc")
    } else {
        NewMail::notification("b315", to, subject, "Plain body")
    };
    base.html(Some("<p>Plain body</p>".to_string()))
        .attachments(vec![Attachment {
            filename: "report.txt".to_string(),
            content_type: "text/plain".to_string(),
            bytes: b"attached".to_vec(),
        }])
}

/// `(status, attempts, last_error, sent_via, seconds until the next attempt)`.
async fn row(pool: &PgPool, id: i64) -> (String, i32, Option<String>, Option<String>, f64) {
    sqlx::query_as(
        "SELECT status, attempts, last_error, sent_via, \
                EXTRACT(EPOCH FROM (next_attempt_at - now()))::float8 \
         FROM mail_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn contract_suite(db: &PgPool, backend: &dyn Backend) {
    let name = backend.name();
    let tenant = site(db).await;
    let mail = service(db, backend.transport(), 5);
    let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));

    // Accepted: sent once, recorded with this provider as the sender, with
    // every field delivered.
    let to = backend.arrange(Outcome::Accepted).await;
    let id = mail
        .queue_now(full_mail(&to, true).tenant(tenant))
        .await
        .unwrap()
        .unwrap();
    let stats = worker.drain().await.unwrap();
    let (status, _, error, sent_via, _) = row(db, id).await;
    assert_eq!(stats.sent, 1, "{name}: {stats:?} {error:?}");
    assert_eq!(status, "sent", "{name}");
    assert_eq!(sent_via.as_deref(), Some(backend.sender()), "{name}");
    let seen = backend.seen(&to);
    assert_eq!(seen.len(), 1, "{name}: delivered exactly once");
    let s = &seen[0];
    assert_eq!(
        s.message_id.as_deref(),
        Some(mail.message_id(id).as_str()),
        "{name}: Message-ID"
    );
    assert_eq!(
        s.reply_to.as_deref(),
        Some("owner@b315.example.test"),
        "{name}: Reply-To"
    );
    assert!(s.has_html, "{name}: HTML part");
    assert_eq!(s.attachments, vec!["report.txt"], "{name}: attachments");
    assert_eq!(
        s.list_unsubscribe.as_deref(),
        Some("https://blog.test/u/abc"),
        "{name}: List-Unsubscribe"
    );

    // Temporary: retried with backoff, never failed, never marked sent.
    let to = backend.arrange(Outcome::Temporary).await;
    let id = mail
        .queue_now(full_mail(&to, false).tenant(tenant))
        .await
        .unwrap()
        .unwrap();
    let stats = worker.drain().await.unwrap();
    assert_eq!(stats.retried, 1, "{name}: {stats:?}");
    let (status, attempts, error, sent_via, wait) = row(db, id).await;
    assert_eq!(status, "queued", "{name}");
    assert_eq!(attempts, 1, "{name}");
    assert!(
        wait > 0.0,
        "{name}: backoff, not an immediate retry ({wait})"
    );
    assert!(error.is_some(), "{name}: the reason is kept");
    assert_eq!(sent_via, None, "{name}");

    // Permanent: stopped at once.
    let to = backend.arrange(Outcome::Permanent).await;
    let id = mail
        .queue_now(full_mail(&to, false).tenant(tenant))
        .await
        .unwrap()
        .unwrap();
    let stats = worker.drain().await.unwrap();
    assert_eq!(stats.failed, 1, "{name}: {stats:?}");
    let (status, attempts, error, _, _) = row(db, id).await;
    assert_eq!(status, "failed", "{name}");
    assert_eq!(attempts, 1, "{name}: not retried");
    assert!(error.unwrap().starts_with("failed:"), "{name}");
}

#[test]
fn the_built_in_smtp_provider_meets_the_mail_transport_contract() {
    run_test(async {
        let app = shared_app().await;
        let backend = SmtpBackend::new().await;
        contract_suite(&app.db, &backend).await;
    });
}

#[test]
fn the_postmark_plugin_meets_the_mail_transport_contract() {
    run_test(async {
        let app = shared_app().await;
        let backend = PostmarkBackend::new(&app.db).await;
        contract_suite(&app.db, &backend).await;
        // And what it sent says who it is: the token goes in the header only.
        let seen = backend.mock.seen();
        assert!(!seen.is_empty());
        assert!(
            seen.iter()
                .all(|c| c.token.as_deref() == Some("test-token-not-real"))
        );
        assert!(
            !seen
                .iter()
                .any(|c| c.body.to_string().contains("test-token-not-real")),
            "the token is never in the body"
        );
    });
}

// ---------------------------------------------------------------------------
// A plugin provider that fails
// ---------------------------------------------------------------------------

fn outgoing(subject: &str) -> OutgoingMail {
    OutgoingMail {
        message_id: format!("b315-{}@b315.example.test", Uuid::now_v7().simple()),
        from_name: None,
        from_address: FROM.to_string(),
        reply_to: None,
        to: "reader@b315.example.test".to_string(),
        subject: subject.to_string(),
        text: "Body".to_string(),
        html: None,
        attachments: Vec::new(),
        unsubscribe_url: None,
    }
}

/// A trap, unreadable output or an unknown answer from the chosen plugin is a
/// temporary failure that does not claim the message was refused, and repeated
/// failures open its breaker exactly as SMTP outages open SMTP's.
#[test]
fn a_misbehaving_plugin_is_a_temporary_failure_and_trips_its_breaker() {
    run_test(async {
        let app = shared_app().await;
        let transport = plugin_transport(FAULTY, &app.db);
        for subject in ["trap", "garbage", "unknown"] {
            let e = transport.deliver(&outgoing(subject)).await.unwrap_err();
            assert!(!e.permanent, "{subject}: {e}");
            assert!(
                !e.not_accepted,
                "{subject}: ambiguous, so no fall over: {e}"
            );
            assert!(
                e.message.contains(FAULTY),
                "{subject}: names the plugin: {e}"
            );
        }
        assert_eq!(transport.breaker_state(), Some("closed"));
        // Three failures so far, as SMTP outages would count them. A fourth
        // leaves it closed; the fifth, the default threshold, opens it.
        transport.deliver(&outgoing("trap")).await.unwrap_err();
        assert_eq!(transport.breaker_state(), Some("closed"), "four failures");
        transport.deliver(&outgoing("trap")).await.unwrap_err();
        assert_eq!(
            transport.breaker_state(),
            Some("open"),
            "five failures open it"
        );
        // Open: the plugin is not called, and the refusal is certain.
        let e = transport.deliver(&outgoing("accepted")).await.unwrap_err();
        assert!(e.not_accepted && !e.permanent, "{e}");
        assert!(e.message.contains("circuit breaker"), "{e}");
    });
}

/// A plugin that never returns is cut off at the time limit and is a temporary
/// failure. The instruction limit is off here: it is on by default and always
/// ends an endless loop first.
#[test]
fn a_plugin_that_never_returns_is_a_temporary_failure() {
    run_test(async {
        let app = shared_app().await;
        let mut config = PluginConfig::default();
        config.limits.enable_fuel = false;
        let transport = plugin_transport_on(dispatcher_with(&config), FAULTY, &app.db);
        let e = transport.deliver(&outgoing("loop")).await.unwrap_err();
        assert!(!e.permanent && !e.not_accepted, "{e}");
    });
}

/// So is one the instruction limit stops, with the default settings.
#[test]
fn a_plugin_that_burns_its_instructions_is_a_temporary_failure() {
    run_test(async {
        let app = shared_app().await;
        let transport = plugin_transport(FAULTY, &app.db);
        let e = transport.deliver(&outgoing("loop")).await.unwrap_err();
        assert!(!e.permanent && !e.not_accepted, "{e}");
    });
}

#[test]
fn a_plugin_answering_temporary_or_permanent_is_taken_at_its_word() {
    run_test(async {
        let app = shared_app().await;
        let transport = plugin_transport(FAULTY, &app.db);
        let e = transport.deliver(&outgoing("temporary")).await.unwrap_err();
        assert!(!e.permanent && e.not_accepted, "{e}");
        let e = transport.deliver(&outgoing("permanent")).await.unwrap_err();
        assert!(e.permanent, "{e}");
        assert_eq!(
            transport.deliver(&outgoing("fine")).await.unwrap(),
            "plugin:test_mail_slot_faulty"
        );
    });
}

#[test]
fn a_message_over_the_plugin_input_cap_is_permanent_and_names_the_cap() {
    run_test(async {
        let app = shared_app().await;
        let transport = plugin_transport(FAULTY, &app.db);
        let mut huge = outgoing("fine");
        huge.attachments = vec![Attachment {
            filename: "big.bin".to_string(),
            content_type: "application/octet-stream".to_string(),
            bytes: vec![7u8; 7 * 1024 * 1024],
        }];
        let e = transport.deliver(&huge).await.unwrap_err();
        assert!(e.permanent, "{e}");
        assert!(e.message.contains("8388608"), "names the cap: {e}");
    });
}

// ---------------------------------------------------------------------------
// The chain
// ---------------------------------------------------------------------------

/// With `plugin:trovato_mail_postmark,builtin`: Postmark refusing before
/// acceptance sends the message through SMTP on the same attempt and records
/// SMTP as the sender; an ambiguous Postmark failure does not fall over, so
/// the queue retries it later and nothing is sent twice; a permanent refusal
/// stops the chain.
#[test]
fn a_chain_falls_over_only_when_the_first_provider_is_certain_it_refused() {
    run_test(async {
        let app = shared_app().await;
        let smtp = SmtpBackend::new().await;
        let postmark = PostmarkBackend::new(&app.db).await;
        let chain: Arc<dyn MailTransport> = Arc::new(ChainMailTransport::new(vec![
            postmark.transport(),
            smtp.transport(),
        ]));
        let tenant = site(&app.db).await;
        let mail = service(&app.db, chain, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
        smtp.arrange(Outcome::Accepted).await;

        // Postmark refuses with a 503 before accepting: SMTP sends it, once.
        postmark.arrange(Outcome::Temporary).await;
        let to = format!("reader-{}@b315.example.test", Uuid::now_v7().simple());
        let id = mail
            .queue_now(full_mail(&to, false).tenant(tenant))
            .await
            .unwrap()
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.sent, 1, "{stats:?}");
        let (status, _, _, sent_via, _) = row(&app.db, id).await;
        assert_eq!(status, "sent");
        assert_eq!(
            sent_via.as_deref(),
            Some("builtin"),
            "SMTP is the recorded sender"
        );
        assert_eq!(postmark.seen(&to).len(), 1, "Postmark was asked first");
        assert_eq!(smtp.seen(&to).len(), 1, "SMTP sent it once");

        // A permanent refusal from Postmark stops the chain: SMTP is not tried.
        postmark.arrange(Outcome::Permanent).await;
        let to = format!("reader-{}@b315.example.test", Uuid::now_v7().simple());
        let id = mail
            .queue_now(full_mail(&to, false).tenant(tenant))
            .await
            .unwrap()
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.failed, 1, "{stats:?}");
        assert_eq!(row(&app.db, id).await.0, "failed");
        assert!(smtp.seen(&to).is_empty(), "the chain stopped");
    });
}

/// A Postmark transport failure (the request itself failing) is ambiguous: the
/// plugin returns an unreadable answer, the chain does not fall over, and the
/// queue retries from the top later. No message is sent twice.
#[test]
fn a_postmark_transport_failure_is_retried_from_the_top_not_sent_through_smtp() {
    run_test(async {
        let app = shared_app().await;
        let smtp = SmtpBackend::new().await;
        let postmark = PostmarkBackend::new(&app.db).await;
        // Point the plugin at a port that closes every connection, still allowed.
        // Held until the test ends, so the port keeps closing connections.
        let dead = ReservedPort::new();
        let dead_url = format!("http://127.0.0.1:{}/email", dead.port());
        trovato_kernel::host::allow_loopback_http_for_tests(&dead_url);
        set_variable(&app.db, "api_url", &dead_url).await;
        let chain: Arc<dyn MailTransport> = Arc::new(ChainMailTransport::new(vec![
            postmark.transport(),
            smtp.transport(),
        ]));
        let tenant = site(&app.db).await;
        let mail = service(&app.db, chain, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
        smtp.arrange(Outcome::Accepted).await;
        let to = format!("reader-{}@b315.example.test", Uuid::now_v7().simple());
        let id = mail
            .queue_now(full_mail(&to, false).tenant(tenant))
            .await
            .unwrap()
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.retried, 1, "{stats:?}");
        assert_eq!(row(&app.db, id).await.0, "queued");
        assert!(smtp.seen(&to).is_empty(), "never sent twice");

        // Postmark is back and the row is due: the retry starts at the top of
        // the chain, Postmark accepts it, and SMTP is still untouched.
        postmark.arrange(Outcome::Accepted).await;
        sqlx::query(
            "UPDATE site_config SET value = to_jsonb($3::text) WHERE tenant_id = $1 AND key = $2",
        )
        .bind(trovato_kernel::models::DEFAULT_TENANT_ID)
        .bind(format!("plugin.{POSTMARK}.api_url"))
        .bind(postmark.mock.url())
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query("UPDATE mail_outbox SET next_attempt_at = now() WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.sent, 1, "{stats:?}");
        assert_eq!(postmark.seen(&to).len(), 1, "the retry went to Postmark");
        assert!(smtp.seen(&to).is_empty(), "SMTP never sent it");
    });
}

/// With only the bulk setting naming a plugin and no SMTP host, bulk mail still
/// goes out through the plugin; other mail is held for retry.
#[test]
fn a_bulk_only_plugin_setting_still_delivers_bulk_mail() {
    run_test(async {
        let app = shared_app().await;
        let postmark = PostmarkBackend::new(&app.db).await;
        postmark.arrange(Outcome::Accepted).await;
        let dispatcher = dispatcher();
        let services =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                .with_plugin_runtime(Arc::clone(dispatcher.runtime()));
        let transport = trovato_kernel::services::mail_slot::build_transport(
            &choices(&[("SLOT_MAIL_TRANSPORT_BULK", "plugin:trovato_mail_postmark")]),
            None,
            &dispatcher,
            &services,
        )
        .expect("the bulk chain has a provider");
        let tenant = site(&app.db).await;
        let mail = service(&app.db, transport, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
        let plain = format!("plain-{}@b315.example.test", Uuid::now_v7().simple());
        let list = format!("list-{}@b315.example.test", Uuid::now_v7().simple());
        mail.queue_now(full_mail(&plain, false).tenant(tenant))
            .await
            .unwrap();
        mail.queue_now(full_mail(&list, true).tenant(tenant))
            .await
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!((stats.sent, stats.retried), (1, 1), "{stats:?}");
        assert_eq!(postmark.seen(&list).len(), 1);
        assert!(postmark.seen(&plain).is_empty());
    });
}

/// With a bulk chain of its own, a message with an unsubscribe address goes
/// through it and every other message through the main chain; unset, both go
/// through the main chain.
#[test]
fn bulk_mail_routes_to_its_own_chain() {
    run_test(async {
        let app = shared_app().await;
        let main = SmtpBackend::new().await;
        let bulk = SmtpBackend::new().await;
        main.arrange(Outcome::Accepted).await;
        bulk.arrange(Outcome::Accepted).await;
        let tenant = site(&app.db).await;
        let routed: Arc<dyn MailTransport> =
            Arc::new(RoutedMailTransport::new(main.transport(), bulk.transport()));
        let mail = service(&app.db, routed, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));

        let plain = format!("plain-{}@b315.example.test", Uuid::now_v7().simple());
        let list = format!("list-{}@b315.example.test", Uuid::now_v7().simple());
        for (to, is_bulk) in [(&plain, false), (&list, true)] {
            mail.queue_now(full_mail(to, is_bulk).tenant(tenant))
                .await
                .unwrap();
        }
        assert_eq!(worker.drain().await.unwrap().sent, 2);
        assert_eq!(main.seen(&plain).len(), 1);
        assert!(main.seen(&list).is_empty());
        assert_eq!(bulk.seen(&list).len(), 1);
        assert!(bulk.seen(&plain).is_empty());
    });
}

/// A plugin first in the chain that traps, answers nonsense or hangs is
/// ambiguous: the message is retried from the top later and SMTP never sees
/// it. A plugin that answers `temporary` is a certain refusal: SMTP sends it.
#[test]
fn a_plugin_first_in_the_chain_falls_over_only_on_a_certain_refusal() {
    run_test(async {
        let app = shared_app().await;
        let smtp = SmtpBackend::new().await;
        smtp.arrange(Outcome::Accepted).await;
        let chain: Arc<dyn MailTransport> = Arc::new(ChainMailTransport::new(vec![
            plugin_transport(FAULTY, &app.db),
            smtp.transport(),
        ]));
        let tenant = site(&app.db).await;
        let mail = service(&app.db, chain, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
        let queue = |subject: &'static str| {
            let to = format!("reader-{}@b315.example.test", Uuid::now_v7().simple());
            let mail = Arc::clone(&mail);
            async move {
                let id = mail
                    .queue_now(full_mail_as(&to, false, subject).tenant(tenant))
                    .await
                    .unwrap()
                    .unwrap();
                (to, id)
            }
        };

        for subject in ["trap", "garbage"] {
            let (to, id) = queue(subject).await;
            let stats = worker.drain().await.unwrap();
            assert_eq!(stats.retried, 1, "{subject}: {stats:?}");
            assert_eq!(row(&app.db, id).await.0, "queued", "{subject}");
            assert!(smtp.seen(&to).is_empty(), "{subject}: not sent twice");
        }

        let (to, id) = queue("temporary").await;
        assert_eq!(worker.drain().await.unwrap().sent, 1);
        assert_eq!(row(&app.db, id).await.3.as_deref(), Some("builtin"));
        assert_eq!(smtp.seen(&to).len(), 1);

        let (to, id) = queue("permanent").await;
        assert_eq!(worker.drain().await.unwrap().failed, 1);
        assert_eq!(row(&app.db, id).await.0, "failed");
        assert!(smtp.seen(&to).is_empty());
    });
}

// ---------------------------------------------------------------------------
// The settings, through the builder the server uses
// ---------------------------------------------------------------------------

fn choices(pairs: &'static [(&'static str, &'static str)]) -> trovato_kernel::slots::SlotChoices {
    trovato_kernel::slots::SlotChoices::from_settings(|k| {
        pairs
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| (*v).to_string())
    })
    .unwrap()
}

/// With no slot setting the transport is the SMTP transport itself, unwrapped:
/// today's behaviour, and the same breaker `/metrics` and `/health` report.
#[test]
fn with_no_slot_setting_mail_goes_through_smtp_alone() {
    run_test(async {
        let app = shared_app().await;
        let dispatcher = dispatcher();
        let services =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
        let smtp: Arc<dyn MailTransport> =
            Arc::new(SmtpTransport::new("127.0.0.1", 1, None, None, "none").unwrap());
        let built = trovato_kernel::services::mail_slot::build_transport(
            &choices(&[]),
            Some(Arc::clone(&smtp)),
            &dispatcher,
            &services,
        )
        .expect("a transport");
        assert!(Arc::ptr_eq(&built, &smtp), "no wrapper around SMTP");
        assert_eq!(built.breaker_state(), Some("closed"));

        // No SMTP_HOST and no plugin chosen: mail stays off, as today.
        let none = trovato_kernel::services::mail_slot::build_transport(
            &choices(&[]),
            None,
            &dispatcher,
            &services,
        );
        assert!(none.is_none());
    });
}

/// `SLOT_MAIL_TRANSPORT_BULK` unset: bulk follows the main chain. Set: bulk
/// mail goes through the bulk chain and everything else through the main one.
#[test]
fn the_bulk_setting_routes_bulk_mail_and_unset_follows_the_main_chain() {
    run_test(async {
        let app = shared_app().await;
        let postmark = PostmarkBackend::new(&app.db).await;
        let smtp = SmtpBackend::new().await;
        smtp.arrange(Outcome::Accepted).await;
        let dispatcher = dispatcher();
        let services =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                .with_plugin_runtime(Arc::clone(dispatcher.runtime()));

        for (settings, bulk_via_smtp) in [
            (
                &[(
                    "SLOT_MAIL_TRANSPORT",
                    "plugin:trovato_mail_postmark,builtin",
                )][..],
                false,
            ),
            (
                &[
                    (
                        "SLOT_MAIL_TRANSPORT",
                        "plugin:trovato_mail_postmark,builtin",
                    ),
                    ("SLOT_MAIL_TRANSPORT_BULK", "builtin"),
                ][..],
                true,
            ),
        ] {
            // `choices` wants 'static pairs; these literals are.
            let transport = trovato_kernel::services::mail_slot::build_transport(
                &choices(Box::leak(settings.to_vec().into_boxed_slice())),
                Some(smtp.transport()),
                &dispatcher,
                &services,
            )
            .expect("a transport");
            let tenant = site(&app.db).await;
            let mail = service(&app.db, transport, 5);
            let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
            postmark.arrange(Outcome::Accepted).await;
            let plain = format!("plain-{}@b315.example.test", Uuid::now_v7().simple());
            let list = format!("list-{}@b315.example.test", Uuid::now_v7().simple());
            mail.queue_now(full_mail(&plain, false).tenant(tenant))
                .await
                .unwrap();
            mail.queue_now(full_mail(&list, true).tenant(tenant))
                .await
                .unwrap();
            assert_eq!(worker.drain().await.unwrap().sent, 2);
            assert_eq!(postmark.seen(&plain).len(), 1, "plain mail: main chain");
            assert_eq!(smtp.seen(&plain).len(), 0);
            if bulk_via_smtp {
                assert_eq!(smtp.seen(&list).len(), 1, "bulk: its own chain");
                assert!(postmark.seen(&list).is_empty());
            } else {
                assert_eq!(postmark.seen(&list).len(), 1, "unset: bulk follows main");
                assert!(smtp.seen(&list).is_empty());
            }
        }
    });
}

/// A bulk chain the operator set to `builtin`, with no `SMTP_HOST`, holds bulk
/// mail for retry: it does not go out through the plugin chosen for the main
/// chain. Other mail still uses the main chain.
#[test]
fn a_bulk_chain_with_no_provider_holds_bulk_mail_and_does_not_borrow_the_main_chain() {
    run_test(async {
        let app = shared_app().await;
        let postmark = PostmarkBackend::new(&app.db).await;
        postmark.arrange(Outcome::Accepted).await;
        let dispatcher = dispatcher();
        let services =
            RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
                .with_plugin_runtime(Arc::clone(dispatcher.runtime()));
        let transport = trovato_kernel::services::mail_slot::build_transport(
            &choices(&[
                ("SLOT_MAIL_TRANSPORT", "plugin:trovato_mail_postmark"),
                ("SLOT_MAIL_TRANSPORT_BULK", "builtin"),
            ]),
            None,
            &dispatcher,
            &services,
        )
        .expect("the main chain has a provider");
        let tenant = site(&app.db).await;
        let mail = service(&app.db, transport, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
        let plain = format!("plain-{}@b315.example.test", Uuid::now_v7().simple());
        let list = format!("list-{}@b315.example.test", Uuid::now_v7().simple());
        mail.queue_now(full_mail(&plain, false).tenant(tenant))
            .await
            .unwrap();
        let bulk_id = mail
            .queue_now(full_mail(&list, true).tenant(tenant))
            .await
            .unwrap()
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!((stats.sent, stats.retried), (1, 1), "{stats:?}");
        assert_eq!(postmark.seen(&plain).len(), 1);
        assert!(
            postmark.seen(&list).is_empty(),
            "bulk never borrowed the main chain"
        );
        let (status, _, error, _, _) = row(&app.db, bulk_id).await;
        assert_eq!(status, "queued");
        assert!(error.unwrap().contains("mail.transport.bulk"));
    });
}

/// Postmark answering HTTP 200 with a body that is not a Postmark answer may
/// have taken the message: the chain does not fall over, so SMTP never sends it.
#[test]
fn an_unreadable_200_from_postmark_is_not_a_certain_refusal() {
    run_test(async {
        let app = shared_app().await;
        let smtp = SmtpBackend::new().await;
        smtp.arrange(Outcome::Accepted).await;
        let postmark = PostmarkBackend::new(&app.db).await;
        postmark.mock.answer_with(200, "<html>a proxy page</html>");
        let chain: Arc<dyn MailTransport> = Arc::new(ChainMailTransport::new(vec![
            postmark.transport(),
            smtp.transport(),
        ]));
        let tenant = site(&app.db).await;
        let mail = service(&app.db, chain, 5);
        let worker = MailWorker::new(&mail, Lane::Any, DrainScope::Tenant(tenant));
        let to = format!("reader-{}@b315.example.test", Uuid::now_v7().simple());
        mail.queue_now(full_mail(&to, false).tenant(tenant))
            .await
            .unwrap();
        let stats = worker.drain().await.unwrap();
        assert_eq!(stats.retried, 1, "{stats:?}");
        assert!(smtp.seen(&to).is_empty(), "not sent twice");
    });
}
