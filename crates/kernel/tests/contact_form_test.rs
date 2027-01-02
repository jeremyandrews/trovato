#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A visitor with no account reaches the site owner (**`trovato_contact`**).
//!
//! This is the feature the three 0.101 plugin surfaces were added for, and it
//! uses all three at once, so this file is where they are proven to work
//! *together* rather than one at a time:
//!
//! - the form is the kernel's: the plugin describes it in `ApiResponse::form`,
//!   the kernel builds it through `FormService` (its `_token` and
//!   `_form_build_id`), renders it with the site's form templates, and checks
//!   a submission before the plugin hears of it (B83b). It posts with no
//!   JavaScript;
//! - the page arrives inside the site's theme, with the site header and
//!   navigation around it;
//! - the message is delivered through the `mail` host interface to the site's
//!   configured address, which the plugin never names.
//!
//! On a `host` mode network each site's message goes to the site's own
//! address, or to the network's when the site has none of its own; a reply
//! goes to the visitor; and the notice of a new account on a site goes to the
//! site's address too (DV4).
//!
//! Everything below drives the **real** `plugins/trovato_contact` wasm through
//! the real router over HTTP, into a real SMTP conversation with the loopback
//! sink in `common::smtp_sink`.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/trovato_contact/`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use common::smtp_sink::{Envelope, SmtpSink};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::SiteConfig;
use uuid::Uuid;

const PLUGIN: &str = "trovato_contact";

/// The address the site publishes as its own. The plugin never names it.
const SITE_CONTACT: &str = "owner@contact-test.local";

/// The transport identity, distinct from the contact address on purpose.
const SITE_FROM: &str = "no-reply@contact-test.local";

/// Serializes the tests that write `site_mail`, which is one site-wide key.
static SITE_MAIL_LOCK: common::SiteLock = common::SiteLock::new("site_mail");

/// `access site-wide contact form` on the anonymous and authenticated roles is
/// site-wide: every test here reads with it granted, and the one that revokes it
/// holds this for writing.
static GRANTS: common::SiteLock = common::SiteLock::new("contact_form_grants");

/// The rate-limit bucket this file's requests land in.
///
/// Without it every request falls into the shared `127.0.0.1` bucket, which is
/// 100 requests a minute for the whole suite, and a file that adds a dozen makes
/// somebody else's test fail. `TestApp::login` does the same for logins.
const BUCKET: &str = "contact_form_test";

/// Markup only the site's page template produces.
const THEME_CHROME: [&str; 2] = [r#"class="site-header""#, r#"aria-label="Main""#];

/// The sink and an app delivering to it.
struct Fixture {
    sink: SmtpSink,
    app: TestApp,
}

static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();
static NO_MAIL_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The plugin's `plugin_status` row, held while a fixture app is built, which
/// installs the plugin and then loads it: the last test, which leaves the
/// plugin disabled, takes it too, so neither it nor its copy in another
/// process disables the plugin between a build's install and its load.
static PLUGIN_STATUS: common::SiteLock = common::SiteLock::new("plugin:trovato_contact");

/// An app with the contact plugin and no mail transport.
fn no_mail_app() -> &'static TestApp {
    NO_MAIL_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(None)))
            .join()
            .expect("no mail app init thread panicked")
    })
}

/// Build the fixture once, off-thread.
///
/// `TestApp` construction compiles every plugin's wasm and its future is not
/// `Send`, which `common::run_test` requires, so it runs under `block_on` on the
/// shared runtime from a scratch thread — the same shape `plugin_api_test` uses.
fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let sink = SmtpSink::start().await;
                let app = build_app(Some(sink.port)).await;
                Fixture { sink, app }
            })
        })
        .join()
        .expect("contact fixture app init thread panicked")
    })
}

async fn build_app(smtp_port: Option<u16>) -> TestApp {
    PLUGIN_STATUS
        .hold_while(build_app_in_turn(smtp_port, false))
        .await
}

