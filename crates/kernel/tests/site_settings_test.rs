#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's owner changes the site's own settings (BG146).
//!
//! On a site's own host `/admin/config/site` is open to holders of
//! `administer site settings`, which the seeded `owner` role has: the site's
//! name, slogan, email address, front page and `llms.txt` text, saved through
//! the tool `site_settings_save`. The change shows on the next request and
//! reaches no other site and nothing of the network's.
//!
//! Requires Postgres + Redis. The tests that change the network's own
//! settings run on a scratch database of their own, since every test of the
//! suite reads those rows; the others remove every site and item they make.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::smtp_sink::SmtpSink;
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use trovato_kernel::auth_scope::TokenGrant;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, CreateUser, SiteConfig, User};
use trovato_kernel::services::email::NewMail;
use trovato_kernel::services::mail_worker::{DrainScope, Lane, MailWorker};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg146-settings.invalid";
const BASE_DOMAIN: &str = "bg146-settings.invalid";
const PASSWORD: &str = "test-password-123";

const PATH: &str = "/admin/config/site";
const FORM: &str = "site_own_settings_form";
const PERMISSION: &str = "administer site settings";
const GET_TOOL: &str = "site_settings_get";
const SAVE_TOOL: &str = "site_settings_save";
/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_site_owner_settings.sql";

const KEYS: [&str; 5] = [
    "llms_txt",
    "site_front_page",
    "site_mail",
    "site_name",
    "site_slogan",
];

struct Fixture {
    app: TestApp,
    mail: SmtpSink,
}

static FIXTURE: std::sync::OnceLock<Fixture> = std::sync::OnceLock::new();

/// A `host` mode app over `database`, or over the shared test database.
async fn hosted(database: Option<String>) -> Fixture {
    let mail = SmtpSink::start().await;
    let port = mail.port;
    let app = TestApp::with_config(|config| {
        if let Some(url) = database {
            config.database_url = url;
        }
        config.database_max_connections = 8;
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some(NETWORK_HOST.to_string());
        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
        config.site_url = format!("https://{NETWORK_HOST}");
        config.runtime.site_url = format!("https://{NETWORK_HOST}");
        config.smtp_host = Some("127.0.0.1".to_string());
        config.smtp_port = port;
        config.smtp_encryption = "none".to_string();
    })
    .await;
    Fixture { app, mail }
}

fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(hosted(None)))
            .join()
            .expect("host mode test app init thread panicked")
    })
}

/// An install of a test's own, whose network settings it may change.
async fn own_install() -> (ScratchDb, Fixture) {
    ScratchDb::drop_stale("sitesettings").await;
    let db = ScratchDb::create("sitesettings").await;
    trovato_kernel::db::run_migrations(db.pool())
        .await
        .expect("migrate the scratch database");
    let fixture = hosted(Some(db.url())).await;
    (db, fixture)
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

// ---------------------------------------------------------------------------
// Sites, accounts, items and mail
// ---------------------------------------------------------------------------

struct Site<'a> {
    fixture: &'a Fixture,
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// A site whose account `owner` has [`PASSWORD`], removed when the test ends.
async fn seed_site<'a>(fixture: &'a Fixture, label: &str) -> Site<'a> {
    let app = &fixture.app;
    let machine = format!("{label}-{}", suffix());
    let created = tenant_service::create_site_with_new_owner(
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
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
            "DELETE FROM tool_invocation WHERE user_id IN \
                 (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM tool_proposal WHERE user_id IN \
                 (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM security_audit_log WHERE actor_id IN \
                 (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        fixture,
        host: created.primary_domain.expect("a primary domain"),
        tenant,
        machine,
        owner: created.owner_id,
    }
}

