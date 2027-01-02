#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Each site links its own privacy notice (B479p3a).
//!
//! A site's owner sets `privacy_notice`, a path on the site or an `https`
//! address, and `privacy_notice_version`, a label. With a notice set, the
//! footer of every page links it in every theme, and so do the registration
//! and comment forms; with none, every page is what it was. No site ever
//! shows another's, the main site's included.
//!
//! Two `host` mode installs on scratch databases of this file's own: one the
//! tests share, where registration is open and which has no notice on the
//! network's host, and one for the test that gives the network its own.
//!
//! Requires Postgres + Redis.

mod common;

use std::collections::BTreeMap;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, CreateUser, SiteConfig, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.b479p3a.invalid";
const BASE_DOMAIN: &str = "b479p3a.invalid";
const PASSWORD: &str = "test-password-123";

const PATH: &str = "/admin/config/site";
const OWN_FORM: &str = "site_own_settings_form";
const NETWORK_FORM: &str = "site_settings_form";
const GET_TOOL: &str = "site_settings_get";
const SAVE_TOOL: &str = "site_settings_save";

const NOTICE: &str = "privacy_notice";
const LABEL: &str = "privacy_notice_version";
const CHANGED: &str = "privacy_notice_changed";

const FOOTER_TEXT: &str = "Privacy notice";
const FORM_TEXT: &str = "How this site uses your data: privacy notice";

/// An address of somebody else's, for the tests that need no page.
const ELSEWHERE: &str = "https://example.com/privacy?lang=en&v=2#rights";

/// A `host` mode app on a scratch database dropped when the process exits.
async fn install(label: &str) -> TestApp {
    let db = common::migrated_db::migrated_scratch_db(label).await;
    let url = db.url();
    db.drop_at_exit();
    let root = common::project_root();
    TestApp::with_config(move |config| {
        config.database_url = url;
        config.database_max_connections = 8;
        config.templates_dirs = vec![root.join("templates")];
        config.themes_dirs = vec![root.join("themes")];
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some(NETWORK_HOST.to_string());
        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
        config.runtime.page_cache.ttl_secs = 300;
        config.runtime.edge_cache.max_age = 60;
        config.runtime.edge_cache.s_maxage = 600;
        config.site_url = format!("https://{NETWORK_HOST}");
        config.runtime.site_url = format!("https://{NETWORK_HOST}");
    })
    .await
}

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The install the tests share: registration open, no notice on the network.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let app = install("b479p3a_app").await;
                SiteConfig::set(&app.db, "user_registration", json!("open"))
                    .await
                    .expect("open registration");
                app.ensure_plugin_enabled("trovato_comments").await;
                app
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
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
// Sites and their content
// ---------------------------------------------------------------------------

struct Site<'a> {
    app: &'a TestApp,
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// A site whose account `owner` has [`PASSWORD`]. Its database is this
/// file's own, so nothing has to remove it.
async fn seed_site<'a>(app: &'a TestApp, label: &str) -> Site<'a> {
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
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        app,
        host: created.primary_domain.expect("a primary domain"),
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

impl Site<'_> {
    /// Store `value` under `key` as no form would: unchecked.
    async fn set(&self, key: &str, value: &str) {
        SiteConfig::set_for_tenant(&self.app.db, key, json!(value), self.tenant)
            .await
            .expect("store the setting");
    }

    async fn use_theme(&self, theme: &str) {
        self.set("theme_default", theme).await;
        trovato_kernel::theme::registry::load_active(&self.app.db, self.app.state.theme()).await;
    }

    /// The notice settings this site holds of its own.
    async fn own(&self) -> BTreeMap<String, Value> {
        own_of(self.app, self.tenant).await
    }

    async fn tool(&self, user: Uuid, name: &str, input: Value) -> Result<Value, ToolError> {
        tenant_scope::scope(
            scope_of(self.tenant),
            tools::invoke(
                &self.app.state,
                &Principal::session(user),
                Channel::Form,
                name,
                input,
                Mode::Execute,
            ),
        )
        .await
        .map(Invoked::into_value)
    }

    /// A published page of this site, which takes comments.
    async fn page(&self, title: &str) -> Uuid {
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        tenant_scope::scope(
            scope_of(self.tenant),
            self.app.state.items().create(
                CreateItem {
                    item_type: "page".to_string(),
                    title: title.to_string(),
                    author_id: self.owner,
                    status: Some(1),
                    promote: Some(1),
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
        .expect("create the page")
        .id
    }

    fn visitor(&self) -> Browser<'_> {
        Browser {
            app: self.app,
            host: self.host.clone(),
            cookies: String::new(),
        }
    }

    async fn signed_in(&self, name: &str) -> Browser<'_> {
        let mut browser = self.visitor();
        browser.sign_in(name).await;
        browser
    }
}