/// Build the app, in `host` mode when `hosted`: requests on
/// [`NETWORK_HOST`] are the network's own site, and each site made by
/// [`new_site`] answers on its own host under [`BASE_DOMAIN`].
async fn build_app_in_turn(smtp_port: Option<u16>, hosted: bool) -> TestApp {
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

    TestApp::with_config(move |config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
        config.smtp_host = smtp_port.map(|_| "127.0.0.1".to_string());
        config.smtp_port = smtp_port.unwrap_or_default();
        config.smtp_encryption = "none".to_string();
        config.smtp_from_email = SITE_FROM.to_string();
        config.site_url = "http://localhost:3000".to_string();
        if hosted {
            config.runtime.tenant_resolution = TenantResolution::Host;
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
            // A public address, so account mail (the new account notice) is sent.
            config.site_url = format!("https://{NETWORK_HOST}");
            config.runtime.site_url = format!("https://{NETWORK_HOST}");
        }
    })
    .await
}

async fn text_body(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The value of the hidden input `name` in `html`.
fn hidden(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}" value=""#);
    let start = html
        .find(&needle)
        .unwrap_or_else(|| panic!("no {name} in the form: {html}"))
        + needle.len();
    let end = start + html[start..].find('"').expect("value end");
    html[start..end].to_string()
}

/// What a visitor holds after loading the form: the session cookie, and the
/// form's token and build id.
struct Loaded {
    cookies: String,
    token: String,
    build_id: String,
}

/// GET the form.
async fn get_form(app: &TestApp) -> Loaded {
    get_form_on(app, None).await
}

/// GET the form on `host`, or with no `Host` header for `None`.
async fn get_form_on(app: &TestApp, host: Option<&str>) -> Loaded {
    let mut request =
        Request::get("/contact").header("x-forwarded-for", common::test_ip_for(BUCKET));
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app.request(request.body(Body::empty()).unwrap()).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the contact form must be public"
    );
    let cookies = common::extract_cookies(&response);
    let html = text_body(response).await;
    Loaded {
        cookies,
        token: hidden(&html, "_token"),
        build_id: hidden(&html, "_form_build_id"),
    }
}

/// POST the form with the given body, under the given session.
async fn post_form(app: &TestApp, cookies: &str, body: String) -> (StatusCode, String) {
    post_form_on(app, None, cookies, body, &[SITE_CONTACT]).await
}

/// POST the form on `host` (no `Host` header for `None`), then send what is
/// queued for any of `deliver_to`.
async fn post_form_on(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    body: String,
    deliver_to: &[&str],
) -> (StatusCode, String) {
    let mut request = Request::post("/contact")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("x-forwarded-for", common::test_ip_for(BUCKET));
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await;
    // The plugin's call queues the message (BG18); send it, as a worker would.
    app.deliver_mail_to(deliver_to).await;
    let status = response.status();
    (status, text_body(response).await)
}

/// A valid submission body carrying `token` and `build_id`, with a unique
/// subject so the test can find its own message in the sink.
fn submission(token: &str, build_id: &str, subject: &str, attach: bool) -> String {
    format!(
        "_token={token}&_form_build_id={build_id}&name=Ada+Lovelace&email=ada%40example.test\
         &subject={subject}&message=Please+get+in+touch{}",
        if attach { "&attach=1" } else { "" }
    )
}

/// The messages the sink holds whose subject names this test.
fn messages_for(sink: &SmtpSink, subject: &str) -> Vec<Envelope> {
    sink.messages()
        .into_iter()
        .filter(|m| m.data.contains(subject))
        .collect()
}

/// Point the site's contact address at the sink, and start the plugin's mail
/// bucket (`mail`, `plugin:trovato_contact`, 100 an hour, one for the whole
/// network) empty. Called in a `site_mail` turn: the bucket counts every
/// message both copies of this target send, and twenty gate runs of both send
/// more than an hour's worth, so a turn that did not start it empty would be
/// refused for the other copy's earlier messages.
async fn set_site_contact(app: &TestApp) {
    SiteConfig::set_site_mail(&app.db, SITE_CONTACT)
        .await
        .expect("set the site contact address");
    app.state
        .rate_limiter()
        .reset("mail", &format!("plugin:{PLUGIN}"))
        .await
        .expect("empty the plugin's mail bucket");
}