impl Site<'_> {
    fn app(&self) -> &TestApp {
        &self.fixture.app
    }

    /// An account of this site holding `role`, with [`PASSWORD`].
    async fn person(&self, name: &str, role: &str) -> Uuid {
        let user = tenant_scope::scope(
            scope_of(self.tenant),
            User::create(
                &self.app().db,
                CreateUser {
                    name: name.to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("{name}-{}@{BASE_DOMAIN}", self.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create the account");
        site_roles::add_member(&self.app().db, &self.machine, name, &[role])
            .await
            .expect("give the role");
        user.id
    }

    /// The five settings this site holds of its own.
    async fn own(&self) -> BTreeMap<String, Value> {
        rows_of(self.app(), self.tenant)
            .await
            .into_iter()
            .filter(|(key, _)| KEYS.contains(&key.as_str()))
            .collect()
    }

    async fn tool(&self, user: Uuid, name: &str, input: Value) -> Result<Value, ToolError> {
        call(
            self.app(),
            scope_of(self.tenant),
            &Principal::session(user),
            Channel::Form,
            name,
            input,
        )
        .await
        .map(Invoked::into_value)
    }

    /// Queue one mail from this site and send it with `worker`: the headers
    /// it arrived with.
    async fn mail(&self, worker: &MailWorker) -> String {
        let to = format!("to-{}@{BASE_DOMAIN}", Uuid::now_v7().simple());
        let email = self.app().state.email().expect("mail is configured");
        let mut mail = NewMail::notification("bg146", &to, "Probe", "Probe.");
        mail.tenant_id = self.tenant;
        email.queue_now(mail).await.expect("queue a mail");
        let stats = worker.drain().await.expect("send the mail");
        assert_eq!(stats.sent, 1, "{stats:?}");
        let message = self
            .fixture
            .mail
            .messages()
            .into_iter()
            .find(|m| m.recipients.contains(&to))
            .expect("the mail arrived");
        message.data.split("\r\n\r\n").next().unwrap().to_string()
    }

    fn mail_worker(&self) -> MailWorker {
        MailWorker::new(
            self.app().state.email().expect("mail is configured"),
            Lane::Any,
            DrainScope::Tenant(self.tenant),
        )
    }
}

async fn call(
    app: &TestApp,
    scope: Scope,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
) -> Result<Invoked, ToolError> {
    tenant_scope::scope(
        scope,
        tools::invoke(&app.state, principal, channel, name, input, Mode::Execute),
    )
    .await
}

/// Every setting stored on `tenant`.
async fn rows_of(app: &TestApp, tenant: Uuid) -> BTreeMap<String, Value> {
    sqlx::query_as::<_, (String, Value)>("SELECT key, value FROM site_config WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_all(&app.db)
        .await
        .expect("read the settings")
        .into_iter()
        .collect()
}

/// Which tenants other than `site` hold a setting containing `marker`.
async fn held_elsewhere(app: &TestApp, site: Uuid, marker: &str) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT tenant_id, key FROM site_config \
         WHERE tenant_id <> $1 AND position($2 IN value::text) > 0",
    )
    .bind(site)
    .bind(marker)
    .fetch_all(&app.db)
    .await
    .expect("read every site's settings")
}

/// A published page of `tenant` by `author`, removed when the test ends.
async fn item_on(app: &TestApp, tenant: Uuid, title: &str, author: Uuid) -> String {
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let id = tenant_scope::scope(
        scope_of(tenant),
        app.state.items().create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin,
        ),
    )
    .await
    .expect("create the item")
    .id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    format!("/item/{id}")
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host.
struct Browser<'a> {
    app: &'a TestApp,
    host: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,
    body: String,
}

impl<'a> Browser<'a> {
    fn anonymous(app: &'a TestApp, host: &str) -> Self {
        Self {
            app,
            host: host.to_string(),
            cookies: String::new(),
        }
    }

    async fn sign_in(app: &'a TestApp, host: &str, name: &str) -> Self {
        let mut browser = Self::anonymous(app, host);
        let response = app
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, host)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "username": name, "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "sign {name} in on {host}"
        );
        browser.cookies = extract_cookies(&response);
        browser
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        let response = self
            .app
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("accept", "text/html")
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .expect("read body");
        Answer {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(Request::get(path), String::new()).await
    }

    async fn page(&self, path: &str) -> String {
        let answer = self.get(path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        answer.body
    }

    async fn post(&self, path: &str, body: String) -> Answer {
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }

    /// Open the settings page and save it as a browser does: every field as
    /// it is shown, with `changes` in place of some of them.
    async fn save(&self, changes: &[(&str, &str)]) -> Answer {
        let html = self.page(PATH).await;
        self.post(PATH, filled(&html, changes)).await
    }
}

/// The site's form on `html` as a browser would post it, with `changes`.
fn filled(html: &str, changes: &[(&str, &str)]) -> String {
    let mut body = form_fields(html, FORM);
    let mut fields: BTreeMap<String, String> =
        ["site_name", "site_slogan", "site_mail", "front_page"]
            .iter()
            .map(|name| (name.to_string(), input_value(html, name)))
            .collect();
    fields.insert("llms_txt".to_string(), textarea_value(html, "llms_txt"));
    for (name, value) in changes {
        fields.insert(name.to_string(), value.to_string());
    }
    for (name, value) in fields {
        body.push_str(&format!("&{name}={}", enc(&value)));
    }
    body
}

fn unescape(html: &str) -> String {
    html.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&")
}

/// The value the text box `name` shows.
fn input_value(html: &str, name: &str) -> String {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no field {name}"));
    let start = html[..at].rfind('<').unwrap();
    let tag = &html[start..start + html[start..].find('>').unwrap()];
    tag.split(" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .map(unescape)
        .unwrap_or_default()
}

fn textarea_value(html: &str, name: &str) -> String {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no field {name}"));
    let open = at + html[at..].find('>').unwrap() + 1;
    let close = open + html[open..].find("</textarea>").expect("a textarea");
    // The parser drops one line break right after the tag.
    unescape(
        html[open..close]
            .strip_prefix('\n')
            .unwrap_or(&html[open..close]),
    )
}

fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

/// The message beside the field `name`, which must be marked as wrong.
fn error_at<'h>(html: &'h str, name: &str) -> &'h str {
    let at = html
        .find(&format!("id=\"{name}-error\""))
        .unwrap_or_else(|| panic!("no error at {name}: {html}"));
    let rest = &html[at..];
    &rest[..rest.find("</p>").unwrap()]
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// The owner of A saves all five settings. A's pages, `/`, `/llms.txt` and
/// the `Reply-To` of its next mail show them on the next request, from caches
/// that held the old answers; B and the network hold and show none of it, and
/// the audit trail names the keys.
#[test]
fn an_owner_saves_every_setting_and_only_that_site_shows_it() {
    run_test(async {
        let a = seed_site(fixture(), "bg146a").await;
        let b = seed_site(fixture(), "bg146b").await;
        let app = a.app();
        let m = suffix();
        let front = item_on(app, a.tenant, &format!("Front of A {m}"), a.owner).await;
        let owner = Browser::sign_in(app, &a.host, "owner").await;
        let visitor = Browser::anonymous(app, &a.host);
        let on_b = Browser::anonymous(app, &b.host);
        let worker = a.mail_worker();

        // Everything that caches holds the old answer first.
        assert!(!visitor.page("/").await.contains(&m));
        assert_eq!(visitor.get("/llms.txt").await.status, StatusCode::NOT_FOUND);
        assert!(!a.mail(&worker).await.contains(&m));

        let name = format!("Harbour {m}");
        let slogan = format!("Boats & <b>tides</b> {m}");
        let mail = format!("harbour-{m}@example.com");
        saved(
            &owner
                .save(&[
                    ("site_name", &name),
                    ("site_slogan", &slogan),
                    ("site_mail", &mail),
                    ("front_page", &front),
                    ("llms_txt", &format!("# Harbour {m}\r\n> Boats\r\n")),
                ])
                .await,
        );
        assert_eq!(
            a.own().await,
            BTreeMap::from([
                (
                    "llms_txt".to_string(),
                    json!(format!("# Harbour {m}\n> Boats\n"))
                ),
                ("site_front_page".to_string(), json!(front)),
                ("site_mail".to_string(), json!(mail)),
                ("site_name".to_string(), json!(name)),
                ("site_slogan".to_string(), json!(slogan)),
            ])
        );

        // Shown at once, and escaped.
        let home = visitor.page("/").await;
        assert!(home.contains(&format!("Front of A {m}")), "{home}");
        assert!(home.contains(&name), "{home}");
        assert!(!home.contains("<b>tides</b>"), "the slogan is escaped");
        assert!(home.contains("&lt;b&gt;tides"), "{home}");
        assert_eq!(
            visitor.page("/llms.txt").await,
            format!("# Harbour {m}\n> Boats\n")
        );
        let headers = a.mail(&worker).await;
        assert!(
            headers.lines().any(|l| l == format!("Reply-To: {mail}")),
            "{headers}"
        );
        assert!(headers.contains(&name), "{headers}");
        let again = owner.page(PATH).await;
        assert_eq!(input_value(&again, "site_name"), name);
        assert_eq!(input_value(&again, "site_slogan"), slogan);
        assert_eq!(input_value(&again, "site_mail"), mail);
        assert_eq!(input_value(&again, "front_page"), front);

        // Nobody else.
        assert_eq!(held_elsewhere(app, a.tenant, &m).await, []);
        assert_eq!(b.own().await, BTreeMap::new());
        assert!(!on_b.page("/").await.contains(&m));
        assert_eq!(on_b.get("/llms.txt").await.status, StatusCode::NOT_FOUND);
        assert!(!b.mail(&b.mail_worker()).await.contains(&m));

        // Recorded once, by key.
        let events: Vec<Value> = sqlx::query_scalar(
            "SELECT details FROM security_audit_log \
             WHERE kind = 'site.settings_changed' AND actor_id = $1",
        )
        .bind(a.owner)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        let keys: BTreeSet<&str> = events[0]["keys"]
            .as_array()
            .expect("the changed keys")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(keys, BTreeSet::from(KEYS));
        assert!(!events[0].to_string().contains(&m), "names, not values");

        // A save that changes nothing writes and records nothing.
        saved(&owner.save(&[]).await);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM security_audit_log \
             WHERE kind = 'site.settings_changed' AND actor_id = $1",
        )
        .bind(a.owner)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(count, 1);
    });
}

