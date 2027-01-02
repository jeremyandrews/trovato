#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin sends mail, and can only send it to the site's own address
//! (**the `mail` host interface**, added at `KERNEL_API_VERSION (0,101)`).
//!
//! The kernel has had SMTP, templates and a circuit breaker in
//! `services/email.rs` since before the freeze, and no seam onto it: a plugin
//! that needed to notify somebody posted to a webhook over `http`, which is not
//! email. This drives the seam through the **real** `plugins/test_plugin_api`
//! wasm, over HTTP, into a **real SMTP conversation**.
//!
//! # Why a socket rather than a capture hook
//!
//! Proving "a mail was sent" needs something to send it to. The alternative was a
//! capture mode on `EmailService`, which means test-only behaviour inside
//! production code on a path that sends mail to real people. So these tests run a
//! throwaway SMTP server on a loopback port and read the conversation: the
//! recipient the kernel chose, the headers it wrote, and the MIME parts lettre
//! built. Nothing about the kernel changes shape to be testable, and the
//! assertions are about bytes on a socket rather than about an internal flag.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/test_plugin_api/`.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use common::smtp_sink::{Envelope, SmtpSink};
use trovato_kernel::models::SiteConfig;

const PLUGIN: &str = "test_plugin_api";

/// The address the site publishes as its own. The plugin never names it.
const SITE_CONTACT: &str = "owner@example.test";

/// The address the site sends *from*, which is a transport identity and not a
/// contact address — asserted distinct so a bug that confuses the two shows up.
const SITE_FROM: &str = "no-reply@example.test";

/// Serializes the tests that write the site-wide `site_mail` key, the way
/// `update_banner_test.rs` serializes the ones that write `update_status`. One
/// key, one shared database, and tests that need it to say different things.
static SITE_MAIL: common::SiteLock = common::SiteLock::new("site_mail");

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Install and enable the fixture plugin.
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

/// An app whose mail goes to `port`, or nowhere at all when `port` is `None`.
async fn app_with_smtp(port: Option<u16>) -> TestApp {
    common::plugin_turns::in_plugin_status_turns(&[PLUGIN], app_with_smtp_in_turn(port)).await
}

async fn app_with_smtp_in_turn(port: Option<u16>) -> TestApp {
    install_fixture().await;
    TestApp::with_config(move |config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
        config.smtp_host = port.map(|_| "127.0.0.1".to_string());
        if let Some(port) = port {
            config.smtp_port = port;
        }
        config.smtp_encryption = "none".to_string();
        config.smtp_from_email = SITE_FROM.to_string();
    })
    .await
}

/// A sink and an app pointed at it, built once for the whole binary.
struct Fixture {
    sink: SmtpSink,
    app: TestApp,
}

/// The app whose mail reaches a sink, and the sink.
static WITH_SMTP: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

/// The app with no SMTP host configured at all.
static WITHOUT_SMTP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Build a fixture on another thread, the way `plugin_api_test` does.
///
/// `TestApp` construction resolves the enabled plugin set and compiles every
/// plugin's wasm, and its future is not `Send`, which `common::run_test` requires.
/// Running it under `block_on` on the shared runtime from a scratch thread keeps
/// the construction out of the test's own future — and the sink's accept loop
/// still lands on the shared runtime, so it is serving while the test runs.
fn with_smtp() -> &'static Fixture {
    WITH_SMTP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let sink = SmtpSink::start().await;
                let app = app_with_smtp(Some(sink.port)).await;
                Fixture { sink, app }
            })
        })
        .join()
        .expect("mail fixture app init thread panicked")
    })
}

/// The same, for a site that has configured no SMTP host.
fn without_smtp() -> &'static TestApp {
    WITHOUT_SMTP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(app_with_smtp(None)))
            .join()
            .expect("no-smtp fixture app init thread panicked")
    })
}

/// Leave the fixture disabled so it does not load in other test binaries.
async fn disable_plugin(app: &TestApp) {
    common::plugin_turns::switch_plugins_off(&app.db, &[PLUGIN]).await;
}

/// Call the plugin's mail tool as a signed in member (a tool needs a caller, so
/// the visitor of the old public route is now a member holding only
/// `access content`).
async fn post_mail(
    app: &TestApp,
    subject: &str,
    body: &str,
    attach: bool,
) -> (StatusCode, serde_json::Value) {
    let fields = serde_json::json!({"subject": subject, "body": body, "attach": attach});
    post_mail_fields(app, fields).await
}

