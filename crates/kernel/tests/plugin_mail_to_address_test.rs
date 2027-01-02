#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin mails one address it supplies (**B483**): `mail.send-to-address`,
//! behind two grants and two buckets.
//!
//! The mail interface reached only the site contact address and members, so a
//! visitor with no account could never get their own confirmation. The new
//! call needs the plugin's `mail_addresses = true` manifest capability **and**
//! the operator naming the plugin in `PLUGIN_MAIL_ADDRESS_ALLOW`; it is bounded
//! per plugin and per recipient, and never writes the address to a log line at
//! info or above.
//!
//! Driven through the **real** `plugins/test_members` wasm over HTTP into a
//! loopback SMTP sink. Requires Postgres + Redis and the fixture `.wasm`.

mod common;

use std::sync::{Arc, Mutex, OnceLock};

use axum::http::StatusCode;
use common::TestApp;
use common::smtp_sink::{Envelope, SmtpSink};
use trovato_kernel::plugin_mail_allow::PluginMailAddressAllow;
use trovato_sdk::host_errors;
use uuid::Uuid;

const PLUGIN: &str = "test_members";
const SITE_FROM: &str = "no-reply@b483.example.test";
const GUEST_DOMAIN: &str = "guests.b483.example.test";

struct Fixture {
    sink: SmtpSink,
    app: TestApp,
}

static GRANTED: OnceLock<Fixture> = OnceLock::new();
static NOT_NAMED: OnceLock<Fixture> = OnceLock::new();
static WITHOUT_CAPABILITY: OnceLock<Fixture> = OnceLock::new();

/// Serializes the tests that spend or reset the shared mail buckets, in every
/// process on the database; `plugin_mail_to_user_test` spends the same
/// plugin's buckets and takes it too.
static BUCKET_LOCK: common::SiteLock = common::SiteLock::new("plugin:test_members");

/// Held while a fixture app is built, which reads the plugin's status from the
/// database, in every process on the database: `plugin_mail_to_user_test`
/// leaves the same plugin disabled under it, which must not land between this
/// file's install and its load.
static BUILD_TURN: common::SiteLock = common::SiteLock::new("plugin:test_members:status");

/// Everything logged at info or above in this binary, for the leak check.
static LOGGED: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

/// Whether `needle` occurs in `haystack`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[derive(Clone)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Keep only what the privacy check reads (writes that carry a hash
        // prefix or could carry a guest address), up to a cap, so storage does
        // not grow with total log volume.
        let wanted = contains(buf, b"address_hash") || contains(buf, b"guest.");
        let mut kept = self.0.lock().unwrap();
        if wanted && kept.len() < 4 * 1024 * 1024 {
            kept.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Install the one global subscriber, once per binary: info and above, into
/// memory.
fn capture_logs() -> Arc<Mutex<Vec<u8>>> {
    LOGGED
        .get_or_init(|| {
            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer = Captured(buffer.clone());
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .with_writer(move || writer.clone())
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            buffer
        })
        .clone()
}

async fn install_fixture() {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.100.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    pool.close().await;
}

fn build(extra_dir: Option<std::path::PathBuf>, allow: &'static str) -> Fixture {
    capture_logs();
    let handle = common::shared_runtime_handle();
    std::thread::spawn(move || {
        handle.block_on(BUILD_TURN.hold_while(async move {
            install_fixture().await;
            let sink = SmtpSink::start().await;
            let port = sink.port;
            let app = TestApp::with_config(move |config| {
                if std::env::var_os("PLUGINS_DIR").is_none() {
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                }
                if let Some(dir) = extra_dir {
                    config.plugins_dirs.push(dir);
                    config.plugin_overrides.push(PLUGIN.to_string());
                }
                config.smtp_host = Some("127.0.0.1".to_string());
                config.smtp_port = port;
                config.smtp_encryption = "none".to_string();
                config.smtp_from_email = SITE_FROM.to_string();
                config.plugin_mail_address_allow =
                    PluginMailAddressAllow::parse(allow).expect("a valid allowlist");
            })
            .await;
            Fixture { sink, app }
        }))
    })
    .join()
    .expect("app init thread panicked")
}

/// The fixture as shipped (`mail_addresses = true`), and the operator names it.
fn granted() -> &'static Fixture {
    GRANTED.get_or_init(|| build(None, PLUGIN))
}