/// A front page that exists only on B or only on the network is refused on A,
/// by the screen beside the field and by the tool; one that exists only on A
/// is accepted.
#[test]
fn a_front_page_must_exist_on_the_site_itself() {
    run_test(async {
        let a = seed_site(fixture(), "bg146fa").await;
        let b = seed_site(fixture(), "bg146fb").await;
        let app = a.app();
        let m = suffix();
        let network_author = common::username("bg146net");
        app.create_test_admin(
            &network_author,
            PASSWORD,
            &format!("{network_author}@{BASE_DOMAIN}"),
        )
        .await;
        let author = User::find_by_name(&app.db, &network_author)
            .await
            .unwrap()
            .expect("the network account")
            .id;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(author)
                .execute(&db)
                .await;
        });
        let on_a = item_on(app, a.tenant, &format!("Only A {m}"), a.owner).await;
        let on_b = item_on(app, b.tenant, &format!("Only B {m}"), b.owner).await;
        let on_network =
            item_on(app, DEFAULT_TENANT_ID, &format!("Only network {m}"), author).await;
        // Each does exist, on its own host.
        for (host, path) in [
            (a.host.as_str(), &on_a),
            (b.host.as_str(), &on_b),
            (NETWORK_HOST, &on_network),
        ] {
            Browser::anonymous(app, host).page(path).await;
        }

        let owner = Browser::sign_in(app, &a.host, "owner").await;
        let missing = format!("/no-such-page-{m}");
        for path in [
            &on_b,
            &on_network,
            &missing,
            &"https://example.com/".to_string(),
        ] {
            let answer = owner
                .save(&[("front_page", path), ("site_name", &format!("Named {m}"))])
                .await;
            assert_ne!(answer.status, StatusCode::SEE_OTHER, "{path} was accepted");
            assert!(!error_at(&answer.body, "front_page").is_empty());
            assert_eq!(
                input_value(&answer.body, "site_name"),
                format!("Named {m}"),
                "what was typed is still there"
            );
            let refused = a
                .tool(a.owner, SAVE_TOOL, json!({ "front_page": path }))
                .await;
            assert!(
                matches!(&refused, Err(ToolError::InvalidInput { pointer, .. }) if pointer == "/front_page"),
                "{path}: {refused:?}"
            );
        }
        assert_eq!(a.own().await, BTreeMap::new(), "a refusal stores nothing");

        saved(&owner.save(&[("front_page", &on_a)]).await);
        assert_eq!(
            a.own().await,
            BTreeMap::from([("site_front_page".to_string(), json!(on_a))])
        );
        // Emptied again, the site has its stock front page back.
        saved(&owner.save(&[("front_page", "")]).await);
        assert_eq!(a.own().await, BTreeMap::new());
        assert!(
            !Browser::anonymous(app, &a.host)
                .page("/")
                .await
                .contains(&format!("Only A {m}"))
        );
    });
}