/// Call the plugin's mail tool with `fields`, as [`post_mail`] does.
async fn post_mail_fields(
    app: &TestApp,
    fields: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let (user, _) = common::user_holding(app, "mail_member", &["access content"]).await;
    // The plugin's `mail` bucket (`plugin:test_plugin_api`, 100 an hour) is one
    // for the whole network and counts every send of both copies of this
    // target, whose twenty gate runs together send more than that; what these
    // tests ask about is the send, so each starts it empty.
    app.state
        .rate_limiter()
        .reset("mail", &format!("plugin:{PLUGIN}"))
        .await
        .expect("empty the plugin's mail bucket");
    let raw = common::tool_token(app, user).await;
    let (status, json) = common::call_tool(app, &raw, "test_plugin_api_send_mail", fields).await;
    // The plugin's call queues the message (BG18); send it, as a worker would.
    if app.state.email().is_some() {
        app.deliver_mail_to(&[SITE_CONTACT]).await;
    }
    (status, json)
}

/// The messages the sink received whose headers carry `subject`.
///
/// Filtered rather than counted: the tests share one sink, so "the message this
/// test sent" is the one naming its own subject.
fn messages_for(sink: &SmtpSink, subject: &str) -> Vec<Envelope> {
    sink.messages()
        .into_iter()
        .filter(|m| m.data.contains(&format!("Subject: {subject}")))
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// **The seam, closed.** A public plugin route sends mail, and it arrives at the
/// site's configured address over a real SMTP conversation.
#[test]
fn a_plugin_sends_mail_to_the_site_contact_address() {
    common::run_test(async {
        let fixture = with_smtp();
        SITE_MAIL.hold().await;
        SiteConfig::set_site_mail(&fixture.app.db, SITE_CONTACT)
            .await
            .expect("set the site contact address");

        let (status, json) = post_mail(
            &fixture.app,
            "ContactFormMessage",
            "HelloFromAVisitor",
            false,
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], true, "the plugin reported: {json}");

        let messages = messages_for(&fixture.sink, "ContactFormMessage");
        assert_eq!(messages.len(), 1, "expected one message: {messages:?}");
        let message = &messages[0];

        // The recipient the plugin never named.
        assert_eq!(
            message.recipients,
            vec![SITE_CONTACT.to_string()],
            "mail must go to the site's configured address and nowhere else"
        );
        // And the from address is the transport identity, not the contact address.
        assert!(
            message
                .data
                .lines()
                .any(|l| l.starts_with("From: ")
                    && l.trim_end().ends_with(&format!("<{SITE_FROM}>"))),
            "{}",
            message.data
        );
        assert!(
            message.data.contains("HelloFromAVisitor"),
            "{}",
            message.data
        );
    });
}

/// An attachment arrives as a `multipart/mixed` part carrying the filename the
/// plugin chose, which is the half of the interface the WIT record describes.
#[test]
fn an_attachment_arrives_as_a_mime_part() {
    common::run_test(async {
        let fixture = with_smtp();
        SITE_MAIL.hold().await;
        SiteConfig::set_site_mail(&fixture.app.db, SITE_CONTACT)
            .await
            .expect("set the site contact address");

        let (status, json) =
            post_mail(&fixture.app, "WithAttachment", "AttachedBodyText", true).await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], true, "{json}");

        let messages = messages_for(&fixture.sink, "WithAttachment");
        assert_eq!(messages.len(), 1, "{messages:?}");
        let data = &messages[0].data;

        assert!(
            data.contains("multipart/mixed"),
            "an attachment makes the message multipart: {data}"
        );
        assert!(
            data.contains(r#"filename="message.txt""#),
            "the attachment keeps the plugin's filename: {data}"
        );
        // The text body is still there alongside it, rather than replaced by it.
        assert!(
            data.contains("text/plain"),
            "the body part survives: {data}"
        );
    });
}

/// With no `site_mail` configured there is nowhere for the message to go, and the
/// kernel says so rather than falling back to the `from` address.
#[test]
fn with_no_site_contact_address_the_send_is_refused() {
    common::run_test(async {
        let fixture = with_smtp();
        SITE_MAIL.hold().await;
        SiteConfig::set_site_mail(&fixture.app.db, "")
            .await
            .expect("clear the site contact address");

        let (status, json) = post_mail(&fixture.app, "NoRecipient", "Body", false).await;

        // Restore before asserting, so a failure here does not leave the key
        // empty for whichever test runs next.
        SiteConfig::set_site_mail(&fixture.app.db, SITE_CONTACT)
            .await
            .ok();

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], false, "{json}");
        assert_eq!(
            json["code"],
            trovato_sdk::host_errors::ERR_MAIL_NO_RECIPIENT,
            "expected ERR_MAIL_NO_RECIPIENT: {json}"
        );
        assert!(
            messages_for(&fixture.sink, "NoRecipient").is_empty(),
            "nothing may be sent when there is no recipient"
        );
    });
}