/// **All three surfaces, together.** An anonymous visitor loads the form, posts
/// it with no JavaScript and no header, and the message reaches the site's
/// configured address.
#[test]
fn a_visitor_with_no_account_sends_a_message_to_the_site_owner() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        let (status, html) = post_form(
            &fixture.app,
            &form.cookies,
            submission(&form.token, &form.build_id, "AllThree", false),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("Thank you, Ada Lovelace"),
            "the confirmation must name the sender: {html}"
        );
        // Themed, like the form was.
        for marker in THEME_CHROME {
            assert!(html.contains(marker), "missing {marker}: {html}");
        }

        let messages = messages_for(&fixture.sink, "AllThree");
        assert_eq!(messages.len(), 1, "{messages:?}");
        let message = &messages[0];

        // The recipient the plugin never named.
        assert_eq!(message.recipients, vec![SITE_CONTACT.to_string()]);
        assert!(
            message.data.contains("Subject: [contact] AllThree"),
            "{}",
            message.data
        );
        // The visitor's address is in the body as well as in the Reply-To.
        assert!(
            message.data.contains("ada@example.test"),
            "{}",
            message.data
        );
        assert!(
            message.data.contains("Please get in touch"),
            "{}",
            message.data
        );
    });
}

/// A plugin page whose plugin declares the `mail` host interface carries the
/// visitor notice when the site, reached at a public address, has no mail
/// transport. A loopback `SITE_URL` alone does not: the contact message needs
/// no link, so it is still delivered. A developer on localhost sees nothing.
#[test]
fn the_form_tells_a_public_visitor_only_when_the_site_cannot_send_mail() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let notice = "This website is misconfigured and cannot send email right now";
        let cases = [
            (&fixture().app, "example.com", false),
            (no_mail_app(), "example.com", true),
            (no_mail_app(), "localhost", false),
        ];
        for (app, host, shown) in cases {
            let response = app
                .request(
                    Request::get("/contact")
                        .header(header::HOST, host)
                        .header("x-forwarded-for", common::test_ip_for(BUCKET))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(text_body(response).await.contains(notice), shown, "{host}");
        }
    });
}

/// The form arrives inside the site's theme, which is what makes it a usable
/// public page rather than an unstyled fragment.
#[test]
fn the_form_is_rendered_into_the_site_theme() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();

        let response = fixture
            .app
            .request(
                Request::get("/contact")
                    .header("x-forwarded-for", common::test_ip_for(BUCKET))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/html; charset=utf-8"),
        );
        let html = text_body(response).await;

        assert!(html.contains("<!DOCTYPE html>"), "{html}");
        for marker in THEME_CHROME {
            assert!(html.contains(marker), "missing {marker}: {html}");
        }
        // The form itself, with no JavaScript in it.
        //
        // Asserted on the form element rather than on the page: a themed page
        // carries the site's own `trovato.js`, and the claim here is that *the
        // form* needs no scripting, not that the site ships none.
        assert!(
            html.contains(r#"<form id="trovato_contact_message" action="/contact" method="post""#),
            "the kernel's form templates drew it: {html}"
        );
        assert!(html.contains(r#"name="message""#), "{html}");
        assert!(html.contains(r#"name="_form_build_id""#), "{html}");

        let form_start = html
            .find("<form id=\"trovato_contact_message\"")
            .expect("the form");
        let form_end = html[form_start..].find("</form>").expect("the form's end") + form_start;
        let form = &html[form_start..form_end];
        assert!(!form.contains("<script"), "no script in the form: {form}");
        assert!(
            !form.contains(" on"),
            "no inline event handlers in the form: {form}"
        );
    });
}

/// A themed plugin page has a heading.
///
/// `ApiResponse::themed` carries a title, and `render_page` put it in the context
/// where the theme used it for the document title only, so the page rendered with
/// no `<h1>` at all: a visitor saw the site chrome and a bare form, and a screen
/// reader found no heading to navigate by. The title is the page's heading too.
#[test]
fn the_themed_page_renders_its_title_as_the_page_heading() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();

        let response = fixture
            .app
            .request(
                Request::get("/contact")
                    .header("x-forwarded-for", common::test_ip_for(BUCKET))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = text_body(response).await;

        // The plugin's title, as the page's heading.
        assert!(
            html.contains("<h1 class=\"page-title\">Contact</h1>"),
            "the themed page must render its title as an h1: {html}"
        );
        // Exactly one, and it precedes the plugin's body.
        assert_eq!(html.matches("<h1").count(), 1, "one h1 per page: {html}");
        let heading = html.find("<h1").expect("the heading");
        let form = html
            .find("<form id=\"trovato_contact_message\"")
            .expect("the form");
        assert!(heading < form, "the heading comes before the form");
    });
}