/// A value inherited from the network is shown as inherited, stays unstored
/// when the owner leaves it alone (also when the network's changed while the
/// form was open), and follows the network's next change.
#[test]
fn an_inherited_value_left_alone_follows_the_network() {
    run_test(async {
        let (_db, fixture) = own_install().await;
        let app = &fixture.app;
        for (key, value) in [
            ("site_name", "Network One"),
            ("site_slogan", "The network's slogan"),
            ("site_mail", "network-one@example.com"),
        ] {
            SiteConfig::set(&app.db, key, json!(value)).await.unwrap();
        }
        let a = seed_site(&fixture, "bg146inherit").await;
        let owner = Browser::sign_in(app, &a.host, "owner").await;
        let worker = a.mail_worker();

        let html = owner.page(PATH).await;
        assert_eq!(input_value(&html, "site_name"), "Network One");
        assert_eq!(input_value(&html, "site_mail"), "network-one@example.com");
        assert_eq!(
            html.matches("Inherited from the network").count(),
            3,
            "{html}"
        );
        assert!(
            a.mail(&worker)
                .await
                .contains("Reply-To: network-one@example.com")
        );

        saved(&owner.save(&[("site_slogan", "A slogan of our own")]).await);
        assert_eq!(
            a.own().await,
            BTreeMap::from([("site_slogan".to_string(), json!("A slogan of our own"))])
        );
        let html = owner.page(PATH).await;
        assert_eq!(html.matches("Inherited from the network").count(), 2);

        // The network changes while the owner has the form open.
        for (key, value) in [
            ("site_name", "Network Two"),
            ("site_mail", "network-two@example.com"),
        ] {
            SiteConfig::set(&app.db, key, json!(value)).await.unwrap();
        }
        let body = filled(&html, &[("llms_txt", "# Ours")]);
        saved(&owner.post(PATH, body).await);
        assert_eq!(
            a.own().await.into_keys().collect::<Vec<_>>(),
            ["llms_txt", "site_slogan"]
        );
        let home = Browser::anonymous(app, &a.host).page("/").await;
        assert!(home.contains("Network Two"), "{home}");
        assert!(home.contains("A slogan of our own"));
        assert!(
            a.mail(&worker)
                .await
                .contains("Reply-To: network-two@example.com")
        );

        // A tool call that writes back what it read stores nothing either.
        a.tool(a.owner, SAVE_TOOL, json!({ "site_name": "Network Two" }))
            .await
            .expect("saved");
        assert_eq!(a.own().await.len(), 2);

        // An address of its own, then none again: the network's is back.
        saved(&owner.save(&[("site_mail", "ours@example.com")]).await);
        assert!(a.mail(&worker).await.contains("Reply-To: ours@example.com"));
        saved(&owner.save(&[("site_mail", "")]).await);
        assert!(
            a.mail(&worker)
                .await
                .contains("Reply-To: network-two@example.com")
        );
        assert_eq!(a.own().await.len(), 2);
    });
}