/// The capability is declared but the operator names nobody.
fn not_named() -> &'static Fixture {
    NOT_NAMED.get_or_init(|| build(None, ""))
}

/// The operator names the plugin, but its manifest lacks the capability.
fn without_capability() -> &'static Fixture {
    WITHOUT_CAPABILITY.get_or_init(|| {
        let dir = common::plugin_copy::copy_with_manifest(PLUGIN, |manifest| {
            assert!(manifest.contains("mail_addresses = true"));
            manifest.replace("mail_addresses = true", "")
        });
        build(Some(dir), PLUGIN)
    })
}

/// An address unique to this call, so the per recipient bucket (which outlives
/// a run, in Redis) never carries over from an earlier run.
fn guest() -> String {
    format!("guest.{}@{GUEST_DOMAIN}", Uuid::now_v7().simple())
}

fn subject(tag: &str) -> String {
    format!("{tag} {}", Uuid::now_v7().simple())
}

/// Ask the plugin to mail `address`; returns its JSON answer and raw text.
async fn mail_address(
    app: &TestApp,
    address: &str,
    subject: &str,
    body: &str,
) -> (serde_json::Value, String) {
    let query = format!(
        "address={}&subject={}&body={}",
        urlencoding::encode(address),
        urlencoding::encode(subject),
        urlencoding::encode(body)
    );
    let (status, json) =
        common::call_tool_as_member(app, "test_members_mail_address", &query).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let text = json.to_string();
    deliver_queued(app).await;
    (json, text)
}

/// Send what this plugin queued: the outbox is drained by a worker, and the
/// rows this binary queued are for its own guests.
async fn deliver_queued(app: &TestApp) {
    let recipients: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT recipient FROM mail_outbox \
         WHERE category = $1 AND status = 'queued' AND recipient LIKE $2",
    )
    .bind(format!("plugin:{PLUGIN}"))
    .bind(format!("%@{GUEST_DOMAIN}"))
    .fetch_all(&app.db)
    .await
    .unwrap();
    let recipients: Vec<&str> = recipients.iter().map(String::as_str).collect();
    if !recipients.is_empty() {
        app.deliver_mail_to(&recipients).await;
    }
}

/// Remove this binary's outbox rows when the test ends.
fn cleanup_outbox(app: &TestApp) {
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM mail_outbox WHERE recipient LIKE $1")
            .bind(format!("%@{GUEST_DOMAIN}"))
            .execute(&db)
            .await
            .ok();
    });
}

fn messages_for(sink: &SmtpSink, subject: &str) -> Vec<Envelope> {
    sink.messages()
        .into_iter()
        .filter(|m| m.data.contains(&format!("Subject: {subject}")))
        .collect()
}

fn unfolded(message: &Envelope) -> String {
    message
        .data
        .replace("=\r\n", "")
        .replace("=\n", "")
        .replace("\r\n ", " ")
        .replace("\n ", " ")
}

async fn reset_plugin_bucket(app: &TestApp) {
    app.state
        .rate_limiter()
        .reset("mail_addresses", &format!("plugin:{PLUGIN}"))
        .await
        .ok();
}

/// A granted plugin's message reaches the given address from the site's `from`
/// address, with the footer, and the plugin is told only that it was sent.
#[test]
fn a_granted_plugin_mails_a_guest_with_a_footer() {
    common::run_test(async {
        let fixture = granted();
        let app = &fixture.app;
        BUCKET_LOCK.hold().await;
        cleanup_outbox(app);
        reset_plugin_bucket(app).await;
        let address = guest();
        let subject = subject("Confirmation");

        let (json, text) = mail_address(app, &address, &subject, "Your booking is confirmed").await;

        assert_eq!(json["sent"], true, "{text}");
        assert!(!text.contains(&address), "the plugin never gets it back");
        let messages = messages_for(&fixture.sink, &subject);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].recipients, vec![address.clone()]);
        let data = unfolded(&messages[0]);
        assert!(
            data.lines()
                .any(|l| l.starts_with("From: ")
                    && l.trim_end().ends_with(&format!("<{SITE_FROM}>"))),
            "{data}"
        );
        assert!(data.contains("Your booking is confirmed"), "{data}");
        assert!(data.contains("This address was given at"), "{data}");
        assert!(data.contains("you can ignore this message"), "{data}");
        assert!(!data.contains("List-Unsubscribe"), "transactional: {data}");
    });
}