/// A post with no token is refused by the kernel before the plugin sees it, and
/// nothing is sent.
#[test]
fn a_submission_with_no_token_is_refused_and_sends_nothing() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        let body = format!(
            "_form_build_id={}&name=Ada&email=ada%40example.test&subject=NoToken&message=hello",
            form.build_id
        );
        let (status, _) = post_form(&fixture.app, &form.cookies, body).await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            messages_for(&fixture.sink, "NoToken").is_empty(),
            "a refused post must not send mail"
        );
    });
}

/// The same for a forged token: 403, and nothing sent.
#[test]
fn a_submission_with_a_forged_token_is_refused_and_sends_nothing() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        let (status, _) = post_form(
            &fixture.app,
            &form.cookies,
            submission("not-a-real-token", &form.build_id, "Forged", false),
        )
        .await;

        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            messages_for(&fixture.sink, "Forged").is_empty(),
            "a forged token must not send mail"
        );
    });
}

/// Invalid input comes back as the form, with the errors, what the visitor
/// typed and a fresh token, and that fresh form works — which is the part that
/// makes a rejected submission recoverable rather than a dead end. The empty
/// message is the kernel's required check; the plugin never hears of it.
#[test]
fn an_invalid_submission_can_be_corrected_and_resubmitted() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;

        // No message: understood, and not acted on.
        let bad = format!(
            "_token={}&_form_build_id={}&name=Ada&email=ada%40example.test&subject=Retry&message=",
            form.token, form.build_id
        );
        let (status, html) = post_form(&fixture.app, &form.cookies, bad).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{html}");
        assert!(html.contains("Message is required."), "{html}");
        assert!(
            html.contains(r#"value="Retry""#),
            "what was typed stays: {html}"
        );
        for marker in THEME_CHROME {
            assert!(html.contains(marker), "missing {marker}: {html}");
        }
        assert!(
            messages_for(&fixture.sink, "Retry").is_empty(),
            "an invalid submission must not send mail"
        );

        // The re-rendered form carries a fresh token, because the submitted one
        // was spent verifying the request that failed validation.
        let fresh = hidden(&html, "_token");
        assert_ne!(
            fresh, form.token,
            "the re-render must not reuse a spent token"
        );
        let build_id = hidden(&html, "_form_build_id");

        let (status, html) = post_form(
            &fixture.app,
            &form.cookies,
            submission(&fresh, &build_id, "Retry", false),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(messages_for(&fixture.sink, "Retry").len(), 1);
    });
}

/// The plugin's own rule, run by the kernel through `tap_form_validate`: an
/// address with no `@` is refused on the form, beside its field.
#[test]
fn the_plugins_own_check_is_shown_on_the_form() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        let body = format!(
            "_token={}&_form_build_id={}&name=Ada&email=nope&subject=BadAddress&message=hi",
            form.token, form.build_id
        );
        let (status, html) = post_form(&fixture.app, &form.cookies, body).await;

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{html}");
        assert!(
            html.contains("That email address does not look right."),
            "{html}"
        );
        assert!(
            html.contains(r#"id="error-email""#),
            "beside its field: {html}"
        );
        assert!(messages_for(&fixture.sink, "BadAddress").is_empty());
    });
}

/// A post shaped like the old hand written form (a token, no build id) is let
/// through the token check and reaches the plugin with no checked values, and
/// the plugin sends nothing: it acts only on what the kernel checked.
#[test]
fn a_post_without_the_kernels_form_sends_nothing() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        let body = format!(
            "_token={}&name=Ada&email=ada%40example.test&subject=NoBuildId&message=hi",
            form.token
        );
        let (status, html) = post_form(&fixture.app, &form.cookies, body).await;

        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains(r#"id="trovato_contact_message""#), "{html}");
        assert!(messages_for(&fixture.sink, "NoBuildId").is_empty());
    });
}