/// The network's own fields posted to a site's form, and fields naming
/// another site, change nothing anywhere; the test email and maintenance
/// routes are not found there; and the network's form still saves, a front
/// page of the network's included.
#[test]
fn a_sites_form_reaches_no_network_setting_and_no_other_site() {
    run_test(async {
        let (_db, fixture) = own_install().await;
        let app = &fixture.app;
        let a = seed_site(&fixture, "bg146extra").await;
        let b = seed_site(&fixture, "bg146other").await;
        let owner = Browser::sign_in(app, &a.host, "owner").await;
        let before = rows_of(app, DEFAULT_TENANT_ID).await;

        let html = owner.page(PATH).await;
        let network_fields = [
            ("user_registration", "open"),
            ("registration_mode", "open"),
            ("account_deletion_audit_handling", "erase"),
            ("notify_admin_on_register", "1"),
            ("update_check", "1"),
            ("count_content_views", "1"),
            ("items_per_page", "3"),
            ("robots_txt_custom", "Disallow: /everything"),
            ("maintenance_mode", "1"),
            ("maintenance_message", "Closed"),
            ("smtp_host", "mail.example.com"),
            ("cookie_secure", "never"),
        ];
        for (name, _) in &network_fields {
            assert!(
                !html.contains(&format!("name=\"{name}\"")),
                "{name} is shown"
            );
        }
        let mut body = filled(&html, &[("site_name", "Only this one")]);
        let naming_b = [
            ("site", b.machine.clone()),
            ("tenant", b.tenant.to_string()),
            ("tenant_id", b.tenant.to_string()),
        ];
        for (name, value) in network_fields
            .iter()
            .map(|(n, v)| (*n, v.to_string()))
            .chain(naming_b)
        {
            body.push_str(&format!("&{name}={}", enc(&value)));
        }
        saved(&owner.post(PATH, body).await);
        let given = json!([
            "main_menu",
            "footer_menu",
            "social_menu",
            "legal_menu",
            "utility_menu",
            "account_menu"
        ]);
        assert_eq!(
            rows_of(app, a.tenant).await,
            BTreeMap::from([
                ("site_name".to_string(), json!("Only this one")),
                ("theme_tiles_placed".to_string(), given.clone()),
            ])
        );
        // What every site is made with: the tiles of the standard menus.
        assert_eq!(
            rows_of(app, b.tenant).await,
            BTreeMap::from([("theme_tiles_placed".to_string(), given)])
        );
        assert_eq!(rows_of(app, DEFAULT_TENANT_ID).await, before);
        // The tool has no such input at all.
        for extra in ["tenant_id", "site", "user_registration", "items_per_page"] {
            let refused = a
                .tool(
                    a.owner,
                    SAVE_TOOL,
                    json!({ "site_name": "X", extra: "open" }),
                )
                .await;
            assert!(
                matches!(refused, Err(ToolError::InvalidInput { .. })),
                "{extra}: {refused:?}"
            );
        }

        for path in [
            "/admin/config/site/test-email",
            "/admin/config/site/maintenance",
        ] {
            let token = form_fields(&owner.page(PATH).await, FORM);
            let answer = owner
                .post(path, format!("{token}&maintenance_mode=1"))
                .await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(rows_of(app, DEFAULT_TENANT_ID).await, before);

        // The network's own form, on the network's host.
        app.create_test_admin("bg146keeper", PASSWORD, "keeper@example.com")
            .await;
        let keeper = Browser::sign_in(app, NETWORK_HOST, "bg146keeper").await;
        let author = User::find_by_name(&app.db, "bg146keeper")
            .await
            .unwrap()
            .unwrap()
            .id;
        let landing = item_on(app, DEFAULT_TENANT_ID, "The network's landing", author).await;
        let html = keeper.page(PATH).await;
        for name in ["registration_mode", "items_per_page", "maintenance_mode"] {
            assert!(html.contains(&format!("name=\"{name}\"")), "{name}");
        }
        let post = |front: &str| {
            format!(
                "{}&site_name=The+network&site_mail=net%40example.com&registration_mode=admin_only\
                 &front_page={}",
                form_fields(&html, "site_settings_form"),
                enc(front)
            )
        };
        saved(&keeper.post(PATH, post(&landing)).await);
        assert_eq!(
            rows_of(app, DEFAULT_TENANT_ID).await.get("site_front_page"),
            Some(&json!(landing))
        );
        assert_eq!(a.own().await.len(), 1);
    });
}

/// An author, a moderator, a signed out visitor and the owner of another
/// site are refused the page and both tools; the tools answer on no host but
/// a site's own.
#[test]
fn only_a_holder_of_the_permission_reaches_the_settings() {
    run_test(async {
        let a = seed_site(fixture(), "bg146deny").await;
        let b = seed_site(fixture(), "bg146else").await;
        let app = a.app();
        let author = a.person("author", site_roles::AUTHOR).await;
        let moderator = a.person("moderator", site_roles::MODERATOR).await;

        for name in ["author", "moderator"] {
            let person = Browser::sign_in(app, &a.host, name).await;
            assert_eq!(
                person.get(PATH).await.status,
                StatusCode::FORBIDDEN,
                "{name}"
            );
            let posted = person.post(PATH, "site_name=Mine".to_string()).await;
            assert_eq!(posted.status, StatusCode::FORBIDDEN, "{name}");
        }
        let visitor = Browser::anonymous(app, &a.host);
        for answer in [
            visitor.get(PATH).await,
            visitor.post(PATH, "site_name=Mine".to_string()).await,
        ] {
            assert!(
                answer.status.is_redirection() || answer.status.is_client_error(),
                "{}",
                answer.status
            );
            assert!(!answer.body.contains("name=\"site_name\""));
        }
        for (who, principal) in [
            ("author", Principal::session(author)),
            ("moderator", Principal::session(moderator)),
            ("a visitor", Principal::anonymous()),
            ("B's owner", Principal::session(b.owner)),
        ] {
            for (tool, input) in [
                (GET_TOOL, json!({})),
                (SAVE_TOOL, json!({ "site_name": "Mine" })),
            ] {
                let answer = call(
                    app,
                    scope_of(a.tenant),
                    &principal,
                    Channel::Form,
                    tool,
                    input,
                )
                .await;
                assert!(
                    matches!(
                        answer,
                        Err(ToolError::Forbidden { .. } | ToolError::Unauthenticated)
                    ),
                    "{who} {tool}: {answer:?}"
                );
            }
        }
        assert_eq!(a.own().await, BTreeMap::new());

        // The network's administrator holds every permission, and there is
        // no site on the network's host for the tools to act on.
        let keeper = common::username("bg146admin");
        app.create_test_admin(&keeper, PASSWORD, &format!("{keeper}@{BASE_DOMAIN}"))
            .await;
        let id = User::find_by_name(&app.db, &keeper)
            .await
            .unwrap()
            .unwrap()
            .id;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM tool_invocation WHERE user_id = $1",
                "DELETE FROM users WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&db).await;
            }
        });
        for (tool, input) in [
            (GET_TOOL, json!({})),
            (SAVE_TOOL, json!({ "site_name": "Mine" })),
        ] {
            let answer = call(
                app,
                scope_of(DEFAULT_TENANT_ID),
                &Principal::session(id),
                Channel::Form,
                tool,
                input,
            )
            .await;
            assert!(
                matches!(answer, Err(ToolError::Conflict { .. })),
                "{tool}: {answer:?}"
            );
        }
    });
}