/// Without the manifest capability the call is refused, although the operator
/// names the plugin.
#[test]
fn without_the_capability_the_send_is_denied() {
    common::run_test(async {
        let fixture = without_capability();
        BUCKET_LOCK.hold().await;
        let subject = subject("NoCapability");
        let (json, text) = mail_address(&fixture.app, &guest(), &subject, "body").await;
        assert_eq!(json["code"], host_errors::ERR_MAIL_ADDRESS_DENIED, "{text}");
        assert!(messages_for(&fixture.sink, &subject).is_empty());
    });
}

/// With the capability but no operator grant the call is refused with the same
/// code, so a plugin cannot tell which grant was missing.
#[test]
fn not_named_by_the_operator_the_send_is_denied_with_the_same_code() {
    common::run_test(async {
        let fixture = not_named();
        BUCKET_LOCK.hold().await;
        let subject = subject("NotNamed");
        let (json, text) = mail_address(&fixture.app, &guest(), &subject, "body").await;
        assert_eq!(json["code"], host_errors::ERR_MAIL_ADDRESS_DENIED, "{text}");
        assert!(messages_for(&fixture.sink, &subject).is_empty());
    });
}

/// Every address shape that is not exactly one plain mailbox is refused, and
/// nothing reaches the wire.
#[test]
fn an_address_that_is_not_one_plain_mailbox_is_refused() {
    common::run_test(async {
        let fixture = granted();
        let app = &fixture.app;
        BUCKET_LOCK.hold().await;
        cleanup_outbox(app);
        reset_plugin_bucket(app).await;
        let good = guest();
        let long = format!("{}@{GUEST_DOMAIN}", "a".repeat(250));
        let cases = [
            ("empty", String::new()),
            ("no at sign", "guest.example.test".to_string()),
            ("display name", format!("Guest <{good}>")),
            ("two with comma", format!("{good}, {}", guest())),
            ("two with semicolon", format!("{good};{}", guest())),
            ("header injection", format!("{good}\r\nBcc: {}", guest())),
            ("control character", format!("{good}\u{7}")),
            ("two at signs", format!("a@b@{GUEST_DOMAIN}")),
            ("no dot in domain", "guest@localhost".to_string()),
            ("non ascii domain", "guest@ｅxample.test".to_string()),
            ("trailing newline", format!("{good}\r\n")),
            ("slash in domain", "guest@bad/domain.test".to_string()),
            ("too long", long),
        ];
        for (label, address) in cases {
            let subject = subject(&format!("Invalid{}", label.replace(' ', "")));
            let (json, text) = mail_address(app, &address, &subject, "body").await;
            assert_eq!(
                json["code"],
                host_errors::ERR_MAIL_ADDRESS_INVALID,
                "{label}: {text}"
            );
            assert!(messages_for(&fixture.sink, &subject).is_empty(), "{label}");
        }
        // The subject and body rules still apply to a good address.
        let (json, text) = mail_address(app, &good, "Hello\r\nBcc: x@example.test", "body").await;
        assert_eq!(
            json["code"],
            host_errors::ERR_MAIL_INVALID_REQUEST,
            "{text}"
        );
        let (json, text) = mail_address(app, &good, "Subject", "").await;
        assert_eq!(
            json["code"],
            host_errors::ERR_MAIL_INVALID_REQUEST,
            "{text}"
        );
    });
}

/// The sixth message to one address in an hour is refused; another address
/// still gets through.
#[test]
fn the_per_recipient_bucket_refuses_the_sixth_message() {
    common::run_test(async {
        let fixture = granted();
        let app = &fixture.app;
        BUCKET_LOCK.hold().await;
        cleanup_outbox(app);
        reset_plugin_bucket(app).await;
        let address = guest();
        for n in 1..=5 {
            let subject = subject(&format!("Five{n}"));
            let (json, text) = mail_address(app, &address, &subject, "body").await;
            assert_eq!(json["sent"], true, "message {n}: {text}");
        }
        let sixth = subject("Sixth");
        let (json, text) = mail_address(app, &address, &sixth, "body").await;
        assert_eq!(json["code"], host_errors::ERR_MAIL_RATE_LIMITED, "{text}");
        assert!(messages_for(&fixture.sink, &sixth).is_empty());

        let other = subject("OtherGuest");
        let (json, text) = mail_address(app, &guest(), &other, "body").await;
        assert_eq!(json["sent"], true, "{text}");
        assert_eq!(messages_for(&fixture.sink, &other).len(), 1);
    });
}