/// The attachment path, end to end: the visitor asks for a copy and it arrives as
/// a MIME part.
#[test]
fn a_visitor_can_attach_a_copy_of_the_message() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        let (status, html) = post_form(
            &fixture.app,
            &form.cookies,
            submission(&form.token, &form.build_id, "Attached", true),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let messages = messages_for(&fixture.sink, "Attached");
        assert_eq!(messages.len(), 1, "{messages:?}");
        let data = &messages[0].data;
        assert!(data.contains("multipart/mixed"), "{data}");
        assert!(data.contains(r#"filename="message.txt""#), "{data}");
    });
}

/// What a stranger types is escaped on the way back out, by the kernel's form
/// templates, which now draw the form.
#[test]
fn markup_a_visitor_types_comes_back_escaped() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let form = get_form(&fixture.app).await;
        // Invalid on purpose (no message), so the values come back in the form.
        let body = format!(
            "_token={}&_form_build_id={}&name=%3Cscript%3Ealert(1)%3C%2Fscript%3E\
             &email=nope&subject=Escaped&message=",
            form.token, form.build_id
        );
        let (status, html) = post_form(&fixture.app, &form.cookies, body).await;

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "unescaped markup reached the page: {html}"
        );
        assert!(html.contains("&lt;script&gt;"), "{html}");
    });
}

/// Leave the plugin disabled so it does not load in other test binaries.
#[test]
fn zz_leaves_the_plugin_disabled() {
    common::run_test(async {
        let fixture = fixture();
        PLUGIN_STATUS.hold().await;
        sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
            .bind(PLUGIN)
            .execute(&fixture.app.db)
            .await
            .ok();
    });
}

/// The permission both routes ask (B183), Drupal's name for it.
const PERMISSION: &str = "access site-wide contact form";

/// The well-known role ids (`roles` seed).
const ANONYMOUS: Uuid = Uuid::from_u128(1);
const AUTHENTICATED: Uuid = Uuid::from_u128(2);

async fn set_grant(app: &TestApp, role: Uuid, granted: bool) {
    let sql = if granted {
        "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM role_permissions WHERE role_id = $1 AND permission = $2"
    };
    sqlx::query(sql)
        .bind(role)
        .bind(PERMISSION)
        .execute(&app.db)
        .await
        .expect("change the grant");
    app.state.permissions().invalidate_all();
}

async fn status_of(app: &TestApp, request: Request<Body>, cookies: &str) -> StatusCode {
    app.request_with_cookies(request, cookies).await.status()
}