/// The same change through the screen on one site and the tool on another
/// stores the same rows, and the reading tool says what is stored and what
/// is inherited.
#[test]
fn the_tool_and_the_screen_store_the_same_settings() {
    run_test(async {
        let a = seed_site(fixture(), "bg146screen").await;
        let b = seed_site(fixture(), "bg146tool").await;
        let owner = Browser::sign_in(a.app(), &a.host, "owner").await;
        let change = [
            ("site_name", "  Same name "),
            ("site_slogan", " Same slogan "),
            ("site_mail", " same@example.com "),
            ("front_page", " /user/login "),
            ("llms_txt", "# Same\r\n\r\n\r\n"),
        ];
        saved(&owner.save(&change).await);
        let input: serde_json::Map<String, Value> = change
            .iter()
            .map(|(name, value)| (name.to_string(), json!(value)))
            .collect();
        let output = b
            .tool(b.owner, SAVE_TOOL, Value::Object(input))
            .await
            .expect("the tool saves");
        assert_eq!(output["changed"].as_array().map(Vec::len), Some(5));
        assert_eq!(a.own().await.len(), 5);
        assert_eq!(a.own().await, b.own().await);

        let read = b.tool(b.owner, GET_TOOL, json!({})).await.expect("read");
        assert_eq!(read["site_name"]["value"], "Same name");
        assert_eq!(read["site_name"]["inherited"], false);
        assert_eq!(read["front_page"], "/user/login");
        // null gives a setting back to the network.
        b.tool(
            b.owner,
            SAVE_TOOL,
            json!({ "site_name": null, "llms_txt": null }),
        )
        .await
        .expect("saved");
        let read = b.tool(b.owner, GET_TOOL, json!({})).await.expect("read");
        assert_eq!(read["site_name"]["inherited"], true);
        assert_eq!(b.own().await.len(), 3);
    });
}