/// Past the per plugin bucket (200 an hour) even a fresh address is refused.
#[test]
fn the_per_plugin_bucket_refuses_past_its_limit() {
    common::run_test(async {
        let fixture = granted();
        let app = &fixture.app;
        BUCKET_LOCK.hold().await;
        cleanup_outbox(app);
        reset_plugin_bucket(app).await;
        let limiter = app.state.rate_limiter();
        let key = format!("plugin:{PLUGIN}");
        for _ in 0..200 {
            limiter
                .check("mail_addresses", &key)
                .await
                .expect("within the plugin bucket");
        }
        let subject = subject("PluginBucket");
        let (json, text) = mail_address(app, &guest(), &subject, "body").await;
        reset_plugin_bucket(app).await;
        assert_eq!(json["code"], host_errors::ERR_MAIL_RATE_LIMITED, "{text}");
        assert!(messages_for(&fixture.sink, &subject).is_empty());
    });
}

/// No log line at info or above, from any call in this binary, contains an
/// address a plugin supplied, whether the call was sent, refused or bad.
#[test]
fn no_log_line_contains_the_address() {
    common::run_test(async {
        let fixture = granted();
        let app = &fixture.app;
        BUCKET_LOCK.hold().await;
        cleanup_outbox(app);
        reset_plugin_bucket(app).await;
        let logged = capture_logs();
        let address = guest();
        let local = address.split('@').next().unwrap().to_string();
        // Sent, bucket refused (six calls), and a bad address that carries it.
        for n in 0..6 {
            mail_address(app, &address, &subject(&format!("Log{n}")), "body").await;
        }
        let bad = format!("{address}, {}", guest());
        mail_address(app, &bad, &subject("LogBad"), "body").await;
        // A bad subject on an address with quota left reaches the subject check.
        let fresh = guest();
        let fresh_local = fresh.split('@').next().unwrap().to_string();
        let (json, text) = mail_address(app, &fresh, "Hello\r\nBcc: x@example.test", "body").await;
        assert_eq!(
            json["code"],
            host_errors::ERR_MAIL_INVALID_REQUEST,
            "{text}"
        );

        let log = logged.lock().unwrap();
        assert!(
            contains(&log, b"address_hash"),
            "the call logged, with a hash prefix"
        );
        for needle in [&address, &local, &fresh, &fresh_local] {
            assert!(!contains(&log, needle.as_bytes()), "an address was logged");
        }
    });
}

/// Only `send-to-site-contacts` takes a reply address: an address mail that
/// carries one is refused and queues nothing, and the same request without it
/// is sent.
#[test]
fn an_address_mail_with_a_reply_address_is_refused() {
    common::run_test(async {
        let app = &granted().app;
        BUCKET_LOCK.hold().await;
        cleanup_outbox(app);
        reset_plugin_bucket(app).await;
        let address = guest();
        let request = serde_json::json!({
            "address": address, "subject": subject("ReplyTo"), "body": "body"
        });
        let mut with_reply = request.clone();
        with_reply["reply_to"] = serde_json::json!("visitor@example.test");

        for (request, code, queued) in [
            (with_reply, Some(host_errors::ERR_MAIL_INVALID_REQUEST), 0),
            (request, None, 1),
        ] {
            let query = format!(
                "function=send-to-address&request={}",
                urlencoding::encode(&request.to_string())
            );
            let (status, json) =
                common::call_tool_as_member(app, "test_members_mail_raw", &query).await;
            assert_eq!(status, StatusCode::OK, "{json}");
            assert_eq!(json["sent"], code.is_none(), "{json}");
            assert_eq!(json["code"], serde_json::json!(code), "{json}");
            let rows: i64 =
                sqlx::query_scalar("SELECT count(*) FROM mail_outbox WHERE recipient = $1")
                    .bind(&address)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(rows, queued, "{request}");
        }
    });
}