/// `access site-wide contact form`: the plugin's migration grants it to the
/// anonymous and authenticated roles, so the form is open as it always was;
/// revoked from a role, both routes refuse that role (403 signed in, and the
/// 401 the kernel gives every plugin route for nobody signed in).
#[test]
fn the_form_follows_the_access_site_wide_contact_form_permission() {
    common::run_test(async {
        GRANTS.hold().await;
        let fixture = fixture();
        let app = &fixture.app;

        // Granted by the plugin's migration, to both roles.
        let granted: Vec<Uuid> = sqlx::query_scalar(
            "SELECT role_id FROM role_permissions WHERE permission = $1 ORDER BY role_id",
        )
        .bind(PERMISSION)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(
            granted.contains(&ANONYMOUS) && granted.contains(&AUTHENTICATED),
            "granted to anonymous and authenticated on enable: {granted:?}"
        );
        // Whatever happens below, the grants go back.
        {
            let db = app.db.clone();
            common::defer_cleanup(move || async move {
                for role in [ANONYMOUS, AUTHENTICATED] {
                    sqlx::query(
                        "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) \
                         ON CONFLICT DO NOTHING",
                    )
                    .bind(role)
                    .bind(PERMISSION)
                    .execute(&db)
                    .await
                    .expect("restore the grant");
                }
            });
        }

        let name = common::username("b183contact");
        app.create_test_user(
            &name,
            "B183-contact-Password-1",
            &format!("{name}@example.test"),
        )
        .await;
        let id = common::user_id_of(app, &name).await;
        {
            let db = app.db.clone();
            common::defer_cleanup(move || async move {
                sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await
                    .expect("delete the account");
            });
        }
        let member = app.login(&name, "B183-contact-Password-1").await;
        let get = || {
            Request::get("/contact")
                .header("x-forwarded-for", common::test_ip_for(BUCKET))
                .body(Body::empty())
                .unwrap()
        };
        let post = || {
            Request::post("/contact")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(BUCKET))
                .body(Body::from("name=x&email=x%40example.test&message=x"))
                .unwrap()
        };

        assert_eq!(status_of(app, get(), &member).await, StatusCode::OK);
        assert_eq!(status_of(app, get(), "").await, StatusCode::OK);

        // Revoked from authenticated users: a member is refused both routes,
        // a visitor still has the form.
        set_grant(app, AUTHENTICATED, false).await;
        assert_eq!(status_of(app, get(), &member).await, StatusCode::FORBIDDEN);
        assert_eq!(status_of(app, post(), &member).await, StatusCode::FORBIDDEN);
        assert_eq!(status_of(app, get(), "").await, StatusCode::OK);

        // Revoked from everyone, as jibnotes had it.
        set_grant(app, ANONYMOUS, false).await;
        assert_eq!(status_of(app, get(), "").await, StatusCode::UNAUTHORIZED);
        assert_eq!(status_of(app, post(), "").await, StatusCode::UNAUTHORIZED);

        // Granted back, the form renders again.
        set_grant(app, ANONYMOUS, true).await;
        set_grant(app, AUTHENTICATED, true).await;
        assert_eq!(status_of(app, get(), &member).await, StatusCode::OK);
        let form = get_form(app).await;
        assert!(!form.token.is_empty());
    });
}

// =============================================================================
// Hosted sites (DV4): each site's contact mail reaches the site's own address
// =============================================================================

/// The network host of the [`hosted`] app.
const NETWORK_HOST: &str = "network.contact-sites.invalid";

/// The domain each site of the [`hosted`] app is made under.
const BASE_DOMAIN: &str = "contact-sites.invalid";

/// A `host` mode app with the contact plugin, delivering to its own sink.
static HOSTED: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

/// Built once, off thread, as [`fixture`] is.
fn hosted() -> &'static Fixture {
    HOSTED.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let sink = SmtpSink::start().await;
                let app = PLUGIN_STATUS
                    .hold_while(build_app_in_turn(Some(sink.port), true))
                    .await;
                Fixture { sink, app }
            })
        })
        .join()
        .expect("hosted contact fixture app init thread panicked")
    })
}