/// Over MCP an owner's agent is offered both tools, reads at once, and its
/// save waits as a proposal that names the change.
#[test]
fn an_owners_agent_reads_and_proposes_over_mcp() {
    run_test(async {
        let a = seed_site(fixture(), "bg146mcp").await;
        let app = a.app();
        let (token, _) = ApiToken::create(&app.db, a.owner, "agent", &TokenGrant::full())
            .await
            .expect("mint a token");
        let agent = Principal::api_token(a.owner, token.id);
        let on_a = scope_of(a.tenant);
        let offered = tenant_scope::scope(on_a, tools::catalog(&app.state, &agent))
            .await
            .expect("the catalog");
        let offered = serde_json::to_value(&offered).unwrap().to_string();
        for tool in [GET_TOOL, SAVE_TOOL] {
            assert!(offered.contains(&format!("\"{tool}\"")), "{tool}");
        }
        let read = call(app, on_a, &agent, Channel::Mcp, GET_TOOL, json!({})).await;
        assert!(matches!(read, Ok(Invoked::Output(_))), "{read:?}");
        let input = json!({ "site_name": "Agent's name" });
        match call(app, on_a, &agent, Channel::Mcp, SAVE_TOOL, input).await {
            Ok(Invoked::Proposal(receipt)) => {
                let receipt = serde_json::to_value(&receipt).unwrap().to_string();
                assert!(receipt.contains("site name"), "{receipt}");
            }
            other => panic!("not a proposal: {other:?}"),
        }
        assert_eq!(a.own().await, BTreeMap::new());
        // One that could never be applied is refused at once.
        let input = json!({ "site_mail": "not-an-address" });
        let refused = call(app, on_a, &agent, Channel::Mcp, SAVE_TOOL, input).await;
        assert!(
            matches!(refused, Err(ToolError::InvalidInput { .. })),
            "{refused:?}"
        );
    });
}

/// `env:` and `literal:` are plain text in a site's value, and the values
/// that reach a mail header refuse control characters.
#[test]
fn a_value_is_plain_text_and_carries_no_control_character() {
    run_test(async {
        let a = seed_site(fixture(), "bg146text").await;
        let app = a.app();
        let owner = Browser::sign_in(app, &a.host, "owner").await;
        saved(
            &owner
                .save(&[
                    ("site_name", "env:PATH"),
                    ("site_slogan", "literal:env:HOME"),
                    ("llms_txt", "env:DATABASE_URL"),
                ])
                .await,
        );
        let html = owner.page(PATH).await;
        assert_eq!(input_value(&html, "site_name"), "env:PATH");
        assert_eq!(input_value(&html, "site_slogan"), "literal:env:HOME");
        let visitor = Browser::anonymous(app, &a.host);
        let home = visitor.page("/").await;
        assert!(home.contains("env:PATH"), "{home}");
        assert!(home.contains("literal:env:HOME"), "{home}");
        assert_eq!(visitor.page("/llms.txt").await, "env:DATABASE_URL\n");

        let before = a.own().await;
        for (field, value) in [
            ("site_name", "Name\r\nBcc: all@example.com"),
            ("site_name", "Name\u{7}"),
            ("site_name", "   "),
            ("site_slogan", "Slogan\nBcc: all@example.com"),
            ("site_mail", "a@example.com\r\nBcc: all@example.com"),
            ("site_mail", "not-an-address"),
            ("site_mail", "two@example.com, three@example.com"),
        ] {
            let answer = owner.save(&[(field, value)]).await;
            assert_ne!(answer.status, StatusCode::SEE_OTHER, "{field} {value:?}");
            assert!(!error_at(&answer.body, field).is_empty());
            let refused = a.tool(a.owner, SAVE_TOOL, json!({ field: value })).await;
            assert!(
                matches!(&refused, Err(ToolError::InvalidInput { pointer, .. })
                    if *pointer == format!("/{field}")),
                "{field} {value:?}: {refused:?}"
            );
        }
        assert_eq!(a.own().await, before);
    });
}

/// `config export --site` carries the email address, and importing it into
/// another site stores it there and nowhere else.
#[test]
fn an_email_address_is_exported_and_imported() {
    run_test(async {
        let a = seed_site(fixture(), "bg146export").await;
        let b = seed_site(fixture(), "bg146import").await;
        let app = a.app();
        let m = suffix();
        let mail = format!("round-{m}@example.com");
        a.tool(a.owner, SAVE_TOOL, json!({ "site_mail": mail }))
            .await
            .expect("saved");
        let dir = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(app.db.clone());
        tenant_scope::scope(
            tenant_scope::of_site(&app.db, &a.machine).await.unwrap(),
            config_yaml::export_config(&storage, &app.db, dir.path(), false),
        )
        .await
        .expect("export");
        let file = dir.path().join("variable.site_mail.yml");
        assert!(file.exists(), "the export holds the address");
        // The address alone, so nothing else of A's collides with B's.
        let alone = tempfile::tempdir().unwrap();
        std::fs::copy(&file, alone.path().join("variable.site_mail.yml")).unwrap();
        let result = tenant_scope::scope(
            tenant_scope::of_site(&app.db, &b.machine).await.unwrap(),
            config_yaml::import_config(&storage, &app.db, alone.path(), false),
        )
        .await
        .expect("import");
        assert!(result.warnings.is_empty(), "{result:?}");
        assert_eq!(
            b.own().await,
            BTreeMap::from([("site_mail".to_string(), json!(mail))])
        );
        let mut holders: Vec<Uuid> = held_elsewhere(app, Uuid::nil(), &m)
            .await
            .into_iter()
            .map(|(tenant, _)| tenant)
            .collect();
        holders.sort();
        let mut expected = vec![a.tenant, b.tenant];
        expected.sort();
        assert_eq!(holders, expected);
    });
}