async fn own_of(app: &TestApp, tenant: Uuid) -> BTreeMap<String, Value> {
    sqlx::query_as::<_, (String, Value)>(
        "SELECT key, value FROM site_config \
         WHERE tenant_id = $1 AND starts_with(key, 'privacy_notice')",
    )
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .expect("read the settings")
    .into_iter()
    .collect()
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
    cookies: String,
    /// `x-trovato-page-cache`.
    cache: String,
    body: String,
}

impl Browser<'_> {
    async fn sign_in(&mut self, name: &str) {
        let answer = self
            .send(
                Request::post("/user/login/json").header("content-type", "application/json"),
                json!({ "username": name, "password": PASSWORD }).to_string(),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK, "sign {name} in");
        self.cookies = answer.cookies;
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        let response = self
            .app
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("accept", "text/html")
                    .header("x-forwarded-for", common::test_ip_for(&self.host))
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let status = response.status();
        let cookies = extract_cookies(&response);
        let cache = response
            .headers()
            .get("x-trovato-page-cache")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .expect("read body");
        Answer {
            status,
            cookies,
            cache,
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

    /// Open the settings page and post its form `form_id` with `changes` and
    /// whatever else that form needs.
    async fn save(&self, form_id: &str, changes: &[(&str, &str)]) -> Answer {
        let html = self.page(PATH).await;
        let mut body = form_fields(&html, form_id);
        for (name, value) in changes {
            body.push_str(&format!("&{name}={}", enc(value)));
        }
        self.post(PATH, body).await
    }
}

fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

fn unescape(html: &str) -> String {
    html.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&")
}

/// Where the footer's link goes, `None` for no link. One link at most, in
/// the page's own `<footer>` and after what the theme's footer block wrote.
fn footer_link(html: &str) -> Option<String> {
    let links = html.matches("<p class=\"privacy-notice\">").count();
    assert!(links < 2, "{links} links: {html}");
    let at = html.find("<p class=\"privacy-notice\">")?;
    let footer = html.find("<footer class=\"footer\">").expect("a footer");
    let end = html.rfind("</footer>").expect("the footer's end");
    assert!(footer < at && at < end, "not in the footer: {html}");
    let (href, text) = link_in(&html[at..end]);
    assert_eq!(text, FOOTER_TEXT);
    Some(href)
}

/// Where the line on the form `form_id` goes, which stands above its submit
/// button; `None` for no line.
fn form_link(html: &str, form_id: &str) -> Option<String> {
    let form = common::form_in(html, form_id).unwrap_or_else(|| panic!("no {form_id}: {html}"));
    let at = form.find("<p class=\"form-privacy\">")?;
    let button = form.find("type=\"submit\"").expect("a submit button");
    assert!(at < button, "the line is below the button: {form}");
    assert!(
        !form.contains("type=\"checkbox\""),
        "a notice is read, not agreed to: {form}"
    );
    let (href, text) = link_in(&form[at..]);
    assert_eq!(text, FORM_TEXT);
    Some(href)
}

/// The address and the words of the first link of `html`.
fn link_in(html: &str) -> (String, String) {
    let (_, rest) = html.split_once("<a href=\"").expect("a link");
    let (href, rest) = rest.split_once("\">").expect("the link's end");
    let (text, _) = rest.split_once("</a>").expect("the link's words");
    (unescape(href), unescape(text))
}

/// The message beside the field `name`, which must be marked as wrong.
fn error_at<'h>(html: &'h str, name: &str) -> &'h str {
    let at = html
        .find(&format!("id=\"{name}-error\""))
        .unwrap_or_else(|| panic!("no error at {name}: {html}"));
    let rest = &html[at..];
    &rest[..rest.find("</p>").unwrap()]
}