/// A new site on the [`hosted`] app, with `own_mail` as its own address when
/// given, removed with every row left on it when the test ends. Returns the
/// site's id and host.
async fn new_site(app: &TestApp, label: &str, own_mail: Option<&str>) -> (Uuid, String) {
    let machine = format!("{label}-{}", &Uuid::now_v7().simple().to_string()[16..]);
    let created = trovato_kernel::services::tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        "owner",
        &format!("owner-{machine}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create a site of the test's own");
    let site = created.tenant.id;
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        for sql in common::own_site::SITE_ROWS {
            let _ = sqlx::query(*sql).bind(site).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    if let Some(mail) = own_mail {
        SiteConfig::set_for_tenant(&app.db, "site_mail", serde_json::json!(mail), site)
            .await
            .expect("give the site its own address");
    }
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    (
        site,
        created
            .primary_domain
            .expect("a new site has a primary domain"),
    )
}

/// A subject naming this test run, so a message is found by it alone.
fn unique(label: &str) -> String {
    format!("{label}{}", &Uuid::now_v7().simple().to_string()[20..])
}

/// Send a message through `host`'s contact form with `subject`, delivering
/// whatever is queued for any of `deliver_to`.
async fn send_on(app: &TestApp, host: &str, subject: &str, deliver_to: &[&str]) {
    let form = get_form_on(app, Some(host)).await;
    let (status, html) = post_form_on(
        app,
        Some(host),
        &form.cookies,
        submission(&form.token, &form.build_id, subject, false),
        deliver_to,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{host}: {html}");
    assert!(
        html.contains("Thank you, Ada Lovelace"),
        "{host} did not confirm the message: {html}"
    );
}

/// Who received the message carrying `subject`: every recipient of every
/// message naming it.
fn recipients_of(sink: &SmtpSink, subject: &str) -> Vec<String> {
    messages_for(sink, subject)
        .into_iter()
        .flat_map(|m| m.recipients)
        .collect()
}

/// Two sites with addresses of their own each receive their own contact
/// message and not the other's, and the network's address receives neither.
#[test]
fn each_hosted_site_receives_only_its_own_contact_mail() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = hosted();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;
        let first_mail = "owner@first-site.contact-test.local";
        let second_mail = "owner@second-site.contact-test.local";
        let (_, first) = new_site(&fixture.app, "contact-first", Some(first_mail)).await;
        let (_, second) = new_site(&fixture.app, "contact-second", Some(second_mail)).await;
        let everyone = [first_mail, second_mail, SITE_CONTACT];

        let to_first = unique("ToFirstSite");
        let to_second = unique("ToSecondSite");
        send_on(&fixture.app, &first, &to_first, &everyone).await;
        send_on(&fixture.app, &second, &to_second, &everyone).await;

        assert_eq!(
            recipients_of(&fixture.sink, &to_first),
            vec![first_mail.to_string()],
            "the first site's message must reach its own address and no other"
        );
        assert_eq!(
            recipients_of(&fixture.sink, &to_second),
            vec![second_mail.to_string()],
            "the second site's message must reach its own address and no other"
        );
    });
}

/// The network's own site, reached on the network host, still mails the
/// network's address.
#[test]
fn the_networks_own_site_still_mails_the_networks_address() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = hosted();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;
        // A site with an address of its own exists beside it, and is not
        // where the network's message goes.
        let site_mail = "owner@beside.contact-test.local";
        new_site(&fixture.app, "contact-beside", Some(site_mail)).await;

        let subject = unique("ToTheNetwork");
        send_on(
            &fixture.app,
            NETWORK_HOST,
            &subject,
            &[SITE_CONTACT, site_mail],
        )
        .await;

        assert_eq!(
            recipients_of(&fixture.sink, &subject),
            vec![SITE_CONTACT.to_string()]
        );
    });
}

/// A site with no address of its own inherits the network's, as every site
/// setting the network holds is inherited, so its contact mail goes there.
#[test]
fn a_site_with_no_address_of_its_own_mails_the_networks() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = hosted();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;
        let (_, host) = new_site(&fixture.app, "contact-inherits", None).await;

        let subject = unique("ToAnInheritingSite");
        send_on(&fixture.app, &host, &subject, &[SITE_CONTACT]).await;

        assert_eq!(
            recipients_of(&fixture.sink, &subject),
            vec![SITE_CONTACT.to_string()]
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

/// Pressing Reply on a contact message writes to the visitor: the message
/// carries the address the visitor typed as its `Reply-To`.
#[test]
fn a_reply_to_a_contact_message_goes_to_the_visitor() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let subject = unique("ReplyToVisitor");
        let form = get_form(&fixture.app).await;
        let (status, html) = post_form(
            &fixture.app,
            &form.cookies,
            submission(&form.token, &form.build_id, &subject, false),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");

        let messages = messages_for(&fixture.sink, &subject);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].recipients, vec![SITE_CONTACT.to_string()]);
        assert_eq!(
            reply_to(&messages[0]).as_deref(),
            Some("ada@example.test"),
            "{}",
            messages[0].data
        );
    });
}

/// A submission from `email`, as [`submission`] writes one.
fn submission_from(form: &Loaded, email: &str, subject: &str) -> String {
    submission(&form.token, &form.build_id, subject, false)
        .replace("ada%40example.test", &urlencoding::encode(email))
}