/// A site with no SMTP host configured cannot send anything, and the plugin is
/// told that rather than being left to guess from a generic failure.
#[test]
fn with_no_smtp_configured_the_plugin_is_told_so() {
    common::run_test(async {
        let app = without_smtp();

        let (status, json) = post_mail(app, "NoSmtp", "Body", false).await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], false, "{json}");
        assert_eq!(
            json["code"],
            trovato_sdk::host_errors::ERR_MAIL_NOT_CONFIGURED,
            "expected ERR_MAIL_NOT_CONFIGURED: {json}"
        );
    });
}

/// The `Reply-To` header of a delivered message, if it has one.
fn reply_to(message: &Envelope) -> Option<String> {
    message
        .data
        .lines()
        .find_map(|line| line.strip_prefix("Reply-To: "))
        .map(|value| value.trim().to_string())
}

/// Send through the tool with `reply_to` in the request, in a `site_mail`
/// turn: the answer and the messages that reached the sink.
async fn send_with_reply_to(
    subject: &str,
    reply_to: Option<&str>,
) -> (StatusCode, serde_json::Value, Vec<Envelope>) {
    let fixture = with_smtp();
    SITE_MAIL.hold().await;
    SiteConfig::set_site_mail(&fixture.app.db, SITE_CONTACT)
        .await
        .expect("set the site contact address");
    let mut fields = serde_json::json!({"subject": subject, "body": "Body", "attach": false});
    if let Some(address) = reply_to {
        fields["reply_to"] = serde_json::json!(address);
    }
    let (status, json) = post_mail_fields(&fixture.app, fields).await;
    (status, json, messages_for(&fixture.sink, subject))
}

/// A reply address the plugin passes becomes the message's `Reply-To`, and
/// the message still goes to the site's own address and nowhere else: the
/// kernel never sends to the reply address.
#[test]
fn a_reply_address_becomes_the_reply_to() {
    common::run_test(async {
        let (status, json, messages) =
            send_with_reply_to("WithReplyTo", Some("visitor@example.test")).await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], true, "{json}");
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].recipients, vec![SITE_CONTACT.to_string()]);
        assert_eq!(
            reply_to(&messages[0]).as_deref(),
            Some("visitor@example.test"),
            "{}",
            messages[0].data
        );
    });
}

/// A reply address the plugin passes is kept when it is the recipient's own:
/// the message is sent from a transport address nobody reads, so without the
/// header a reply would go there.
#[test]
fn a_reply_address_that_is_the_recipient_is_kept() {
    common::run_test(async {
        let (status, json, messages) =
            send_with_reply_to("ReplyToRecipient", Some(SITE_CONTACT)).await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], true, "{json}");
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(
            reply_to(&messages[0]).as_deref(),
            Some(SITE_CONTACT),
            "{}",
            messages[0].data
        );
    });
}

/// A reply address that is not one plain mailbox, or carries a control
/// character, refuses the call: nothing is queued.
#[test]
fn a_bad_reply_address_is_refused() {
    common::run_test(async {
        for (n, bad) in [
            "not an address",
            "a@example.test, b@example.test",
            "Visitor <visitor@example.test>",
            "visitor@example.test\r\nBcc: someone@example.test",
            "",
        ]
        .into_iter()
        .enumerate()
        {
            let subject = format!("BadReplyTo{n}");
            let (status, json, messages) = send_with_reply_to(&subject, Some(bad)).await;

            assert_eq!(status, StatusCode::OK, "{bad:?}: {json}");
            assert_eq!(json["sent"], false, "{bad:?}: {json}");
            assert_eq!(
                json["code"],
                trovato_sdk::host_errors::ERR_MAIL_INVALID_REQUEST,
                "{bad:?}: {json}"
            );
            assert!(messages.is_empty(), "{bad:?} was sent: {messages:?}");
        }
    });
}

/// With no reply address the message keeps today's `Reply-To`: the site's
/// address, left out when it is the recipient, as here.
#[test]
fn without_a_reply_address_the_reply_to_is_unchanged() {
    common::run_test(async {
        let (status, json, messages) = send_with_reply_to("WithoutReplyTo", None).await;

        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["sent"], true, "{json}");
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(reply_to(&messages[0]), None, "{}", messages[0].data);
    });
}

/// Leave the fixture plugin disabled so it does not load in other test binaries.
///
/// A test rather than a teardown hook, because the harness has none; it runs last
/// by name, and the tests it follows do not depend on the plugin staying enabled.
#[test]
fn zz_leaves_the_fixture_plugin_disabled() {
    common::run_test(async {
        let fixture = with_smtp();
        disable_plugin(&fixture.app).await;
    });
}