/// `html` without what differs between two draws of one page: every long run
/// of letters and digits, which the tokens and build ids are.
fn without_tokens(html: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    for c in html.chars().chain(['\n']) {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            run.push(c);
            continue;
        }
        if run.len() < 32 {
            out.push_str(&run);
        }
        run.clear();
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// The front page, an item with its comment form, the registration page and
/// an error page of a site with nothing set are byte for byte what `base.html`
/// without the link's lines draws, and what the same pages are with a notice
/// set once its link and lines are taken out.
#[test]
fn a_site_with_no_notice_looks_as_it_did() {
    run_test(async {
        // A wrapper that never reads the setting, against the one that does.
        let theme = app().state.theme();
        let source =
            std::fs::read_to_string(common::project_root().join("templates/base.html")).unwrap();
        let open = "\n        {%- if privacy_notice_href is defined %}";
        let (before, rest) = source
            .split_once(open)
            .expect("base.html reads the setting");
        let (_, after) = rest.split_once("{%- endif %}").expect("its end");
        let mut never_reads = theme.tera().clone();
        never_reads
            .add_raw_template("base.html", &format!("{before}{after}"))
            .expect("the template without the link");
        let mut context = tera::Context::new();
        context.insert("site_name", "A site");
        context.insert("content", "<p>Words</p>");
        context.insert("maintenance_message", "Back soon");
        for template in ["page.html", "maintenance.html"] {
            assert_eq!(
                theme.tera().render(template, &context).unwrap(),
                never_reads.render(template, &context).unwrap(),
                "{template}"
            );
        }

        // The pages themselves.
        let a = seed_site(app(), "plain").await;
        let item = a.page("A page with comments").await;
        let owner = a.signed_in("owner").await;
        let visitor = a.visitor();
        let item_path = format!("/item/{item}");
        let reply = format!("/comment/reply/{item}");
        let pages = [
            (&visitor, "/"),
            (&visitor, item_path.as_str()),
            (&visitor, "/user/register"),
            (&visitor, "/no-such-page"),
            (&owner, item_path.as_str()),
            (&owner, reply.as_str()),
        ];
        let mut plain = Vec::new();
        for (who, path) in &pages {
            let html = who.get(path).await.body;
            assert!(!html.to_lowercase().contains("privacy"), "{path}: {html}");
            plain.push(without_tokens(&html));
        }
        a.set(NOTICE, ELSEWHERE).await;
        a.set(LABEL, "January 2027").await;
        for ((who, path), plain) in pages.iter().zip(plain) {
            let html = who.get(path).await.body;
            let link = "\n        <p class=\"privacy-notice\">";
            let (before, rest) = html.split_once(link).expect("the footer's link");
            let (_, after) = rest.split_once("</p>").unwrap();
            let mut html = format!("{before}{after}");
            if let Some(line) = html.find("<p class=\"form-privacy\">") {
                let open = html[..line].rfind("<div").unwrap();
                let end = line + html[line..].find("</div>").unwrap() + "</div>".len();
                let end = end + html[end..].find('<').unwrap();
                html.replace_range(open..end, "");
            }
            assert_eq!(without_tokens(&html), plain, "{path}");
        }
    });
}

/// With a notice on A, its link is in the footer of A's public, search,
/// error and account pages, in the stock theme and in two that write their
/// own footer; B and the network's host show none.
#[test]
fn every_page_of_a_site_links_its_notice_in_every_theme() {
    run_test(async {
        let a = seed_site(app(), "themed").await;
        let b = seed_site(app(), "themeless").await;
        let item = a.page("Something to read").await;
        a.set(NOTICE, ELSEWHERE).await;
        // A theme made for one site is offered to it by name.
        let extra = trovato_kernel::theme::choice::THEMES_EXTRA_KEY;
        SiteConfig::set_for_tenant(&app().db, extra, json!(["trovato_rs"]), a.tenant)
            .await
            .expect("offer the theme");
        let visitor = a.visitor();
        let owner = a.signed_in("owner").await;
        for theme in ["stock", "locanda", "trovato_rs"] {
            if theme != "stock" {
                a.use_theme(theme).await;
                let home = visitor.page("/").await;
                assert!(home.contains(&format!("/{theme}.css")), "{theme}: {home}");
            }
            for (who, path, status) in [
                (&visitor, "/", StatusCode::OK),
                (&visitor, &*format!("/item/{item}"), StatusCode::OK),
                (&visitor, "/search?q=read", StatusCode::OK),
                (&visitor, "/no-such-page", StatusCode::NOT_FOUND),
                (&visitor, "/user/login", StatusCode::OK),
                (&visitor, "/user/register", StatusCode::OK),
                (&owner, "/user/profile", StatusCode::OK),
            ] {
                let answer = who.get(path).await;
                assert_eq!(answer.status, status, "{theme} {path}");
                assert_eq!(
                    footer_link(&answer.body).as_deref(),
                    Some(ELSEWHERE),
                    "{theme} {path}"
                );
            }
        }
        let network = Browser {
            app: app(),
            host: NETWORK_HOST.to_string(),
            cookies: String::new(),
        };
        for elsewhere in [b.visitor(), network] {
            for path in ["/", "/no-such-page", "/user/register"] {
                let html = elsewhere.get(path).await.body;
                assert_eq!(footer_link(&html), None, "{} {path}", elsewhere.host);
                assert!(!html.contains("form-privacy"), "{}", elsewhere.host);
            }
        }
    });
}

/// The registration form, plain and filled in by external login, and both
/// comment forms say where the notice is.
#[test]
fn the_forms_that_collect_personal_data_say_where_the_notice_is() {
    run_test(async {
        let a = seed_site(app(), "forms").await;
        let item = a.page("A page with comments").await;
        a.set(NOTICE, ELSEWHERE).await;

        let html = a.visitor().page("/user/register").await;
        assert_eq!(
            form_link(&html, "user_register").as_deref(),
            Some(ELSEWHERE)
        );

        // Somebody an external provider has just vouched for.
        let started = a.visitor().get("/user/register").await;
        vouched_for(&started.cookies, a.tenant).await;
        let mut vouched = a.visitor();
        vouched.cookies = started.cookies;
        let html = vouched.page("/user/register").await;
        assert!(html.contains("name=\"external_registration\""), "{html}");
        assert_eq!(
            form_link(&html, "user_register").as_deref(),
            Some(ELSEWHERE)
        );

        // A refused registration is shown with the line again.
        let fields = form_fields(&html, "user_register");
        let refused = vouched
            .post("/user/register", format!("{fields}&username=x"))
            .await;
        assert_eq!(
            form_link(&refused.body, "user_register").as_deref(),
            Some(ELSEWHERE)
        );

        let owner = a.signed_in("owner").await;
        for path in [format!("/item/{item}"), format!("/comment/reply/{item}")] {
            let html = owner.page(&path).await;
            assert_eq!(
                form_link(&html, "comment_form").as_deref(),
                Some(ELSEWHERE),
                "{path}"
            );
        }
    });
}

/// Put what external login leaves in the session of `cookies`: an identity
/// with no account on `tenant`, which the registration form is filled in from.
async fn vouched_for(cookies: &str, tenant: Uuid) {
    use tower_sessions::SessionStore;
    let id = cookies
        .split("; ")
        .find_map(|c| c.strip_prefix("id="))
        .expect("a session cookie")
        .parse()
        .expect("a session id");
    let pool = trovato_kernel::session::create_session_pool(&trovato_test_utils::env::redis_url())
        .await
        .expect("the session store");
    let store = tower_sessions_redis_store::RedisStore::new(pool);
    let mut record = store
        .load(&id)
        .await
        .expect("read the session")
        .expect("the session");
    record.data.insert(
        "external_login_pending".to_string(),
        json!({
            "config_hash": [1, 2, 3],
            "identity": {
                "issuer": "https://id.example", "subject": "1", "name": "Jane Doe",
                "email": "jane@example.org", "verified": true, "refresh_ciphertext": null,
            },
            "provider": "oidc_example",
            "tenant": tenant,
            "expected": null,
            "deadline": i64::MAX,
            "destination": "/user",
        }),
    );
    store.save(&record).await.expect("write the session");
}

/// A path on the site is written in the page's language; an address
/// elsewhere, and a path already in a language, as they were typed.
#[test]
fn a_path_follows_the_pages_language() {
    run_test(async {
        let a = seed_site(app(), "languages").await;
        let path = format!("/item/{}", a.page("Our notice").await);
        let visitor = a.visitor();
        a.set(NOTICE, &path).await;
        assert_eq!(footer_link(&visitor.page("/").await), Some(path.clone()));
        let html = visitor.page("/it/user/register").await;
        let italian = format!("/it{path}");
        assert_eq!(footer_link(&html), Some(italian.clone()));
        assert_eq!(form_link(&html, "user_register"), Some(italian.clone()));
        // Where it goes is a page.
        visitor.page(&italian).await;
        for unchanged in [italian.as_str(), ELSEWHERE] {
            a.set(NOTICE, unchanged).await;
            assert_eq!(
                footer_link(&visitor.page("/it/user/register").await).as_deref(),
                Some(unchanged)
            );
        }
    });
}

/// What a notice may not be is refused at its field, on the page and by the
/// tool, and nothing is stored; stored some other way, it is not linked.
#[test]
fn an_address_that_is_no_notice_is_refused() {
    run_test(async {
        let a = seed_site(app(), "refused").await;
        let b = seed_site(app(), "other").await;
        let on_a = format!("/item/{}", a.page("Our notice").await);
        let on_b = format!("/item/{}", b.page("Their notice").await);
        let owner = a.signed_in("owner").await;
        for bad in [
            "http://example.com/privacy",
            "javascript:alert(1)",
            "JavaScript:alert(1)//https://example.com",
            "data:text/html,<script>alert(1)</script>",
            "//example.com/privacy",
            "/\\example.com/privacy",
            "https:example.com",
            "https://",
            "https://somebody@example.com/privacy",
            "https://example.com@evil.example/",
            "https://example.com/a\tb",
            "https://example.com/a\nb",
            "https://example.com/\u{7}",
            "https://example.com/\" onclick=\"alert(1)",
            "https://example.com\\@evil.example/",
            "/no-such-page",
            "/a\u{0}b",
            "privacy",
            on_b.as_str(),
        ] {
            let answer = owner.save(OWN_FORM, &[(NOTICE, bad)]).await;
            assert_eq!(answer.status, StatusCode::OK, "{bad:?} was accepted");
            assert!(!error_at(&answer.body, NOTICE).is_empty());
            let refused = a.tool(a.owner, SAVE_TOOL, json!({ NOTICE: bad })).await;
            assert!(
                matches!(&refused, Err(ToolError::InvalidInput { pointer, .. })
                    if pointer == "/privacy_notice"),
                "{bad:?}: {refused:?}"
            );
        }
        for bad in ["x".repeat(65), "January\u{7}2027".to_string()] {
            let answer = owner.save(OWN_FORM, &[(LABEL, &bad)]).await;
            assert_eq!(answer.status, StatusCode::OK, "{bad:?} was accepted");
            assert!(!error_at(&answer.body, LABEL).is_empty());
            let refused = a.tool(a.owner, SAVE_TOOL, json!({ LABEL: bad })).await;
            assert!(
                matches!(&refused, Err(ToolError::InvalidInput { pointer, .. })
                    if pointer == "/privacy_notice_version"),
                "{bad:?}: {refused:?}"
            );
        }
        assert_eq!(a.own().await, BTreeMap::new(), "a refusal stores nothing");

        // 64 characters, however many bytes, are not too many.
        let label = "é".repeat(64);
        saved(
            &owner
                .save(OWN_FORM, &[(NOTICE, &on_a), (LABEL, &label)])
                .await,
        );
        assert_eq!(a.own().await.get(LABEL), Some(&json!(label)));

        // A config import checks no value.
        for bad in [
            "javascript:alert(1)",
            "//example.com/",
            "http://example.com/",
            "https://example.com@evil.example/",
        ] {
            a.set(NOTICE, bad).await;
            let html = a.visitor().page("/user/register").await;
            assert_eq!(footer_link(&html), None, "{bad}");
            assert!(!html.contains("form-privacy"), "{bad}");
        }
    });
}

/// The first label records no time; another one does, and saving the same one
/// again leaves it; clearing the label clears it. Whoever writes the label.
#[test]
fn the_time_is_kept_when_the_label_changes() {
    run_test(async {
        let a = seed_site(app(), "changed").await;
        let owner = a.signed_in("owner").await;
        // A mark no clock would give, so an unwanted write shows.
        let mark = async || {
            sqlx::query("UPDATE site_config SET value = '1' WHERE tenant_id = $1 AND key = $2")
                .bind(a.tenant)
                .bind(CHANGED)
                .execute(&a.app.db)
                .await
                .expect("mark the time")
                .rows_affected()
        };

        saved(
            &owner
                .save(OWN_FORM, &[(NOTICE, ELSEWHERE), (LABEL, " January 2027 ")])
                .await,
        );
        let first = BTreeMap::from([
            (NOTICE.to_string(), json!(ELSEWHERE)),
            (LABEL.to_string(), json!("January 2027")),
        ]);
        assert_eq!(a.own().await, first);

        saved(&owner.save(OWN_FORM, &[(LABEL, "May 2027")]).await);
        let changed = a.own().await.get(CHANGED).and_then(Value::as_i64);
        assert!(changed.is_some_and(|at| at > 1_700_000_000), "{changed:?}");

        // The same label, and another address: no change of the notice.
        assert_eq!(mark().await, 1);
        for field in [(LABEL, "May 2027"), (NOTICE, "https://example.com/other")] {
            saved(&owner.save(OWN_FORM, &[field]).await);
            assert_eq!(a.own().await.get(CHANGED), Some(&json!(1)), "{field:?}");
        }
        // No form and no tool writes it.
        owner
            .save(OWN_FORM, &[(CHANGED, "2"), (NOTICE, ELSEWHERE)])
            .await;
        assert!(
            a.tool(a.owner, SAVE_TOOL, json!({ CHANGED: 2 }))
                .await
                .is_err()
        );
        assert_eq!(a.own().await.get(CHANGED), Some(&json!(1)));

        // The tool, and a write that is no form's, keep it too.
        a.tool(a.owner, SAVE_TOOL, json!({ LABEL: "June 2027" }))
            .await
            .expect("saved");
        assert_ne!(a.own().await.get(CHANGED), Some(&json!(1)));
        mark().await;
        a.set(LABEL, "July 2027").await;
        assert_ne!(a.own().await.get(CHANGED), Some(&json!(1)));

        // Cleared, the next label is a first one again.
        saved(&owner.save(OWN_FORM, &[(LABEL, "")]).await);
        assert_eq!(
            a.own().await,
            BTreeMap::from([(NOTICE.to_string(), json!(ELSEWHERE))])
        );
        saved(&owner.save(OWN_FORM, &[(LABEL, "January 2027")]).await);
        assert_eq!(a.own().await, first);
    });
}

/// The owner sets the notice on the page or with the tool, to the same
/// effect; a member without the permission does neither.
#[test]
fn the_owner_sets_it_and_a_member_without_the_permission_cannot() {
    run_test(async {
        let a = seed_site(app(), "allowed").await;
        let b = seed_site(app(), "tooled").await;
        let author = tenant_scope::scope(
            scope_of(a.tenant),
            User::create(
                &a.app.db,
                CreateUser {
                    name: "author".to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("author-{}@{BASE_DOMAIN}", a.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create the author")
        .id;
        site_roles::add_member(&a.app.db, &a.machine, "author", &[site_roles::AUTHOR])
            .await
            .expect("give the role");
        let member = a.signed_in("author").await;
        assert_eq!(member.get(PATH).await.status, StatusCode::FORBIDDEN);
        let body = format!("{NOTICE}={}", enc(ELSEWHERE));
        let refused = member.post(PATH, body).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        let refused = a
            .tool(author, SAVE_TOOL, json!({ NOTICE: ELSEWHERE }))
            .await;
        assert!(
            matches!(refused, Err(ToolError::Forbidden { .. })),
            "{refused:?}"
        );
        assert_eq!(a.own().await, BTreeMap::new());

        let owner = a.signed_in("owner").await;
        let html = owner.page(PATH).await;
        assert!(html.contains("This site has no privacy notice."), "{html}");
        saved(
            &owner
                .save(OWN_FORM, &[(NOTICE, ELSEWHERE), (LABEL, "January 2027")])
                .await,
        );
        let html = owner.page(PATH).await;
        assert!(!html.contains("This site has no privacy notice."), "{html}");
        assert_eq!(
            common::input_value_in(&html, NOTICE).map(|v| unescape(&v)),
            Some(ELSEWHERE.to_string())
        );
        let output = b
            .tool(
                b.owner,
                SAVE_TOOL,
                json!({ NOTICE: ELSEWHERE, LABEL: "January 2027" }),
            )
            .await
            .expect("saved");
        assert_eq!(output["changed"], json!([NOTICE, LABEL]));
        assert_eq!(a.own().await, b.own().await);
        let read = b.tool(b.owner, GET_TOOL, json!({})).await.expect("read");
        assert_eq!(read[NOTICE], ELSEWHERE);
        assert_eq!(read[LABEL], "January 2027");

        // null takes it away again.
        b.tool(b.owner, SAVE_TOOL, json!({ NOTICE: null, LABEL: null }))
            .await
            .expect("saved");
        assert_eq!(b.own().await, BTreeMap::new());
        assert_eq!(footer_link(&b.visitor().page("/").await), None);
    });
}

/// A page the page cache holds shows the new link after a save.
#[test]
fn a_cached_page_shows_the_new_link() {
    run_test(async {
        let a = seed_site(app(), "cached").await;
        let path = format!("/it/item/{}", a.page("Kept in the cache").await);
        let visitor = a.visitor();
        visitor.get(&path).await;
        let held = visitor.get(&path).await;
        assert_eq!(held.cache, "hit", "the page is cached");
        assert_eq!(footer_link(&held.body), None);

        let owner = a.signed_in("owner").await;
        saved(&owner.save(OWN_FORM, &[(NOTICE, ELSEWHERE)]).await);
        trovato_kernel::edge_cache::drain_now(&a.app.state).await;
        let now = visitor.get(&path).await;
        assert_eq!(footer_link(&now.body).as_deref(), Some(ELSEWHERE));
    });
}

/// `config export --site` writes the notice and the label and not the time,
/// and importing them into another site stores them there.
#[test]
fn the_notice_and_the_label_are_exported_and_imported() {
    run_test(async {
        let a = seed_site(app(), "exported").await;
        let b = seed_site(app(), "imported").await;
        a.set(NOTICE, ELSEWHERE).await;
        a.set(LABEL, "January 2027").await;
        a.set(LABEL, "May 2027").await;
        assert!(a.own().await.contains_key(CHANGED));
        let dir = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(a.app.db.clone());
        tenant_scope::scope(
            tenant_scope::of_site(&a.app.db, &a.machine).await.unwrap(),
            config_yaml::export_config(&storage, &a.app.db, dir.path(), false),
        )
        .await
        .expect("export");
        let file = |key: &str| format!("variable.{key}.yml");
        assert!(!dir.path().join(file(CHANGED)).exists());
        // The two alone, so nothing else of A's collides with B's.
        let alone = tempfile::tempdir().unwrap();
        for key in [NOTICE, LABEL] {
            std::fs::copy(dir.path().join(file(key)), alone.path().join(file(key)))
                .expect("the export holds the setting");
        }
        let result = tenant_scope::scope(
            tenant_scope::of_site(&b.app.db, &b.machine).await.unwrap(),
            config_yaml::import_config(&storage, &b.app.db, alone.path(), false),
        )
        .await
        .expect("import");
        assert!(result.warnings.is_empty(), "{result:?}");
        assert_eq!(
            b.own().await,
            BTreeMap::from([
                (NOTICE.to_string(), json!(ELSEWHERE)),
                (LABEL.to_string(), json!("May 2027")),
            ])
        );
    });
}

/// On the network's host whoever may edit the network's settings sets the
/// main site's notice, which no other site shows; and the status report says
/// whether the main site has one and how many active sites have none.
#[test]
fn the_networks_notice_is_the_main_sites_alone() {
    run_test(async {
        let app = install("b479p3a_network").await;
        let a = seed_site(&app, "first").await;
        let b = seed_site(&app, "second").await;
        let off = seed_site(&app, "disabled").await;
        sqlx::query("UPDATE tenant SET status = false WHERE id = $1")
            .bind(off.tenant)
            .execute(&app.db)
            .await
            .expect("disable a site");
        app.create_test_admin("keeper", PASSWORD, "keeper@example.com")
            .await;
        let mut keeper = Browser {
            app: &app,
            host: NETWORK_HOST.to_string(),
            cookies: String::new(),
        };
        let visitor = Browser {
            app: &app,
            host: NETWORK_HOST.to_string(),
            cookies: String::new(),
        };
        keeper.sign_in("keeper").await;
        let row = async || {
            let html = keeper.page("/admin/reports/status").await;
            let (_, rest) = html
                .split_once("<th scope=\"row\">Privacy notice</th>")
                .expect("the report's row");
            let row = rest.split_once("</tr>").unwrap().0;
            unescape(row)
        };

        // Nobody can register and there is no contact form: only the sites.
        app.state.set_plugin_enabled("trovato_contact", false);
        SiteConfig::set(&app.db, "user_registration", json!("admin_only"))
            .await
            .unwrap();
        let quiet = row().await;
        assert!(quiet.contains("2 active sites have none"), "{quiet}");
        assert!(!quiet.contains("main site has none"), "{quiet}");

        // The network's form, which refuses what a site's does.
        let needed = [
            ("site_name", "The network"),
            ("site_mail", "net@example.com"),
            ("registration_mode", "open"),
        ];
        let with = |more: &[(&'static str, &'static str)]| [&needed[..], more].concat();
        saved(&keeper.save(NETWORK_FORM, &needed).await);
        let open = row().await;
        assert!(open.contains("badge--warning"), "{open}");
        assert!(open.contains("The main site has none"), "{open}");
        for bad in [
            "javascript:alert(1)",
            "http://example.com/",
            "/no-such-page",
        ] {
            let answer = keeper.save(NETWORK_FORM, &with(&[(NOTICE, bad)])).await;
            assert_eq!(answer.status, StatusCode::OK, "{bad} was accepted");
            assert!(!error_at(&answer.body, NOTICE).is_empty());
        }
        assert_eq!(own_of(&app, DEFAULT_TENANT_ID).await, BTreeMap::new());
        for label in ["January 2027", "May 2027"] {
            let more = [(NOTICE, ELSEWHERE), (LABEL, label)];
            saved(&keeper.save(NETWORK_FORM, &with(&more)).await);
        }
        let held = own_of(&app, DEFAULT_TENANT_ID).await;
        assert_eq!(held.get(NOTICE), Some(&json!(ELSEWHERE)));
        assert_eq!(held.get(LABEL), Some(&json!("May 2027")));
        assert!(held.contains_key(CHANGED));
        // A post without the fields leaves them alone.
        saved(&keeper.save(NETWORK_FORM, &needed).await);
        assert_eq!(own_of(&app, DEFAULT_TENANT_ID).await, held);

        // The network's host alone shows it.
        let html = visitor.page("/user/register").await;
        assert_eq!(footer_link(&html).as_deref(), Some(ELSEWHERE));
        assert_eq!(
            form_link(&html, "user_register").as_deref(),
            Some(ELSEWHERE)
        );
        for site in [&a, &b] {
            let html = site.visitor().page("/user/register").await;
            assert_eq!(footer_link(&html), None, "{}", site.host);
            assert!(!html.contains("form-privacy"), "{}", site.host);
            let read = site.tool(site.owner, GET_TOOL, json!({})).await.unwrap();
            assert_eq!(read[NOTICE], "");
        }

        // One site after the other gets its own.
        a.set(NOTICE, ELSEWHERE).await;
        let one = row().await;
        assert!(one.contains("1 active site has none"), "{one}");
        assert!(!one.contains("main site has none"), "{one}");
        b.set(NOTICE, ELSEWHERE).await;
        let none = row().await;
        assert!(none.contains("badge--success"), "{none}");

        // Emptied, it is gone.
        let more = [(NOTICE, ""), (LABEL, "")];
        saved(&keeper.save(NETWORK_FORM, &with(&more)).await);
        assert_eq!(own_of(&app, DEFAULT_TENANT_ID).await, BTreeMap::new());
        assert_eq!(footer_link(&visitor.page("/").await), None);
    });
}