/// The form takes only an address the kernel takes as a reply address: any
/// other is refused beside its field, so no message arrives that the owner
/// cannot answer. Nothing is queued, and nothing of the plugin's mail bucket
/// is spent.
#[test]
fn an_address_the_owner_could_not_reply_to_is_refused_on_the_form() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let subject = unique("NoReplyPossible");
        for bad in [
            "ada@example_domain.test",
            "ada@exämple.test",
            "ada,bob@example.test",
        ] {
            let form = get_form(&fixture.app).await;
            let body = submission_from(&form, bad, &subject);
            let (status, html) = post_form(&fixture.app, &form.cookies, body).await;

            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {html}");
            assert!(
                html.contains("That email address does not look right."),
                "{bad}: {html}"
            );
        }
        assert!(messages_for(&fixture.sink, &subject).is_empty());
        let spent = fixture
            .app
            .state
            .rate_limiter()
            .get_count("mail", &format!("plugin:{PLUGIN}"))
            .await
            .unwrap();
        assert_eq!(spent, 0, "a refused address must spend none of the bucket");
    });
}

/// An unusual address the form takes reaches the owner as the `Reply-To`:
/// what the form accepts, the kernel accepts.
#[test]
fn an_unusual_address_the_form_takes_is_the_reply_to() {
    common::run_test(async {
        GRANTS.hold_shared().await;
        let fixture = fixture();
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(&fixture.app).await;

        let subject = unique("UnusualReplyTo");
        let address = "o'brien_ada/x=1@xn--exmple-cua.test";
        let form = get_form(&fixture.app).await;
        let body = submission_from(&form, address, &subject);
        let (status, html) = post_form(&fixture.app, &form.cookies, body).await;

        assert_eq!(status, StatusCode::OK, "{html}");
        let messages = messages_for(&fixture.sink, &subject);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(
            reply_to(&messages[0]).as_deref(),
            Some(address),
            "{}",
            messages[0].data
        );
    });
}

/// The settings registration reads, which are the network's: every test that
/// changes them takes this turn, as `registration_mode_test` does.
static REGISTRATION: common::SiteLock = common::SiteLock::new("user_registration");

/// The notice of a new account made on a hosted site goes to that site's own
/// address, not the network's: the people who run the site approve its
/// members.
#[test]
fn a_new_account_notice_reaches_the_sites_own_address() {
    common::run_test(async {
        let fixture = hosted();
        let app = &fixture.app;
        REGISTRATION.hold().await;
        SITE_MAIL_LOCK.hold().await;
        set_site_contact(app).await;
        let site_mail = "owner@registering.contact-test.local";
        let (_, host) = new_site(app, "contact-register", Some(site_mail)).await;

        // Open registration and turn the notice on, as they were after.
        let keys = [
            "user_registration",
            "allow_user_registration",
            "notify_admin_on_register",
        ];
        let mut before = Vec::new();
        for key in keys {
            before.push((key, SiteConfig::get(&app.db, key).await.unwrap()));
        }
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            for (key, value) in before {
                match value {
                    Some(value) => SiteConfig::set(&db, key, value).await.unwrap(),
                    None => {
                        SiteConfig::delete(&db, key).await.unwrap();
                    }
                }
            }
        });
        trovato_kernel::models::RegistrationMode::Open
            .save(&app.db)
            .await
            .unwrap();
        SiteConfig::set(&app.db, "notify_admin_on_register", serde_json::json!(true))
            .await
            .unwrap();

        let name = unique("newcomer");
        let response = app
            .request(
                Request::post("/user/register/json")
                    .header(header::HOST, &host)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", common::test_ip_for(BUCKET))
                    .body(Body::from(
                        serde_json::json!({
                            "username": name,
                            "mail": format!("{name}@visitor.contact-test.local"),
                            "password": "a long and unguessable passphrase 7",
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        let body = text_body(response).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        app.deliver_mail_to(&[site_mail, SITE_CONTACT]).await;

        let notices: Vec<String> = messages_for(&fixture.sink, &name)
            .into_iter()
            .filter(|m| m.data.contains("New user registration"))
            .flat_map(|m| m.recipients)
            .collect();
        assert_eq!(
            notices,
            vec![site_mail.to_string()],
            "the notice of {name} must reach the site's own address only"
        );
    });
}