/// The migration gives the permission to the `owner` role of every site there
/// is, and to no other role: not a site's other roles, not a network role
/// called owner.
#[test]
fn the_migration_reaches_every_sites_owner_and_nobody_else() {
    run_test(async {
        let app = &fixture().app;
        let dir = common::project_root().join("crates/kernel/migrations");
        let file = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().ends_with(MIGRATION))
            .expect("the migration exists");
        let sql = std::fs::read_to_string(file).unwrap();
        // On one transaction, rolled back.
        let mut tx = app.db.begin().await.expect("begin");
        let mut expected = BTreeSet::new();
        let mut made = Vec::new();
        let sites = [Uuid::now_v7(), Uuid::now_v7()];
        for site in sites {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(site)
                .bind(format!("bg146-upgrade-{}", site.simple()))
                .execute(&mut *tx)
                .await
                .expect("a site made before the upgrade");
        }
        for (tenant, local) in [
            (sites[0], "owner"),
            (sites[0], "author"),
            (sites[0], "moderator"),
            (sites[0], "co_owner"),
            (sites[1], "owner"),
            (DEFAULT_TENANT_ID, "owner"),
        ] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO roles (id, name, tenant_id, local_name) VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(format!("bg146-{local}-{}", id.simple()))
            .bind(tenant)
            .bind(local)
            .execute(&mut *tx)
            .await
            .expect("a role");
            made.push(id);
            if tenant != DEFAULT_TENANT_ID && local == "owner" {
                expected.insert(id);
            }
        }
        // Inside this transaction `roles` is a temporary table of these roles
        // alone, so the migration neither touches nor races the roles of
        // other tests' sites.
        sqlx::query(
            "CREATE TEMPORARY TABLE roles ON COMMIT DROP AS \
             SELECT * FROM public.roles WHERE id = ANY($1)",
        )
        .bind(&made)
        .execute(&mut *tx)
        .await
        .expect("shadow the roles with this test's own");
        for _ in 0..2 {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
                .execute(&mut *tx)
                .await
                .expect("run the migration");
        }
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT role_id FROM role_permissions WHERE permission = $1 AND role_id = ANY($2)",
        )
        .bind(PERMISSION)
        .bind(&made)
        .fetch_all(&mut *tx)
        .await
        .expect("read the grants");
        tx.rollback().await.expect("roll back");
        assert_eq!(held.into_iter().collect::<BTreeSet<_>>(), expected);

        // A new site's roles are seeded the same way.
        let a = seed_site(fixture(), "bg146seed").await;
        let holders: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name FROM roles r \
             JOIN role_permissions p ON p.role_id = r.id \
             WHERE r.tenant_id = $1 AND p.permission = $2",
        )
        .bind(a.tenant)
        .bind(PERMISSION)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(holders, ["owner"]);
    });
}

/// The owner finds the page in the menu and in admin search, which offers
/// the fields of the site's form and none of the network's; an author finds
/// neither.
#[test]
fn the_menu_and_the_search_lead_an_owner_to_the_page() {
    run_test(async {
        let a = seed_site(fixture(), "bg146nav").await;
        let app = a.app();
        a.person("author", site_roles::AUTHOR).await;
        let owner = Browser::sign_in(app, &a.host, "owner").await;
        let link = format!("href=\"{PATH}\"");
        let home = owner.page("/admin").await;
        assert!(home.contains(&link) && home.contains("Site settings"));
        let found = unescape(&owner.page("/admin/search?q=site+settings").await);
        assert!(found.contains(&link), "{found}");
        let found = unescape(&owner.page("/admin/search?q=slogan").await);
        assert!(found.contains(&format!("{PATH}#site_slogan")), "{found}");
        for (query, anchor) in [
            ("items+per+page", "items_per_page"),
            ("registration", "registration_mode"),
        ] {
            let found = unescape(&owner.page(&format!("/admin/search?q={query}")).await);
            assert!(!found.contains(&format!("{PATH}#{anchor}")), "{query}");
        }
        // Each field the search links to is on the page.
        let form = owner.page(PATH).await;
        for anchor in [
            "site_name",
            "site_slogan",
            "site_mail",
            "front_page",
            "llms_txt",
        ] {
            assert!(form.contains(&format!("id=\"{anchor}\"")), "{anchor}");
        }
        assert!(form.contains("not the From address"), "{form}");

        let author = Browser::sign_in(app, &a.host, "author").await;
        for path in ["/", "/admin", "/admin/search?q=site+settings"] {
            assert!(
                !unescape(&author.get(path).await.body).contains(&link),
                "{path}"
            );
        }
    });
}
