#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's owner administers their whole site, and creating content is
//! decided per type (B656).
//!
//! The `owner` role of a hosted site carries the every permission setting: a
//! holder does everything on that site and nothing anywhere else. `create
//! {type} content` alone decides who may create an item of a type, on the
//! forms, over the API, through the tools and from a plugin.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app for the hosted
//! tests and uses the shared app for the standalone ones; removes every site,
//! account, role and type it makes.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use std::sync::Arc;
use trovato_kernel::auth_scope::{Scope as TokenScope, TokenGrant};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::models::role::NETWORK_ONLY_PERMISSIONS;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateUser, User};
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginState};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, proposals};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.b656-owner.invalid";
const BASE_DOMAIN: &str = "b656-owner.invalid";
const PASSWORD: &str = "test-password-123";

const ROLES: &str = "/admin/people/roles";
const ADD: &str = "/admin/people/roles/add";
const GRID: &str = "/admin/people/permissions";
const ROLE_FORM: &str = "role_form";
const GRID_FORM: &str = "permissions_form";
const TYPE_FORM: &str = "content_type_form";
const TYPES_ADD: &str = "/admin/structure/types/add";
const FORMATS_ADD: &str = "/admin/config/formats/add";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let app = TestApp::with_rate_limits(|config| {
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.site_url = format!("https://{NETWORK_HOST}");
                })
                .await;
                app.ensure_plugin_enabled("trovato_content_translation")
                    .await;
                common::ensure_translation_table(&app);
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
// Sites, accounts and roles
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// Remove the site `tenant` and all that is on it when the test ends.
fn remove_site_on_exit(tenant: Uuid) {
    let db = app().db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM site_item_type WHERE tenant_id = $1",
            "DELETE FROM site_text_format WHERE tenant_id = $1",
            "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM tool_proposal WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM api_tokens WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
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
}

/// A site owned by a new account `owner` with [`PASSWORD`], removed with its
/// accounts when the test ends.
async fn seed_site(label: &str) -> Site {
    let app = app();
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
    remove_site_on_exit(tenant);
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(tenant) {
        assert!(
            std::time::Instant::now() < deadline,
            "{host} never routed to {tenant}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host,
        tenant,
        machine,
        owner: created.owner_id,
    }
}

/// An account of `site` holding `roles`, with [`PASSWORD`].
async fn person(site: &Site, name: &str, roles: &[&str]) -> User {
    let app = app();
    let user = tenant_scope::scope(
        scope_of(site.tenant),
        User::create(
            &app.db,
            CreateUser {
                name: name.to_string(),
                password: PASSWORD.to_string(),
                mail: format!("{name}-{}@{BASE_DOMAIN}", site.machine),
                display_name: String::new(),
            },
        ),
    )
    .await
    .expect("create the account");
    if !roles.is_empty() {
        site_roles::add_member(&app.db, &site.machine, name, roles)
            .await
            .expect("give the roles");
    }
    user
}

async fn role_id(site: &Site, name: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
        .bind(site.tenant)
        .bind(name)
        .fetch_one(&app().db)
        .await
        .expect("the site has the role")
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser: a host, an address of their own and their cookies.
struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,
    body: String,
}

impl Browser {
    /// Nobody signed in, on `host`, at an address no other test uses.
    fn anonymous(host: &str) -> Self {
        Self {
            host: host.to_string(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    async fn sign_in(host: &str, name: &str) -> Self {
        let mut browser = Self::anonymous(host);
        let response = browser.try_sign_in(name, PASSWORD).await;
        assert_eq!(response.0, StatusCode::OK, "sign {name} in on {host}");
        browser.cookies = response.1;
        browser
    }

    /// One attempt to sign in: the status and the cookies.
    async fn try_sign_in(&self, name: &str, password: &str) -> (StatusCode, String) {
        let response = app()
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, &self.host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &self.ip)
                    .body(Body::from(
                        json!({ "username": name, "password": password }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        (response.status(), extract_cookies(&response))
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        self.send_accepting("text/html", request, body).await
    }

    /// [`Self::send`] with another `Accept`: a refusal to a script stays the
    /// JSON it was only when the request does not ask for a page.
    async fn send_accepting(
        &self,
        accept: &str,
        request: axum::http::request::Builder,
        body: String,
    ) -> Answer {
        let response = app()
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("x-forwarded-for", &self.ip)
                    .header("accept", accept)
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

    /// Open `page` and post its form `form_id` to `action` with `fields`.
    async fn submit(&self, page: &str, form_id: &str, action: &str, fields: &str) -> Answer {
        let html = self.page(page).await;
        let mut body = form_fields(&html, form_id);
        if !fields.is_empty() {
            body.push('&');
            body.push_str(fields);
        }
        self.post(action, body).await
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

async fn held(id: Uuid) -> Vec<String> {
    let mut held = trovato_kernel::models::Role::get_permissions(&app().db, id)
        .await
        .unwrap();
    held.sort();
    held
}

fn grid_of(role: Uuid) -> String {
    format!("{GRID}?role={role}")
}

/// One permission of the grid as the page shows it.
#[derive(Debug, Clone)]
struct GridBox {
    name: String,
    checked: bool,
    disabled: bool,
}

/// The value of `attribute` in the tag starting at `at`.
fn attribute(tag: &str, attribute: &str) -> Option<String> {
    let at = tag.find(&format!("{attribute}=\""))? + attribute.len() + 2;
    let end = tag[at..].find('"')? + at;
    Some(tag[at..end].to_string())
}

/// The permission the checkbox `tag` is for: the words of its label.
fn permission_of(html: &str, tag: &str) -> Option<String> {
    let label = format!(
        "<label class=\"visually-hidden\" for=\"{}\">",
        attribute(tag, "id")?
    );
    let at = html.find(&label)? + label.len();
    let end = html[at..].find('<')? + at;
    Some(html[at..end].to_string())
}

/// Every box of the role's page, read from the checkboxes and their labels.
fn boxes(html: &str) -> Vec<GridBox> {
    html.match_indices("<input type=\"checkbox\"")
        .filter_map(|(at, _)| {
            let tag = &html[at..at + html[at..].find('>')?];
            let name = permission_of(html, tag).filter(|_| tag.contains("id=\"perm-"))?;
            Some(GridBox {
                name,
                checked: tag.contains(" checked"),
                disabled: tag.contains(" disabled"),
            })
        })
        .collect()
}

/// The body the role's page posts for the boxes in `ticked` and `unticked`,
/// with the hidden fields. Only those boxes: the page also lists the types
/// other tests make, and one deleted since is refused by name. A disabled box
/// posts nothing, as in a browser.
fn grid_body(html: &str, ticked: &[&str], unticked: &[&str]) -> String {
    let mut body = form_fields(html, GRID_FORM);
    for (at, _) in html.match_indices("<input type=\"") {
        let tag = &html[at..at + html[at..].find('>').unwrap()];
        if attribute(tag, "form").as_deref() != Some(GRID_FORM) || tag.contains(" disabled") {
            continue;
        }
        let name = attribute(tag, "name").unwrap();
        let value = attribute(tag, "value").unwrap_or_default();
        let on = if tag.contains("type=\"checkbox\"") {
            permission_of(html, tag).is_some_and(|p| ticked.contains(&p.as_str()))
        } else if name.starts_with("permname_") {
            ticked.contains(&value.as_str()) || unticked.contains(&value.as_str())
        } else {
            true
        };
        if on {
            body.push_str(&format!("&{}={}", enc(&name), enc(&value)));
        }
    }
    body
}

/// A hand made grid post: `role` holding exactly `wanted` among `within`,
/// with the token and build id of a page the browser may open.
async fn forged_grid(
    browser: &Browser,
    open: Uuid,
    role: Uuid,
    within: &[&str],
    wanted: &[&str],
) -> Answer {
    let html = browser.page(&grid_of(open)).await;
    let mut body = format!("{}&role={role}", form_fields(&html, GRID_FORM));
    for (i, name) in within.iter().enumerate() {
        body.push_str(&format!("&permname_{i}={}", enc(name)));
        if wanted.contains(name) {
            body.push_str(&format!("&perm_{i}_{role}=1"));
        }
    }
    browser.post(GRID, body).await
}

impl Browser {
    /// Add a role on the form; its id.
    async fn add_role(&self, site: &Site, label: &str, machine: &str) -> Uuid {
        let fields = format!("name={}&machine_name={machine}", enc(label));
        saved(&self.submit(ADD, ROLE_FORM, ADD, &fields).await);
        role_id(site, machine).await
    }

    async fn set(&self, role: Uuid, ticked: &[&str], unticked: &[&str]) -> Answer {
        let html = self.page(&grid_of(role)).await;
        self.post(GRID, grid_body(&html, ticked, unticked)).await
    }
}

/// Somebody at an MCP client on `site`, with a token of full scope.
struct Agent {
    tenant: Uuid,
    user: Uuid,
    principal: Principal,
    raw: String,
}

impl Agent {
    async fn new(tenant: Uuid, user: Uuid) -> Self {
        let (token, _) = ApiToken::create(&app().db, user, "b656", &TokenGrant::full())
            .await
            .expect("a token");
        // The API's own: one that applies what it writes.
        let grant = TokenGrant::full().apply(true);
        let (_, raw) = ApiToken::create(&app().db, user, "b656 api", &grant)
            .await
            .expect("a token");
        Self {
            tenant,
            user,
            principal: Principal::api_token(user, token.id),
            raw,
        }
    }

    /// Call `tool` over MCP. A write comes back as a proposal, which the same
    /// person then applies.
    async fn call(&self, tool: &str, input: Value) -> Result<Value, String> {
        tenant_scope::scope(scope_of(self.tenant), async {
            let done = tools::invoke(
                &app().state,
                &self.principal,
                Channel::Mcp,
                tool,
                input,
                Mode::Execute,
            )
            .await
            .map_err(|e| e.to_string())?;
            match done {
                Invoked::Proposal(receipt) => {
                    proposals::apply(&app().state, self.user, receipt.proposal_id, true)
                        .await
                        .map(|p| json!({ "outcome": p.outcome }))
                        .map_err(|e| format!("{e:?}"))
                }
                other => Ok(other.into_value()),
            }
        })
        .await
    }
}

fn set_input(role: Uuid, within: &[&str], wanted: &[&str]) -> Value {
    json!({ "roles": [{ "id": role, "permissions": wanted }], "within": within })
}

// ---------------------------------------------------------------------------
// Creating an item, every way there is
// ---------------------------------------------------------------------------

/// A module that calls the item host API's `save-item` with `payload`, as a
/// plugin would.
fn save_probe(payload: &str) -> String {
    let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
    let len = payload.len();
    format!(
        r#"
(module
  (import "trovato:kernel/item-api" "save-item"
    (func $call (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (data (i32.const 0) "{escaped}")
  (func (export "run") (result i32)
    (call $call (i32.const 0) (i32.const {len}) (i32.const 8192) (i32.const 16384))))
"#
    )
}

/// The host's answer to a plugin that creates a `kind` item while `user` is
/// acting on the site `tenant`: positive when it was made.
async fn plugin_creates(app: &TestApp, scope: Scope, user: UserContext, kind: &str) -> i32 {
    let payload = json!({ "type": kind, "title": "From a plugin", "status": 0 }).to_string();
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
    services.set_item_service(app.state.items());
    let state = PluginState::with_db_policy(
        RequestState::new(user, services),
        "b656_probe".to_string(),
        Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    );
    let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: wasmtime::Linker<PluginState> = wasmtime::Linker::new(&engine);
    trovato_kernel::host::register_all(&mut linker).expect("register the host functions");
    let module = wasmtime::Module::new(&engine, save_probe(&payload)).expect("compile the probe");
    let mut store = wasmtime::Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("instantiate the probe");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .expect("the probe exports run");
    tenant_scope::scope(scope, run.call_async(&mut store, ()))
        .await
        .expect("the probe runs")
}

async fn context_on(site: &Site, user: Uuid) -> UserContext {
    let app = app();
    tenant_scope::scope(scope_of(site.tenant), async {
        let user = User::find_by_id(&app.db, user).await.unwrap().unwrap();
        app.state
            .permissions()
            .user_context_fresh(&user)
            .await
            .unwrap()
    })
    .await
}

/// Which ways `who` may create an item of `kind` on `site`, tried one by one:
/// the add form in the admin, the item API, the tool and a plugin.
async fn ways_in(site: &Site, who: &User, kind: &str) -> Vec<(&'static str, bool)> {
    let browser = Browser::sign_in(&site.host, &who.name).await;
    let agent = Agent::new(site.tenant, who.id).await;
    let title = enc(&format!("{kind} by {}", who.name));

    let path = format!("/admin/content/add/{kind}");
    let shown = browser.get(&path).await;
    let form = if shown.status == StatusCode::OK {
        let body = format!("{}&title={title}", form_fields(&shown.body, &form_id(kind)));
        browser.post(&path, body).await.status == StatusCode::SEE_OTHER
    } else {
        // A post made by hand is refused as the page is.
        assert_eq!(shown.status, StatusCode::FORBIDDEN, "{path}");
        let answer = browser.post(&path, format!("title={title}")).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{path}");
        false
    };

    let api = browser
        .api(
            &agent.raw,
            &format!("/item/add/{kind}"),
            json!({ "title": "Over the API", "status": 0 }),
        )
        .await;
    let api_in = api.status.is_success() || api.status.is_redirection();
    assert!(
        api_in || api.status == StatusCode::FORBIDDEN,
        "the API answers {} {}",
        api.status,
        api.body
    );

    let tool = agent
        .call(
            "item_create",
            json!({ "content_type": kind, "title": "Over MCP", "status": 0 }),
        )
        .await;
    if let Err(why) = &tool {
        assert!(why.contains(&format!("create {kind} content")), "{why}");
    }

    let code = plugin_creates(
        app(),
        scope_of(site.tenant),
        context_on(site, who.id).await,
        kind,
    )
    .await;
    assert!(
        code > 0 || code == trovato_sdk::host_errors::ERR_ITEM_ACCESS_DENIED,
        "the host answers {code}"
    );
    vec![
        ("form", form),
        ("api", api_in),
        ("mcp", tool.is_ok()),
        ("plugin", code > 0),
    ]
}

fn all(way: bool) -> Vec<(&'static str, bool)> {
    ["form", "api", "mcp", "plugin"]
        .map(|name| (name, way))
        .to_vec()
}

/// The id of the item form for `kind`.
fn form_id(kind: &str) -> String {
    format!("item_add_{kind}")
}

/// The types `/admin/content/add` links to for `browser`, `None` when it is
/// refused.
async fn offered(browser: &Browser) -> Option<Vec<String>> {
    let answer = browser.get("/admin/content/add").await;
    if answer.status != StatusCode::OK {
        return None;
    }
    let mut kinds: Vec<String> = answer
        .body
        .split("<a class=\"landing-list__link\" href=\"/admin/content/add/")
        .skip(1)
        .filter_map(|rest| rest.split('"').next().map(str::to_string))
        .collect();
    kinds.sort();
    Some(kinds)
}

impl Browser {
    /// Post JSON as the holder of the token `raw`, without cookies.
    async fn api(&self, raw: &str, path: &str, body: Value) -> Answer {
        let response = app()
            .request(
                Request::post(path)
                    .header(header::HOST, &self.host)
                    .header("x-forwarded-for", &self.ip)
                    .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("accept", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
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

    /// Add a content type of the site's own on the form.
    async fn add_type(&self, machine: &str) {
        let fields = format!("label={}&machine_name={machine}&has_page=1", enc(machine));
        saved(&self.submit(TYPES_ADD, TYPE_FORM, TYPES_ADD, &fields).await);
    }
}

/// A content type as a plugin ships it, which every site reads, there until
/// this process's last test ends.
async fn network_type(label: &str) -> String {
    let app = app();
    let name = format!("b656_{label}_{}", suffix());
    app.state
        .content_types()
        .replace(
            &name,
            &format!("B656 {label}"),
            None,
            json!({ "fields": [] }),
        )
        .await
        .expect("a shipped type");
    // Its items first, which keep a type from going: this runs before the
    // cleanup of the sites they are on.
    let kind = name.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM site_item_type WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            sqlx::query(sql)
                .bind(&kind)
                .execute(&app.db)
                .await
                .expect("remove the network type");
        }
        app.state.content_types().invalidate(&kind);
    });
    name
}

/// A content type the main site writes now, a template: a site made before has
/// none of the name.
async fn template(label: &str) -> String {
    let name = network_type(label).await;
    sqlx::query("UPDATE item_type SET template = TRUE WHERE type = $1")
        .bind(&name)
        .execute(&app().db)
        .await
        .expect("the main site's own");
    app().state.content_types().reload_from_db().await.unwrap();
    name
}

static SPANISH: common::SiteLock = common::SiteLock::new("language_es");

/// Make sure Spanish is a language of the install for this test.
async fn ensure_spanish(app: &'static TestApp) {
    SPANISH.hold().await;
    let added = sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('es', 'Spanish', 1, false, 'ltr') ON CONFLICT (id) DO NOTHING",
    )
    .execute(&app.db)
    .await
    .expect("insert language")
    .rows_affected()
        > 0;
    app.state.reload_languages().await.expect("reload");
    if added {
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE kind = 8 AND language = 'es'")
                .execute(&app.db)
                .await;
            let _ = sqlx::query("DELETE FROM language WHERE id = 'es'")
                .execute(&app.db)
                .await;
            let _ = app.state.reload_languages().await;
        });
    }
}

// ---------------------------------------------------------------------------
// What an owner can do
// ---------------------------------------------------------------------------

/// A new site's owner, with nothing done by the operator, adds a content type
/// and a text format, writes an item of that type in that format, translates
/// it, and writes a Page.
#[test]
fn a_new_sites_owner_uses_everything_they_add() {
    run_test(async {
        let app = app();
        ensure_spanish(app).await;
        let a = seed_site("b656a").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        let format = format!("kitchen_{}", suffix());

        owner.add_type(&kind).await;
        let fields_page = format!("/admin/structure/types/{kind}/fields");
        saved(
            &owner
                .submit(
                    &fields_page,
                    &format!("manage_fields_{kind}"),
                    &format!("{fields_page}/add"),
                    "label=Body&name=body&field_type=text_long",
                )
                .await,
        );
        let format_fields = format!(
            "name=Kitchen&format={format}&weight=0&filter=html&allowed_tags={}",
            enc("<p> <mark>")
        );
        saved(
            &owner
                .submit(FORMATS_ADD, "text_format_form", FORMATS_ADD, &format_fields)
                .await,
        );

        // The add page offers the type and Page, and each form opens.
        let offered = offered(&owner).await.expect("the add page opens");
        for name in [kind.as_str(), "page"] {
            assert!(offered.contains(&name.to_string()), "{name}: {offered:?}");
        }
        let path = format!("/admin/content/add/{kind}");
        let html = owner.page(&path).await;
        assert!(html.contains(&format!("value=\"{format}\"")), "{format}");
        let body = format!(
            "{}&title=Pesto&status=1&body={}&body_format={format}",
            form_fields(&html, &form_id(&kind)),
            enc("<p><mark>Basil</mark></p>")
        );
        saved(&owner.post(&path, body).await);
        let (item, fields): (Uuid, Value) = sqlx::query_as(
            "SELECT id, fields FROM item WHERE tenant_id = $1 AND type = $2 AND title = 'Pesto'",
        )
        .bind(a.tenant)
        .bind(&kind)
        .fetch_one(&app.db)
        .await
        .expect("the item is stored");
        assert_eq!(fields["body"]["format"], json!(format));

        let translate = format!("/admin/content/{item}/translate/es");
        saved(
            &owner
                .submit(
                    &translate,
                    "content_translation_form",
                    &translate,
                    &format!(
                        "title={}&body={}",
                        enc("Pesto genovés"),
                        enc("<p>Albahaca</p>")
                    ),
                )
                .await,
        );
        let title: String = sqlx::query_scalar(
            "SELECT title FROM item_translation WHERE item_id = $1 AND language = 'es'",
        )
        .bind(item)
        .fetch_one(&app.db)
        .await
        .expect("the translation is stored");
        assert_eq!(title, "Pesto genovés");

        let account = User::find_by_id(&app.db, a.owner).await.unwrap().unwrap();
        for name in [kind.as_str(), "page"] {
            assert_eq!(ways_in(&a, &account, name).await, all(true), "{name}");
        }
    });
}

/// The owner gives a role the right to create one type. Its member creates
/// that type every way there is, and no other.
#[test]
fn an_owner_gives_a_role_one_type_to_create() {
    run_test(async {
        let other = network_type("other").await;
        let a = seed_site("b656b").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let own = format!("own_{}", suffix());
        owner.add_type(&own).await;
        let desk = owner.add_role(&a, "Desk", "desk").await;
        let member = person(&a, "alice", &["desk"]).await;

        saved(&owner.set(desk, &["create page content"], &[]).await);
        assert_eq!(held(desk).await, ["create page content"]);
        assert_eq!(ways_in(&a, &member, "page").await, all(true));
        for kind in [other.as_str(), own.as_str()] {
            assert_eq!(ways_in(&a, &member, kind).await, all(false), "{kind}");
        }
        let browser = Browser::sign_in(&a.host, "alice").await;
        assert_eq!(offered(&browser).await, Some(vec!["page".to_string()]));

        // The general permission is not there to give, and giving it says why.
        let html = owner.page(&grid_of(desk)).await;
        assert!(!boxes(&html).iter().any(|b| b.name == "create content"));
        let agent = Agent::new(a.tenant, a.owner).await;
        for error in [
            forged_grid(&owner, desk, desk, &["create content"], &["create content"])
                .await
                .body,
            agent
                .call(
                    "role_permissions_set",
                    set_input(desk, &["create content"], &["create content"]),
                )
                .await
                .expect_err("the tool refuses it"),
            site_roles::add_role(&app().db, &a.machine, "desk", &["create content"])
                .await
                .expect_err("the command line refuses it")
                .to_string(),
        ] {
            assert!(error.contains("create {type} content"), "{error}");
        }
        assert_eq!(held(desk).await, ["create page content"]);
    });
}

/// The owner takes one type from the authors, who can create several. An
/// author is then refused that type on every path, and creates the others.
#[test]
fn an_owner_takes_one_type_away_from_a_role() {
    run_test(async {
        let kind = network_type("kept").await;
        let a = seed_site("b656c").await;
        let author = person(&a, "alice", &["author"]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let role = role_id(&a, "author").await;

        // From the first day an author writes every type the site offers.
        for name in ["page", kind.as_str()] {
            assert_eq!(ways_in(&a, &author, name).await, all(true), "{name}");
        }
        saved(&owner.set(role, &[], &["create page content"]).await);
        assert_eq!(ways_in(&a, &author, "page").await, all(false));
        assert_eq!(ways_in(&a, &author, &kind).await, all(true));
        let browser = Browser::sign_in(&a.host, "alice").await;
        let offered = offered(&browser).await.expect("the add page opens");
        assert!(!offered.contains(&"page".to_string()), "{offered:?}");
        assert!(offered.contains(&kind), "{offered:?}");
    });
}

/// A type added after the site was made is the owner's alone until they give
/// it to somebody.
#[test]
fn a_type_added_later_waits_for_a_grant() {
    run_test(async {
        let a = seed_site("b656d").await;
        let author = person(&a, "alice", &["author"]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let account = User::find_by_id(&app().db, a.owner).await.unwrap().unwrap();
        let own = format!("later_{}", suffix());
        owner.add_type(&own).await;
        let network = network_type("later").await;
        for kind in [own.as_str(), network.as_str()] {
            assert_eq!(ways_in(&a, &author, kind).await, all(false), "{kind}");
            assert_eq!(ways_in(&a, &account, kind).await, all(true), "{kind}");
            let permission = format!("create {kind} content");
            let role = role_id(&a, "author").await;
            saved(&owner.set(role, &[&permission], &[]).await);
            assert_eq!(ways_in(&a, &author, kind).await, all(true), "{kind}");
        }
    });
}

/// The owner's column holds every permission of the site, says why, and
/// nothing changes it.
#[test]
fn the_owner_role_holds_everything_and_is_not_edited() {
    run_test(async {
        let a = seed_site("b656e").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let role = role_id(&a, "owner").await;
        let desk = owner.add_role(&a, "Desk", "desk").await;
        let is_admin: bool = sqlx::query_scalar("SELECT is_admin FROM roles WHERE id = $1")
            .bind(role)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert!(is_admin, "a new site's owner role has the setting");

        let html = owner.page(&grid_of(role)).await;
        let shown = boxes(&html);
        assert!(shown.len() > 40, "{}", shown.len());
        for b in &shown {
            assert!(b.checked && b.disabled, "{b:?}");
        }
        assert!(html.contains("An owner holds every permission of this site"));
        assert!(!html.contains("Save permissions"));

        // Nothing given or taken by hand, and the setting is nobody's to give.
        let before = held(role).await;
        let agent = Agent::new(a.tenant, a.owner).await;
        for wanted in [&["edit any content"][..], &[]] {
            let answer = forged_grid(&owner, desk, role, &["edit any content"], wanted).await;
            assert!(answer.status.is_client_error(), "{}", answer.status);
            agent
                .call(
                    "role_permissions_set",
                    set_input(role, &["edit any content"], wanted),
                )
                .await
                .expect_err("the owner role is not edited");
        }
        assert_eq!(held(role).await, before);
        agent
            .call(
                "role_update",
                json!({ "id": desk, "label": "Desk", "is_admin": true }),
            )
            .await
            .expect_err("no tool takes the setting on a site");
        let html = owner.page(&format!("{ROLES}/{desk}/edit")).await;
        assert!(!html.contains("is_admin"));
        let path = format!("{ROLES}/{desk}/edit");
        let _ = owner
            .submit(&path, ROLE_FORM, &path, "name=Desk&is_admin=1")
            .await;
        let admins: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM roles WHERE tenant_id = $1 AND is_admin")
                .bind(a.tenant)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(admins, 1, "the owner role alone");
    });
}

// ---------------------------------------------------------------------------
// What an owner cannot do
// ---------------------------------------------------------------------------

/// An owner breaks an editing lock on an item of their site, and is told of
/// none on another site's.
#[test]
fn an_owner_breaks_no_lock_of_another_site() {
    run_test(async {
        let app = app();
        app.ensure_plugin_enabled("trovato_content_locking").await;
        common::ensure_plugin_tables(app, "trovato_content_locking");
        let a = seed_site("b656k").await;
        let b = seed_site("b656l").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        for (site, status) in [(&b, StatusCode::NOT_FOUND), (&a, StatusCode::OK)] {
            let item = tenant_scope::scope(scope_of(site.tenant), async {
                trovato_kernel::models::Item::create(
                    &app.db,
                    trovato_kernel::models::CreateItem {
                        item_type: "page".to_string(),
                        title: "Locked".to_string(),
                        author_id: site.owner,
                        status: Some(0),
                        promote: None,
                        sticky: None,
                        fields: None,
                        stage_id: None,
                        language: None,
                        log: None,
                    },
                )
                .await
                .expect("an item")
            })
            .await;
            let (db, id) = (app.db.clone(), item.id.to_string());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM editing_lock WHERE entity_id = $1")
                    .bind(id)
                    .execute(&db)
                    .await;
            });
            let lock = || async {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM editing_lock WHERE entity_id = $1)",
                )
                .bind(item.id.to_string())
                .fetch_one(&app.db)
                .await
                .unwrap()
            };
            app.state
                .content_lock()
                .expect("content locking is on")
                .acquire("item", &item.id.to_string(), site.owner)
                .await
                .expect("a lock");
            assert!(lock().await);
            // A token is used once.
            let csrf = attribute(
                owner
                    .page("/admin")
                    .await
                    .split("name=\"csrf-token\"")
                    .nth(1)
                    .expect("a csrf meta tag"),
                "content",
            )
            .unwrap();
            let answer = owner
                .send(
                    Request::post("/api/v1/lock/break")
                        .header("content-type", "application/json")
                        .header("x-csrf-token", &csrf),
                    json!({ "entity_type": "item", "entity_id": item.id }).to_string(),
                )
                .await;
            assert_eq!(answer.status, status, "{}", answer.body);
            assert_eq!(lock().await, status == StatusCode::NOT_FOUND);
        }
    });
}

/// A's owner is nobody on the network host and on B, and on A holds no
/// permission that is the network's, by session or by any token.
#[test]
fn an_owner_gains_nothing_beyond_their_site() {
    run_test(async {
        let a = seed_site("b656f").await;
        let b = seed_site("b656g").await;
        let app = app();
        // An account of A's own name, so B has none of it. A name of this run's
        // own: each run fails to sign in with it on the network host, which
        // locks a name after enough failures.
        let alice = format!("alice-{}", suffix());
        person(&a, &alice, &["owner"]).await;
        for host in [NETWORK_HOST, b.host.as_str()] {
            let (status, _) = Browser::anonymous(host).try_sign_in(&alice, PASSWORD).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{host}");
        }
        // A's session and A's token are worth nothing on another host.
        let mut session = Browser::sign_in(&a.host, "owner").await;
        let agent = Agent::new(a.tenant, a.owner).await;
        for host in [NETWORK_HOST.to_string(), b.host.clone()] {
            session.host = host.clone();
            for path in ["/admin", GRID, "/admin/content/add", TYPES_ADD] {
                let answer = session.get(path).await;
                assert_ne!(answer.status, StatusCode::OK, "{host}{path}");
            }
            let answer = session
                .api(&agent.raw, "/item/add/page", json!({ "title": "Mine" }))
                .await;
            assert!(!answer.status.is_success(), "{host}: {}", answer.status);
        }
        session.host = a.host.clone();

        // What the account holds, as the code decides it, on each host.
        let mut account = User::find_by_id(&app.db, a.owner).await.unwrap().unwrap();
        for (tenant, here) in [
            (DEFAULT_TENANT_ID, false),
            (b.tenant, false),
            (a.tenant, true),
        ] {
            for grant in [
                None,
                Some(TokenGrant::full()),
                Some(TokenGrant::new(&[TokenScope::ContentRead])),
                Some(TokenGrant::new(&[TokenScope::ContentWrite])),
            ] {
                account.credential_grant = grant.clone();
                let whole = grant.as_ref().is_none_or(TokenGrant::is_full);
                tenant_scope::scope(scope_of(tenant), async {
                    let context =
                        trovato_kernel::routes::helpers::user_context_for(&app.state, &account)
                            .await;
                    for permission in NETWORK_ONLY_PERMISSIONS {
                        assert!(
                            !context.can(permission),
                            "{permission} on {tenant} with {grant:?}"
                        );
                        assert!(
                            !app.state
                                .permissions()
                                .user_has_permission(&account, permission)
                                .await
                                .unwrap(),
                            "{permission} on {tenant} with {grant:?}"
                        );
                    }
                    assert_eq!(context.is_admin(), here && whole, "{tenant} {grant:?}");
                    assert!(!context.is_network_admin(), "{tenant} {grant:?}");
                    assert!(!app.state.permissions().is_administrator(&account).await);
                    if tenant != a.tenant {
                        for permission in ["edit any content", "create page content"] {
                            assert!(!context.can(permission), "{permission} on {tenant}");
                        }
                    }
                })
                .await;
            }
        }

        // None of them can be given to a role of the site, whoever asks.
        let role = role_id(&a, "author").await;
        let before = held(role).await;
        for permission in NETWORK_ONLY_PERMISSIONS {
            agent
                .call(
                    "role_permissions_set",
                    set_input(role, &[permission], &[permission]),
                )
                .await
                .expect_err(permission);
        }
        assert_eq!(held(role).await, before);
        // The pages that are the network's do not open.
        for path in [
            "/admin/plugins",
            "/admin/config/languages",
            "/admin/config/performance",
            "/admin/people/rules",
            "/admin/people/who-can",
            "/admin/network/sites",
            "/admin/reports/timers",
        ] {
            let answer = session.get(path).await;
            assert!(answer.status.is_client_error(), "{path}: {}", answer.status);
        }
    });
}

/// Someone who manages people and is not an owner cannot hand out the owner
/// role, change it, or change an account that holds it.
#[test]
fn managing_people_does_not_reach_the_owner_role() {
    run_test(async {
        let a = seed_site("b656h").await;
        let owner_role = role_id(&a, "owner").await;
        // Somebody holding every permission the owner role lists: what keeps
        // them from it is that they are not an owner, not a missing one.
        let deputies = site_roles::add_role(&app().db, &a.machine, "deputy", &["access content"])
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT $1, permission FROM role_permissions WHERE role_id = $2 ON CONFLICT DO NOTHING",
        )
        .bind(deputies)
        .bind(owner_role)
        .execute(&app().db)
        .await
        .unwrap();
        let deputy = person(&a, "dee", &["deputy"]).await;
        let member = person(&a, "alice", &["moderator"]).await;
        person(&a, "olive", &["owner"]).await;
        let browser = Browser::sign_in(&a.host, "dee").await;
        let agent = Agent::new(a.tenant, deputy.id).await;
        let label: String = sqlx::query_scalar("SELECT local_name FROM roles WHERE id = $1")
            .bind(owner_role)
            .fetch_one(&app().db)
            .await
            .unwrap();
        let before = held(owner_role).await;

        // Giving it, to somebody else and to themselves.
        for target in [&member, &deputy] {
            let path = format!("/admin/people/{}/edit", target.id);
            let html = browser.page(&path).await;
            let body = format!(
                "{}&name={}&mail={}&status=1&roles={owner_role}&role_{owner_role}=1",
                form_fields(&html, "user_form"),
                enc(&target.name),
                enc(&target.mail)
            );
            let _ = browser.post(&path, body).await;
            let holds: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM user_tenant_role WHERE user_id = $1 AND role_id = $2)",
            )
            .bind(target.id)
            .bind(owner_role)
            .fetch_one(&app().db)
            .await
            .unwrap();
            assert!(!holds, "{} was made an owner", target.name);
        }
        // Changing it.
        let rename = format!("{ROLES}/{owner_role}/edit");
        assert!(browser.get(&rename).await.status.is_client_error());
        agent
            .call("role_update", json!({ "id": owner_role, "label": "Mine" }))
            .await
            .expect_err("not theirs to rename");
        agent
            .call(
                "role_permissions_set",
                set_input(owner_role, &["edit any content"], &[]),
            )
            .await
            .expect_err("not theirs to change");
        agent
            .call("role_delete", json!({ "id": owner_role }))
            .await
            .expect_err("not theirs to delete");
        assert_eq!(held(owner_role).await, before);
        let after: String = sqlx::query_scalar("SELECT local_name FROM roles WHERE id = $1")
            .bind(owner_role)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert_eq!(after, label);
        // Changing an owner's account.
        for path in ["edit", "delete", "cancel"] {
            let path = format!("/admin/people/{}/{path}", a.owner);
            let answer = browser.get(&path).await;
            assert!(answer.status.is_client_error(), "{path}: {}", answer.status);
        }
    });
}

/// Deleting a type takes its permissions with it: a type of the same name
/// made later starts with none. Another site's own type of that name keeps
/// its grants, and so does every other type.
#[test]
fn a_deleted_type_leaves_no_grant_for_the_next_of_its_name() {
    run_test(async {
        let app = app();
        let a = seed_site("b656i").await;
        let b = seed_site("b656j").await;
        let own = format!("shared_{}", suffix());
        let names: Vec<String> = ["create", "edit", "clone"]
            .iter()
            .map(|op| format!("{op} {own} content"))
            .collect();
        let mut keep = vec!["create page content".to_string(), "access content".into()];
        for site in [&a, &b] {
            let owner = Browser::sign_in(&site.host, "owner").await;
            owner.add_type(&own).await;
            let given: Vec<&str> = names.iter().chain(&keep).map(String::as_str).collect();
            site_roles::add_role(&app.db, &site.machine, "desk", &given)
                .await
                .unwrap();
        }
        let desk = role_id(&a, "desk").await;
        let member = person(&a, "alice", &["desk"]).await;
        let gone = tenant_scope::scope(
            scope_of(a.tenant),
            app.config_storage().delete("item_type", &own),
        )
        .await
        .unwrap();
        assert!(gone, "the type was deleted");
        app.state.content_types().reload_from_db().await.unwrap();
        keep.sort();
        assert_eq!(held(desk).await, keep);
        assert_eq!(held(role_id(&b, "desk").await).await.len(), 5);
        Browser::sign_in(&a.host, "owner")
            .await
            .add_type(&own)
            .await;
        assert_eq!(ways_in(&a, &member, &own).await, all(false));

        // The main site's own type goes from every role: a site's and the main site's.
        let network = template("gone").await;
        let permission = format!("create {network} content");
        site_roles::add_role(&app.db, &a.machine, "desk", &[&permission])
            .await
            .unwrap();
        let role = common::create_test_role(app, &format!("b656 {}", suffix())).await;
        app.state
            .roles()
            .add_permission(role, &permission)
            .await
            .unwrap();
        let deleted = trovato_kernel::models::ItemType::delete(&app.db, &network).await;
        assert!(deleted.unwrap(), "the type was deleted");
        assert_eq!(held(desk).await, keep);
        assert!(held(role).await.is_empty());
        // A site another test made meanwhile has its own copy, with its grants.
        let left: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name FROM role_permissions p JOIN roles r ON r.id = p.role_id \
             WHERE p.permission = $1 AND NOT EXISTS ( \
                 SELECT 1 FROM site_item_type s WHERE s.type = $2 AND s.tenant_id = r.tenant_id)",
        )
        .bind(&permission)
        .bind(&network)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(left.is_empty(), "{left:?} may create a type they have not");
    });
}

/// A connection waiting for a lock that `pid` holds. `watch` is a connection
/// the test took before anything waited: the sites other tests make meanwhile
/// queue behind the delete, and may hold every other one of the pool.
async fn blocked_by(watch: &mut sqlx::PgConnection, pid: i32) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
    )
    .bind(pid)
    .fetch_optional(watch)
    .await
    .unwrap()
}

/// Whether the site `tenant` has a type of its own named `kind`.
async fn has_own_type(tenant: Uuid, kind: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM site_item_type WHERE tenant_id = $1 AND type = $2)",
    )
    .bind(tenant)
    .bind(kind)
    .fetch_one(&app().db)
    .await
    .unwrap()
}

/// A type of the main site's deleted while a site is being made: the delete
/// waits for the site, which was given its own copy, and that copy keeps its
/// grants. A role never holds one for a type the site does not have.
#[test]
fn a_type_deleted_while_a_site_is_made_leaves_the_sites_copy_its_grants() {
    run_test(async {
        let app = app();
        let a = seed_site("b659g").await;
        let network = template("raced").await;
        let machine = format!("b659h-{}", suffix());

        // The new site's host name, held so its making stops at it: after its
        // `system` role is granted, before it commits.
        let mut watch = app.db.acquire().await.unwrap();
        let mut held_name = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
             VALUES (gen_random_uuid(), $1, $2, FALSE, 0)",
        )
        .bind(a.tenant)
        .bind(format!("{machine}.{BASE_DOMAIN}"))
        .execute(&mut *held_name)
        .await
        .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *held_name)
            .await
            .unwrap();
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(20));

        let (db, name) = (app.db.clone(), machine.clone());
        let making = tokio::spawn(async move {
            tenant_service::create_site_with_new_owner(
                &db,
                "b659h",
                &name,
                "owner",
                &format!("owner-{name}@{BASE_DOMAIN}"),
                Some(BASE_DOMAIN),
                Some(NETWORK_HOST),
                None,
            )
            .await
        });
        let maker = loop {
            if let Some(pid) = blocked_by(&mut watch, holder).await {
                break pid;
            }
            assert!(!making.is_finished(), "the site waits for its host name");
            pause().await;
        };

        let (db, kind) = (app.db.clone(), network.clone());
        let deleting =
            tokio::spawn(async move { trovato_kernel::models::ItemType::delete(&db, &kind).await });
        while !deleting.is_finished() && blocked_by(&mut watch, maker).await.is_none() {
            pause().await;
        }
        held_name.rollback().await.unwrap();
        let created = making.await.unwrap().expect("the site is made");
        remove_site_on_exit(created.tenant.id);
        assert!(deleting.await.unwrap().unwrap(), "the type was deleted");

        let site = Site {
            host: String::new(),
            tenant: created.tenant.id,
            machine,
            owner: created.owner_id,
        };
        assert!(has_own_type(site.tenant, &network).await, "no copy");
        for role in ["system", "author"] {
            let grants = held(role_id(&site, role).await).await;
            assert!(grants.contains(&"create page content".to_string()));
            assert!(
                grants.contains(&format!("create {network} content")),
                "{role} lost the grant of the site's own type"
            );
        }
    });
}

/// A type of the main site's made while a site is being made, and deleted before
/// it is: the delete waits for the site, which is given its own copy with the
/// grants of one, and no role holds a grant without the type. The type was not
/// there when the making began, so nothing but the delete's own wait covers it
/// (B660): without it the type is gone before the site looks for templates.
#[test]
fn a_type_made_and_deleted_while_a_site_is_made_stays_the_sites_own() {
    run_test(async {
        let app = app();
        let a = seed_site("b660q").await;
        let named = seed_site("b660s").await;
        let machine = format!("b660r-{}", suffix());

        // The type, and the new site's machine name, on a transaction of their
        // own: the making stops at the name after it has locked the types it can
        // see, which this one is not among. The type goes in first, before
        // anything waits, so it queues behind no other test's lock. The name is
        // held by renaming a site there is: a site's row put in by hand would
        // be granted the types there are without the lock that making one takes.
        let network = format!("b660_brief_{}", suffix());
        let kind = network.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(&kind)
                .execute(&app.db)
                .await
                .expect("remove the network type");
        });
        let mut watch = app.db.acquire().await.unwrap();
        let mut held_machine = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, template) \
             VALUES ($1, 'B660 brief', '', TRUE, 'Title', 'core', '{\"fields\": []}', TRUE)",
        )
        .bind(&network)
        .execute(&mut *held_machine)
        .await
        .unwrap();
        let rename = "UPDATE tenant SET machine_name = $2 WHERE id = $1";
        sqlx::query(rename)
            .bind(named.tenant)
            .bind(&machine)
            .execute(&mut *held_machine)
            .await
            .unwrap();
        // The host name, held apart: the making stops there again, once its
        // `system` role is granted and before it commits.
        let mut held_host = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
             VALUES (gen_random_uuid(), $1, $2, FALSE, 0)",
        )
        .bind(a.tenant)
        .bind(format!("{machine}.{BASE_DOMAIN}"))
        .execute(&mut *held_host)
        .await
        .unwrap();
        let backend = "SELECT pg_backend_pid()";
        let machine_holder: i32 = sqlx::query_scalar(backend)
            .fetch_one(&mut *held_machine)
            .await
            .unwrap();
        let host_holder: i32 = sqlx::query_scalar(backend)
            .fetch_one(&mut *held_host)
            .await
            .unwrap();
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(20));

        let (db, name) = (app.db.clone(), machine.clone());
        let making = tokio::spawn(async move {
            tenant_service::create_site_with_new_owner(
                &db,
                "b660r",
                &name,
                "owner",
                &format!("owner-{name}@{BASE_DOMAIN}"),
                Some(BASE_DOMAIN),
                Some(NETWORK_HOST),
                None,
            )
            .await
        });
        while blocked_by(&mut watch, machine_holder).await.is_none() {
            assert!(!making.is_finished(), "the site waits for its machine name");
            pause().await;
        }
        // One commit frees the name and shows the type, so the making goes on to
        // grant a type it never locked.
        sqlx::query(rename)
            .bind(named.tenant)
            .bind(&named.machine)
            .execute(&mut *held_machine)
            .await
            .unwrap();
        held_machine.commit().await.unwrap();
        let maker = loop {
            if let Some(pid) = blocked_by(&mut watch, host_holder).await {
                break pid;
            }
            assert!(!making.is_finished(), "the site waits for its host name");
            pause().await;
        };

        let (db, kind) = (app.db.clone(), network.clone());
        let deleting =
            tokio::spawn(async move { trovato_kernel::models::ItemType::delete(&db, &kind).await });
        while !deleting.is_finished() && blocked_by(&mut watch, maker).await.is_none() {
            pause().await;
        }
        assert!(!deleting.is_finished(), "the delete waits for the site");
        held_host.rollback().await.unwrap();
        let created = making.await.unwrap().expect("the site is made");
        remove_site_on_exit(created.tenant.id);
        assert!(deleting.await.unwrap().unwrap(), "the type was deleted");

        let left: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name FROM role_permissions p JOIN roles r ON r.id = p.role_id \
             WHERE p.permission = $1 AND r.tenant_id = $2 ORDER BY 1",
        )
        .bind(format!("create {network} content"))
        .bind(created.tenant.id)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(
            has_own_type(created.tenant.id, &network).await,
            "the site has no copy of the type"
        );
        assert_eq!(left, ["author", "system"], "the grants of the site's copy");
    });
}

// ---------------------------------------------------------------------------
// A standalone install
// ---------------------------------------------------------------------------

/// On an install that is one site, an ordinary role is given one type and has
/// it taken away the same way, and `create content` is not there to give.
#[test]
fn a_standalone_install_gives_and_takes_one_type() {
    run_test(async {
        let app = common::shared_app().await;
        let kind = format!("b656_solo_{}", suffix());
        app.state
            .content_types()
            .create(&kind, "B656 solo", None, json!({ "fields": [] }))
            .await
            .unwrap();
        app.cleanup_content_type_on_exit(&kind);
        let role = common::create_test_role(app, &format!("b656 {}", suffix())).await;
        let (member, _) = common::user_holding(app, "b656solo", &["access content"]).await;
        app.state
            .roles()
            .assign_to_user(member, role)
            .await
            .unwrap();
        let (admin, _) = common::owned_login(app, "b656admin", true).await;
        let admin = common::tool_token(app, common::user_id_of(app, &admin).await).await;
        let token = common::tool_token(app, member).await;
        let create = async |kind: &str| {
            common::call_tool(
                app,
                &token,
                "item_create",
                json!({ "content_type": kind, "title": "Solo", "status": 0 }),
            )
            .await
            .0
        };
        let own = format!("create {kind} content");
        let set = async |permission: &str, on: bool| {
            let wanted: &[&str] = if on { &[permission] } else { &[] };
            common::call_tool(
                app,
                &admin,
                "role_permissions_set",
                set_input(role, &[permission], wanted),
            )
            .await
        };
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM tool_invocation WHERE user_id = $1",
                "DELETE FROM tool_proposal WHERE user_id = $1",
                "DELETE FROM item WHERE author_id = $1",
                "DELETE FROM users WHERE id = $1",
            ] {
                sqlx::query(sql)
                    .bind(member)
                    .execute(&db)
                    .await
                    .expect("remove the member and what they made");
            }
        });

        let (status, answer) = set("create content", true).await;
        assert!(status.is_client_error(), "{status} {answer}");
        assert!(
            answer.to_string().contains("create {type} content"),
            "{answer}"
        );
        let refused = app
            .state
            .roles()
            .add_permission(role, "create content")
            .await
            .expect_err("no path gives it");
        assert!(format!("{refused:#}").contains("create {type} content"));

        for permission in [own.as_str(), "create page content"] {
            let (status, answer) = set(permission, true).await;
            assert!(status.is_success(), "{status} {answer}");
        }
        assert!(create(&kind).await.is_success());
        assert!(create("page").await.is_success());
        assert!(set(&own, false).await.0.is_success());
        assert_eq!(create(&kind).await, StatusCode::FORBIDDEN);
        assert!(create("page").await.is_success());
    });
}

// ---------------------------------------------------------------------------
// The scripted "Add field" button (B659)
// ---------------------------------------------------------------------------

impl Browser {
    /// Open the field list of `kind`: the add form's token and build id.
    async fn field_form(&self, kind: &str) -> (String, String) {
        let html = self
            .page(&format!("/admin/structure/types/{kind}/fields"))
            .await;
        let form_id = format!("manage_fields_{kind}");
        let form = common::form_in(&html, &form_id).expect("the add field form");
        (
            common::input_value_in(form, "_token").expect("the form's token"),
            common::form_build_id(&html, &form_id),
        )
    }

    /// Press "Add field" as the page's script does, for a text field `name`.
    async fn press_add_field(&self, token: &str, build_id: &str, name: &str) -> Answer {
        self.send_accepting(
            "*/*",
            Request::post("/system/ajax")
                .header("content-type", "application/json")
                .header("x-csrf-token", token),
            json!({
                "form_build_id": build_id,
                "trigger": "add_field",
                "values": { "label": "Pressed", "name": name, "field_type": "text" },
            })
            .to_string(),
        )
        .await
    }
}

/// The names of the fields stored for `kind`: `site`'s own type, or the
/// network's when `site` is `None`.
async fn stored_fields(site: Option<&Site>, kind: &str) -> Vec<String> {
    let db = &app().db;
    let settings: Value = match site {
        Some(site) => {
            sqlx::query_scalar(
                "SELECT settings FROM site_item_type WHERE tenant_id = $1 AND type = $2",
            )
            .bind(site.tenant)
            .bind(kind)
            .fetch_one(db)
            .await
        }
        None => {
            sqlx::query_scalar("SELECT settings FROM item_type_of(NULL, $1)")
                .bind(kind)
                .fetch_one(db)
                .await
        }
    }
    .expect("the type is stored");
    settings["fields"]
        .as_array()
        .map(|fields| {
            fields
                .iter()
                .filter_map(|f| f["field_name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Make the saved form state `build_id` one that `user` opened for `kind`,
/// for a state the pages themselves never save. Removed when the test ends.
async fn reseed_field_form(build_id: &str, user: Uuid, kind: &str) {
    let db = app().db.clone();
    let changed = sqlx::query(
        "UPDATE form_state_cache SET form_id = $2, \
           state = state || jsonb_build_object('form_id', $2::text, 'user_id', $3::text) \
         WHERE form_build_id = $1",
    )
    .bind(build_id)
    .bind(format!("manage_fields_{kind}"))
    .bind(user.to_string())
    .execute(&db)
    .await
    .expect("reseed the form state")
    .rows_affected();
    assert_eq!(changed, 1, "the page saved a form state");
    let build_id = build_id.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM form_state_cache WHERE form_build_id = $1")
            .bind(build_id)
            .execute(&db)
            .await;
    });
}

/// The button added `name` to `kind`: the answer holds the new row.
fn added(answer: &Answer, kind: &str, name: &str) {
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let body: Value = serde_json::from_str(&answer.body).expect("JSON");
    let row = body["commands"]
        .as_array()
        .expect("commands")
        .iter()
        .find(|c| c["selector"] == "#fields-tbody")
        .unwrap_or_else(|| panic!("no new row: {body}"))
        .to_string();
    assert!(
        row.contains(&format!("/admin/structure/types/{kind}/fields/{name}/edit")),
        "{row}"
    );
}

/// The refusal of a type this host does not administer: JSON, and nothing
/// about the type.
fn type_not_found(answer: &Answer, kind: &str) {
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    let body: Value = serde_json::from_str(&answer.body).expect("a JSON refusal");
    assert_eq!(body["code"], "not_found", "{body}");
    assert!(!answer.body.contains(kind), "{body}");
}

/// A site's owner adds a field to the site's own type with the button: the
/// answer draws the row and the field is stored.
#[test]
fn an_owner_adds_a_field_with_the_button() {
    run_test(async {
        let a = seed_site("b659a").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type(&kind).await;

        let (token, build_id) = owner.field_form(&kind).await;
        let answer = owner.press_add_field(&token, &build_id, "by_owner").await;
        added(&answer, &kind, "by_owner");
        assert!(
            stored_fields(Some(&a), &kind)
                .await
                .contains(&"by_owner".to_string())
        );
    });
}

/// The same for a member who is no owner and holds `administer site item
/// types` by a role.
#[test]
fn a_member_who_administers_item_types_adds_a_field_with_the_button() {
    run_test(async {
        let a = seed_site("b659b").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type(&kind).await;
        site_roles::add_role(
            &app().db,
            &a.machine,
            "modeller",
            &["administer site item types"],
        )
        .await
        .expect("a role");
        person(&a, "alice", &["modeller"]).await;
        let member = Browser::sign_in(&a.host, "alice").await;

        let (token, build_id) = member.field_form(&kind).await;
        let answer = member.press_add_field(&token, &build_id, "by_member").await;
        added(&answer, &kind, "by_member");
        assert!(
            stored_fields(Some(&a), &kind)
                .await
                .contains(&"by_member".to_string())
        );
    });
}

/// A member without the permission is refused, whatever else is in order: a
/// valid token, and a form state of their own.
#[test]
fn a_member_without_the_permission_adds_no_field_with_the_button() {
    run_test(async {
        let a = seed_site("b659c").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type(&kind).await;
        let before = stored_fields(Some(&a), &kind).await;
        // A role that opens the admin and administers no item types.
        site_roles::add_role(
            &app().db,
            &a.machine,
            "clerk",
            &["access administration pages"],
        )
        .await
        .expect("a role");
        let alice = person(&a, "alice", &["clerk"]).await;
        let member = Browser::sign_in(&a.host, "alice").await;
        let (_, build_id) = owner.field_form(&kind).await;
        reseed_field_form(&build_id, alice.id, &kind).await;

        let page = member.page("/admin").await;
        let meta = page
            .split("name=\"csrf-token\"")
            .nth(1)
            .expect("a csrf meta tag");
        let token = attribute(meta, "content").expect("a token");
        let answer = member.press_add_field(&token, &build_id, "sneaky").await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
        assert!(
            answer.body.contains("administer site item types"),
            "refused for the permission: {}",
            answer.body
        );
        assert_eq!(stored_fields(Some(&a), &kind).await, before);
    });
}

/// The owner of sites A and B sends the state of A's field form to B's host,
/// with a token of B's: A's type is not found there and does not change.
///
/// An account belongs to one site, so this person has one on each and A's
/// state is first refused as somebody else's. The second press gives that
/// state to the account on B, so the type is all that is left to refuse.
#[test]
fn a_field_form_of_one_site_adds_nothing_from_another() {
    run_test(async {
        let a = seed_site("b659d").await;
        let b = seed_site("b659e").await;
        let on_a = Browser::sign_in(&a.host, "owner").await;
        let on_b = Browser::sign_in(&b.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        let other = format!("event_{}", suffix());
        on_a.add_type(&kind).await;
        on_b.add_type(&other).await;
        let before = stored_fields(Some(&a), &kind).await;

        let (_, build_id) = on_a.field_form(&kind).await;
        let (token, _) = on_b.field_form(&other).await;
        let answer = on_b.press_add_field(&token, &build_id, "sneaky").await;
        assert!(answer.body.contains("expired"), "{}", answer.body);
        assert_eq!(stored_fields(Some(&a), &kind).await, before);

        reseed_field_form(&build_id, b.owner, &kind).await;
        let (token, _) = on_b.field_form(&other).await;
        let answer = on_b.press_add_field(&token, &build_id, "sneaky").await;
        type_not_found(&answer, &kind);
        assert_eq!(stored_fields(Some(&a), &kind).await, before);
    });
}

/// The main site's own type is no more a site owner's by the button than by the
/// form, and a type every site has is changed on the owner's site alone. The
/// pages save no form state for the first, so it is seeded.
#[test]
fn the_button_adds_a_field_to_the_sites_types_alone() {
    run_test(async {
        let a = seed_site("b659f").await;
        let network = template("button").await;
        let shipped = network_type("shipped").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let own = format!("recipe_{}", suffix());
        owner.add_type(&own).await;
        let answer = owner
            .get(&format!("/admin/structure/types/{network}/fields"))
            .await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND);

        let (token, build_id) = owner.field_form(&shipped).await;
        let answer = owner.press_add_field(&token, &build_id, "ours").await;
        added(&answer, &shipped, "ours");
        assert_eq!(stored_fields(Some(&a), &shipped).await, ["ours"]);
        assert!(stored_fields(None, &shipped).await.is_empty());

        // A type nobody has is answered in the same words.
        let missing = format!("nothing_{}", suffix());
        let mut messages = Vec::new();
        for kind in [&network, &missing] {
            let (token, build_id) = owner.field_form(&own).await;
            reseed_field_form(&build_id, a.owner, kind).await;
            let answer = owner.press_add_field(&token, &build_id, "sneaky").await;
            type_not_found(&answer, kind);
            let body: Value = serde_json::from_str(&answer.body).unwrap();
            messages.push(body["message"].clone());
        }
        assert_eq!(messages[0], messages[1]);
        assert!(stored_fields(None, &network).await.is_empty());
    });
}

/// On the network host the button is still the network administrator's, for a
/// network type.
#[test]
fn a_network_administrator_adds_a_field_with_the_button() {
    run_test(async {
        let app = app();
        let kind = network_type("operator").await;
        let name = format!("b659_admin_{}", suffix());
        app.create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        let (db, account) = (app.db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(account)
                .execute(&db)
                .await;
        });
        let admin = Browser::sign_in(NETWORK_HOST, &name).await;
        let (token, build_id) = admin.field_form(&kind).await;
        let answer = admin.press_add_field(&token, &build_id, "by_admin").await;
        added(&answer, &kind, "by_admin");
        assert_eq!(stored_fields(None, &kind).await, ["by_admin"]);
    });
}

// ---------------------------------------------------------------------------
// The Field access screen (B660)
// ---------------------------------------------------------------------------

const ACCESS_FORM: &str = "field_access_form";
const OPERATIONS: [&str; 2] = ["view", "edit"];

fn access_page(kind: &str) -> String {
    format!("/admin/structure/types/{kind}/access")
}

/// The box "Anyone who can see the item" of a row.
fn anyone(field: &str, op: &str) -> String {
    format!("any__{field}__{op}")
}

/// The box of `role` in a row.
fn role_box(role: Uuid, field: &str, op: &str) -> String {
    format!("role__{role}__{field}__{op}")
}

/// Both rows of each of `fields` left open.
fn open_rows(fields: &[&str]) -> Vec<String> {
    fields
        .iter()
        .flat_map(|field| OPERATIONS.map(|op| anyone(field, op)))
        .collect()
}

/// The rule of `field` for `operation`: open when `roles` is `None`.
fn rule(field: &str, operation: &str, roles: Option<&[Uuid]>) -> Value {
    json!({
        "field": field,
        "operation": operation,
        "anyone": roles.is_none(),
        "roles": roles.unwrap_or_default(),
    })
}

/// The columns of the screen, without "Field" and "Anyone".
fn columns(html: &str) -> Vec<String> {
    html.split("<th scope=\"col\">")
        .skip(3)
        .filter_map(|rest| rest.split('<').next().map(str::to_string))
        .collect()
}

impl Browser {
    /// Add a content type of the site's own with the text fields `fields`.
    async fn add_type_with(&self, kind: &str, fields: &[&str]) {
        self.add_type(kind).await;
        let page = format!("/admin/structure/types/{kind}/fields");
        for field in fields {
            saved(
                &self
                    .submit(
                        &page,
                        &format!("manage_fields_{kind}"),
                        &format!("{page}/add"),
                        &format!("label={field}&name={field}&field_type=text_long"),
                    )
                    .await,
            );
        }
    }

    /// Save the Field access screen of `kind` with exactly `ticked` ticked.
    async fn save_access(&self, kind: &str, ticked: &[String]) -> Answer {
        let path = access_page(kind);
        let ticked: Vec<String> = ticked.iter().map(|name| format!("{name}=1")).collect();
        self.submit(&path, ACCESS_FORM, &path, &ticked.join("&"))
            .await
    }
}

/// Call `field_access_set` as the screen does, without the screen.
async fn set_access(tenant: Uuid, user: Uuid, kind: &str, rules: &[Value]) -> Result<(), String> {
    tenant_scope::scope(
        scope_of(tenant),
        tools::invoke(
            &app().state,
            &Principal::session(user),
            Channel::Form,
            "field_access_set",
            json!({ "content_type": kind, "rules": rules }),
            Mode::Execute,
        ),
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The stored settings of every type named `kind`, whoever owns it.
async fn stored_types(kind: &str) -> Vec<(Option<Uuid>, Value)> {
    sqlx::query_as(
        "SELECT NULL::uuid, settings FROM item_type WHERE type = $1 \
         UNION ALL SELECT tenant_id, settings FROM site_item_type WHERE type = $1 ORDER BY 1",
    )
    .bind(kind)
    .fetch_all(&app().db)
    .await
    .unwrap()
}

/// The limits stored on `field` of `site`'s own type `kind`.
async fn limits(site: &Site, kind: &str, field: &str) -> Value {
    let settings: Value = sqlx::query_scalar(
        "SELECT settings FROM site_item_type WHERE tenant_id = $1 AND type = $2",
    )
    .bind(site.tenant)
    .bind(kind)
    .fetch_one(&app().db)
    .await
    .unwrap();
    settings["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|f| f["field_name"] == field)
        .expect("the field")["settings"]["access"]
        .clone()
}

/// Every grant on a field of a type named `kind`, on any role there is: the
/// site of the role (`None` for the network's), the role, the permission.
async fn field_grants(kind: &str) -> Vec<(Option<Uuid>, Uuid, String)> {
    sqlx::query_as(
        "SELECT r.tenant_id, r.id, p.permission::text FROM role_permissions p \
         JOIN roles r ON r.id = p.role_id \
         WHERE starts_with(p.permission, 'view field ' || $1 || ' ') \
            OR starts_with(p.permission, 'edit field ' || $1 || ' ') \
         ORDER BY 1, 2, 3",
    )
    .bind(kind)
    .fetch_all(&app().db)
    .await
    .unwrap()
}

/// What `role` holds but `create {type} content`, which other tests' network
/// types come and go in, as [`site_grants`] says.
async fn steady(role: Uuid) -> Vec<String> {
    let mut held = held(role).await;
    held.retain(|p| !(p.starts_with("create ") && p.ends_with(" content")));
    held
}

/// Every grant of every role of the site `tenant`, but `create {type} content`
/// for a type other than Page: a new site's authors get one for each network
/// type another test has made by then, and lose it when that test ends.
async fn site_grants(tenant: Uuid) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT r.id, p.permission::text FROM role_permissions p \
         JOIN roles r ON r.id = p.role_id WHERE r.tenant_id = $1 \
           AND (p.permission NOT LIKE 'create % content' OR p.permission = 'create page content') \
         ORDER BY 1, 2",
    )
    .bind(tenant)
    .fetch_all(&app().db)
    .await
    .unwrap()
}

/// A role of the site with `permissions`; its id.
async fn site_role(site: &Site, name: &str, permissions: &[&str]) -> Uuid {
    site_roles::add_role(&app().db, &site.machine, name, permissions)
        .await
        .expect("a role");
    role_id(site, name).await
}

/// A published item of `kind` on `site`.
async fn published(site: &Site, kind: &str, title: &str, fields: Value) -> Uuid {
    tenant_scope::scope(
        scope_of(site.tenant),
        trovato_kernel::models::Item::create(
            &app().db,
            trovato_kernel::models::CreateItem {
                item_type: kind.to_string(),
                title: title.to_string(),
                author_id: site.owner,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(fields),
                stage_id: None,
                language: None,
                log: None,
            },
        ),
    )
    .await
    .expect("an item")
    .id
}

/// How many items of `kind` a listing on `site` finds by `words`.
async fn listed(site: &Site, kind: &str, words: &str) -> usize {
    use trovato_kernel::gather::GatherQueryBuilder;
    let definition = serde_json::from_value(json!({
        "base_table": "item",
        "item_type": kind,
        "filters": [{ "field": "search_vector", "operator": "full_text_search", "value": words }],
    }))
    .expect("a definition");
    tenant_scope::scope(scope_of(site.tenant), async {
        let sql = GatherQueryBuilder::new(definition, trovato_kernel::models::stage::LIVE_STAGE_ID)
            .with_viewer(Some(UserContext::anonymous()))
            .build(1, 20);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .fetch_all(&app().db)
            .await
            .expect("the listing runs")
            .len()
    })
    .await
}

fn field_permission(op: &str, kind: &str, field: &str) -> String {
    trovato_kernel::content::field_limits::permission(op, kind, field)
}

/// A site's owner opens the screen for the site's own type. Its columns are
/// that site's roles, without the two nobody edits, and no role of the
/// network or of another site.
#[test]
fn an_owner_opens_field_access_with_the_sites_own_roles() {
    run_test(async {
        let a = seed_site("b660a").await;
        let b = seed_site("b660b").await;
        let network = common::create_test_role(app(), &format!("b660net{}", suffix())).await;
        let theirs = site_role(&b, "theirs", &[]).await;
        let desk = site_role(&a, "desk", &[]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type_with(&kind, &["note"]).await;

        // The field list links to it.
        let list = owner
            .page(&format!("/admin/structure/types/{kind}/fields"))
            .await;
        assert!(list.contains(&format!("href=\"{}\"", access_page(&kind))));

        let html = owner.page(&access_page(&kind)).await;
        let expected: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, COALESCE(local_name, machine_name) FROM roles \
             WHERE tenant_id = $1 AND machine_name NOT IN ('owner', 'system')",
        )
        .bind(a.tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        let mut names: Vec<String> = expected.iter().map(|(_, name)| name.clone()).collect();
        let mut shown = columns(&html);
        names.sort();
        shown.sort();
        assert_eq!(shown, names);
        for (id, _) in &expected {
            assert!(html.contains(&role_box(*id, "note", "view")));
        }
        assert!(expected.iter().any(|(id, _)| *id == desk));
        for other in [
            network,
            theirs,
            role_id(&a, "owner").await,
            role_id(&a, "system").await,
        ] {
            assert!(!html.contains(&other.to_string()), "{other} has a column");
        }
        assert!(
            html.contains("The owner role always sees and changes every field."),
            "the page says what owners hold"
        );
    });
}

/// The owner limits a field to one of the site's roles. Its member sees the
/// field, a member without it and a visitor do not, and the owner still does.
#[test]
fn an_owner_limits_a_field_to_a_role_of_the_site() {
    run_test(async {
        let a = seed_site("b660c").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type_with(&kind, &["note", "budget"]).await;
        let desk = site_role(&a, "desk", &[]).await;
        site_role(&a, "clerk", &[]).await;
        person(&a, "alice", &["desk"]).await;
        person(&a, "carol", &["clerk"]).await;
        let item = published(
            &a,
            &kind,
            "Pesto",
            json!({ "note": "opennoteword", "budget": "secretbudgetword" }),
        )
        .await;
        let page = format!("/item/{item}");
        let with = Browser::sign_in(&a.host, "alice").await;
        let without = Browser::sign_in(&a.host, "carol").await;
        let visitor = Browser::anonymous(&a.host);
        // Open, everyone sees it: what follows is the limit's doing.
        for browser in [&owner, &with, &without, &visitor] {
            assert!(browser.page(&page).await.contains("secretbudgetword"));
        }

        let mut ticked = open_rows(&["note"]);
        ticked.extend(OPERATIONS.map(|op| role_box(desk, "budget", op)));
        saved(&owner.save_access(&kind, &ticked).await);
        assert_eq!(
            limits(&a, &kind, "budget").await,
            json!({ "view": true, "edit": true })
        );
        assert!(limits(&a, &kind, "note").await.is_null());
        assert_eq!(
            held(desk).await,
            [
                field_permission("edit", &kind, "budget"),
                field_permission("view", &kind, "budget"),
            ]
        );
        for (who, browser, sees) in [
            ("owner", &owner, true),
            ("a member with the role", &with, true),
            ("a member without it", &without, false),
            ("a visitor", &visitor, false),
        ] {
            let html = browser.page(&page).await;
            assert!(html.contains("opennoteword"), "{who}");
            assert_eq!(html.contains("secretbudgetword"), sees, "{who}");
        }
        // The screen shows what was saved, and the event names the owner.
        let html = owner.page(&access_page(&kind)).await;
        let at = html.find(&role_box(desk, "budget", "view")).unwrap();
        assert!(html[at..at + html[at..].find('>').unwrap()].contains(" checked"));
        let by: Option<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM tool_invocation WHERE tool = 'field_access_set' AND user_id = $1",
        )
        .bind(a.owner)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(by, Some(a.owner));

        // Limited to no role, it is the owners' alone.
        saved(&owner.save_access(&kind, &open_rows(&["note"])).await);
        assert!(held(desk).await.is_empty());
        assert!(!with.page(&page).await.contains("secretbudgetword"));
        assert!(owner.page(&page).await.contains("secretbudgetword"));
    });
}

/// A field limited to see is not found by its words, nor shown in a search
/// result: also the long text field, which search knows by name.
#[test]
fn a_field_an_owner_limits_is_not_found_by_searching() {
    run_test(async {
        let a = seed_site("b660d").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type_with(&kind, &["body"]).await;
        published(
            &a,
            &kind,
            "Pestotitle",
            json!({ "body": { "value": "lanternbody words", "format": "plain_text" } }),
        )
        .await;
        let visitor = Browser::anonymous(&a.host);
        let found = visitor.page("/search?q=lanternbody").await;
        assert!(found.contains("Pestotitle"), "an open body is searched");
        assert_eq!(listed(&a, &kind, "lanternbody").await, 1);

        saved(&owner.save_access(&kind, &[]).await);
        let found = visitor.page("/search?q=lanternbody").await;
        assert!(!found.contains("Pestotitle"), "found by a limited body");
        let found = visitor.page("/search?q=pestotitle").await;
        assert!(found.contains("Pestotitle"), "still found by its title");
        assert!(!found.contains("lanternbody"), "shown in the result");
        // Leaving out a word must not tell whether the body holds it.
        let found = visitor.page("/search?q=pestotitle+-lanternbody").await;
        assert!(found.contains("Pestotitle"), "a hidden word excluded it");
        // A listing with a full text filter reads the same words.
        assert_eq!(listed(&a, &kind, "lanternbody").await, 0);
        assert_eq!(listed(&a, &kind, "pestotitle").await, 1);
    });
}

/// A member whose role administers item types opens the screen, saves a row
/// whose access they hold and is refused on one they do not hold.
#[test]
fn a_member_gives_only_the_field_access_they_hold() {
    run_test(async {
        let a = seed_site("b660e").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type_with(&kind, &["note", "budget"]).await;
        let grants = OPERATIONS
            .map(|op| trovato_kernel::content::field_limits::permission(op, &kind, "note"));
        site_role(
            &a,
            "modeller",
            &["administer site item types", &grants[0], &grants[1]],
        )
        .await;
        let desk = site_role(&a, "desk", &[]).await;
        let alice = person(&a, "alice", &["modeller"]).await;
        let member = Browser::sign_in(&a.host, "alice").await;

        let mut held_row = open_rows(&["budget"]);
        held_row.extend(OPERATIONS.map(|op| role_box(desk, "note", op)));
        saved(&member.save_access(&kind, &held_row).await);
        let mut expected = grants.to_vec();
        expected.sort();
        assert_eq!(held(desk).await, expected);

        let before = (stored_types(&kind).await, field_grants(&kind).await);
        let mut not_held: Vec<String> = OPERATIONS
            .iter()
            .flat_map(|op| [role_box(desk, "note", op), role_box(desk, "budget", op)])
            .collect();
        not_held.sort();
        let answer = member.save_access(&kind, &not_held).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(answer.body.contains("you do not have that"));
        let refused = set_access(
            a.tenant,
            alice.id,
            &kind,
            &[
                rule("budget", "view", Some(&[desk])),
                rule("budget", "edit", Some(&[desk])),
            ],
        )
        .await
        .expect_err("the tool refuses it");
        assert!(refused.contains("do not have that access"), "{refused}");
        assert_eq!(
            (stored_types(&kind).await, field_grants(&kind).await),
            before
        );
    });
}

/// A member without the permission is refused by the screen and the tool.
#[test]
fn a_member_without_the_permission_sets_no_field_access() {
    run_test(async {
        let a = seed_site("b660f").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type_with(&kind, &["note"]).await;
        let clerk = site_role(&a, "clerk", &["access administration pages"]).await;
        let alice = person(&a, "alice", &["clerk"]).await;
        let member = Browser::sign_in(&a.host, "alice").await;
        let before = (stored_types(&kind).await, field_grants(&kind).await);

        let path = access_page(&kind);
        assert_eq!(member.get(&path).await.status, StatusCode::FORBIDDEN);
        let body = format!("{}=1", role_box(clerk, "note", "view"));
        assert_eq!(member.post(&path, body).await.status, StatusCode::FORBIDDEN);
        let refused = set_access(
            a.tenant,
            alice.id,
            &kind,
            &[rule("note", "edit", Some(&[clerk]))],
        )
        .await
        .expect_err("the tool refuses it");
        assert!(refused.contains("administer site item types"), "{refused}");
        assert_eq!(
            (stored_types(&kind).await, field_grants(&kind).await),
            before
        );
    });
}

/// A type of the main site's own and one of another site are not found on the
/// site's host, by the screen, by the tool and by a proposal, in the words a type
/// nobody has gets.
#[test]
fn field_access_finds_only_the_sites_own_types() {
    run_test(async {
        let a = seed_site("b660g").await;
        let b = seed_site("b660h").await;
        let network = template("access").await;
        app()
            .state
            .content_types()
            .add_field(&network, "note", "Note", "text_long")
            .await
            .expect("a field");
        let theirs = format!("event_{}", suffix());
        Browser::sign_in(&b.host, "owner")
            .await
            .add_type_with(&theirs, &["note"])
            .await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let own = format!("recipe_{}", suffix());
        owner.add_type_with(&own, &["note"]).await;
        let desk = site_role(&a, "desk", &[]).await;
        let agent = Agent::new(a.tenant, a.owner).await;
        let missing = format!("nothing_{}", suffix());

        // A site another test makes meanwhile is given a copy of the template.
        let stored = async |kind: &str| {
            let mut types = stored_types(kind).await;
            types.retain(|(site, _)| site.is_none_or(|site| site == a.tenant || site == b.tenant));
            types
        };
        for kind in [&network, &theirs, &missing] {
            let before = (stored(kind).await, field_grants(kind).await);
            let path = access_page(kind);
            assert_eq!(owner.get(&path).await.status, StatusCode::NOT_FOUND);
            // The post carries a good token and form, of the site's own type.
            let html = owner.page(&access_page(&own)).await;
            let body = format!(
                "{}&{}=1",
                form_fields(&html, ACCESS_FORM),
                role_box(desk, "note", "view")
            );
            assert_eq!(owner.post(&path, body).await.status, StatusCode::NOT_FOUND);
            let rules = [rule("note", "edit", Some(&[desk]))];
            let expected = format!("content type not found: {kind}");
            let refused = set_access(a.tenant, a.owner, kind, &rules)
                .await
                .expect_err("the tool refuses it");
            assert!(refused.contains(&expected), "{refused}");
            let refused = agent
                .call(
                    "field_access_set",
                    json!({ "content_type": kind, "rules": rules }),
                )
                .await
                .expect_err("no proposal is described");
            assert!(refused.contains(&expected), "{refused}");
            assert_eq!((stored(kind).await, field_grants(kind).await), before);
        }
        let proposals: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM tool_proposal WHERE user_id = $1")
                .bind(a.owner)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(proposals, 0, "a refused call stores no proposal");
        assert!(held(desk).await.is_empty());
    });
}

/// A save that names a role of the network, of another site, or one of the
/// site's two that nobody edits is refused as naming no role, and writes
/// nothing.
#[test]
fn field_access_takes_no_role_from_elsewhere() {
    run_test(async {
        let a = seed_site("b660i").await;
        let b = seed_site("b660j").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let kind = format!("recipe_{}", suffix());
        owner.add_type_with(&kind, &["note"]).await;
        let network = common::create_test_role(app(), &format!("b660net{}", suffix())).await;
        let theirs = site_role(&b, "theirs", &[]).await;
        for role in [
            network,
            theirs,
            role_id(&a, "owner").await,
            role_id(&a, "system").await,
        ] {
            let before = (
                stored_types(&kind).await,
                field_grants(&kind).await,
                steady(role).await,
            );
            let ticked = OPERATIONS.map(|op| role_box(role, "note", op));
            let answer = owner.save_access(&kind, &ticked).await;
            assert_eq!(
                answer.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                answer.body
            );
            assert!(
                answer.body.contains("no such role on this site"),
                "{}",
                answer.body
            );
            let refused = set_access(
                a.tenant,
                a.owner,
                &kind,
                &OPERATIONS.map(|op| rule("note", op, Some(&[role]))),
            )
            .await
            .expect_err("the tool refuses it");
            assert!(refused.contains(&format!("no role {role}")), "{refused}");
            assert_eq!(
                (
                    stored_types(&kind).await,
                    field_grants(&kind).await,
                    steady(role).await
                ),
                before
            );
        }
    });
}

/// An owner's save leaves every grant of the network's roles and of another
/// site's as it was, those under the same names included.
#[test]
fn an_owners_save_changes_no_role_of_anywhere_else() {
    run_test(async {
        let a = seed_site("b660k").await;
        let b = seed_site("b660l").await;
        let kind = format!("shared_{}", suffix());
        for site in [&a, &b] {
            Browser::sign_in(&site.host, "owner")
                .await
                .add_type_with(&kind, &["note", "budget"])
                .await;
        }
        // Roles elsewhere that hold what the save takes away.
        let names: Vec<String> = ["note", "budget"]
            .iter()
            .flat_map(|field| OPERATIONS.map(|op| field_permission(op, &kind, field)))
            .collect();
        let network = common::create_test_role(app(), &format!("b660net{}", suffix())).await;
        for name in names.iter().map(String::as_str).chain(["access content"]) {
            app()
                .state
                .roles()
                .add_permission(network, name)
                .await
                .unwrap();
        }
        let given: Vec<&str> = names.iter().map(String::as_str).collect();
        site_role(&b, "desk", &given).await;
        let desk = site_role(&a, "desk", &given).await;
        let clerk = site_role(&a, "clerk", &["access content"]).await;

        // Other tests make network roles meanwhile, so of those this test
        // does not own it compares the grants on this type: all a save names.
        // Every role of every place but `a` is compared, but the copies of
        // `network` that other tests' sites made meanwhile take (S4), which
        // come and go with those sites: one statement, so one snapshot.
        let elsewhere = async || {
            let grants: Vec<(Option<Uuid>, Uuid, String)> = sqlx::query_as(
                "SELECT r.tenant_id, r.id, p.permission::text FROM role_permissions p \
                 JOIN roles r ON r.id = p.role_id \
                 WHERE (starts_with(p.permission, 'view field ' || $1 || ' ') \
                        OR starts_with(p.permission, 'edit field ' || $1 || ' ')) \
                   AND r.tenant_id IS DISTINCT FROM $2 \
                   AND NOT EXISTS (SELECT 1 FROM template_origin o \
                       JOIN roles n ON n.tenant_id IS NULL AND n.machine_name = o.template_id \
                       WHERE o.kind = 'role' AND o.role_id = r.id AND n.id = $3) \
                 ORDER BY 1, 2, 3",
            )
            .bind(&kind)
            .bind(a.tenant)
            .bind(network)
            .fetch_all(&app().db)
            .await
            .unwrap();
            (grants, held(network).await, site_grants(b.tenant).await)
        };
        let before = elsewhere().await;
        assert_eq!(before.0.len(), 8);
        let owner = Browser::sign_in(&a.host, "owner").await;
        let ticked: Vec<String> = ["note", "budget"]
            .iter()
            .flat_map(|field| OPERATIONS.map(|op| role_box(clerk, field, op)))
            .collect();
        saved(&owner.save_access(&kind, &ticked).await);
        assert!(held(desk).await.is_empty());
        assert_eq!(held(clerk).await.len(), 5);
        assert_eq!(elsewhere().await, before);
        assert!(limits(&b, &kind, "note").await.is_null());
    });
}

/// Deleting a field of a site's own type, and then the type, takes the grants
/// of that site's roles and leaves the network's and another site's.
#[test]
fn a_deleted_field_leaves_the_grants_of_other_sites() {
    run_test(async {
        let app = app();
        let a = seed_site("b660m").await;
        let b = seed_site("b660n").await;
        let kind = format!("shared_{}", suffix());
        let network = common::create_test_role(app, &format!("b660net{}", suffix())).await;
        let mut desks = Vec::new();
        for site in [&a, &b] {
            let owner = Browser::sign_in(&site.host, "owner").await;
            owner.add_type_with(&kind, &["note", "budget"]).await;
            let desk = site_role(site, "desk", &[]).await;
            desks.push(desk);
            // The grants are there however the limits came to be set.
            for field in ["note", "budget"] {
                for op in OPERATIONS {
                    site_role(site, "desk", &[&field_permission(op, &kind, field)]).await;
                }
            }
            tenant_scope::scope(
                scope_of(site.tenant),
                app.state.content_types().set_field_limits(
                    &kind,
                    &["note", "budget"].map(|field| {
                        (
                            field.to_string(),
                            trovato_kernel::content::field_limits::FieldLimits {
                                view: true,
                                edit: true,
                            },
                        )
                    }),
                ),
            )
            .await
            .expect("limit the fields");
        }
        // The database lets no network type share a site type's name, so the
        // network's part is a role that holds the same grants.
        for field in ["note", "budget"] {
            for op in OPERATIONS {
                app.state
                    .roles()
                    .add_permission(network, &field_permission(op, &kind, field))
                    .await
                    .unwrap();
            }
        }
        let all = held(network).await;
        assert_eq!(all.len(), 4);

        let owner = Browser::sign_in(&a.host, "owner").await;
        let path = format!("/admin/structure/types/{kind}/fields/note/delete");
        saved(&owner.submit(&path, "field_delete_form", &path, "").await);
        assert_eq!(
            held(desks[0]).await,
            ["edit", "view"].map(|op| field_permission(op, &kind, "budget"))
        );
        assert_eq!(held(desks[1]).await, all, "B's grants");
        assert_eq!(held(network).await, all, "the network's grants");

        let gone = tenant_scope::scope(
            scope_of(a.tenant),
            app.config_storage().delete("item_type", &kind),
        )
        .await
        .unwrap();
        assert!(gone, "the type was deleted");
        assert!(held(desks[0]).await.is_empty());
        assert_eq!(held(desks[1]).await, all, "B's grants");
        assert_eq!(held(network).await, all, "the network's grants");
        assert_eq!(
            limits(&b, &kind, "note").await,
            json!({ "view": true, "edit": true })
        );
    });
}

/// On the network host the screen is the network administrator's, for any
/// type, over the network's roles. A field deleted there takes its grants
/// from the network's roles; a site's type is the site's, and so are the
/// grants of its fields.
#[test]
fn a_network_administrator_sets_field_access_as_before() {
    run_test(async {
        let app = app();
        let kind = network_type("fields").await;
        for field in ["note", "budget"] {
            app.state
                .content_types()
                .add_field(&kind, field, field, "text_long")
                .await
                .expect("a field");
        }
        let crew = common::create_test_role(app, &format!("b660net{}", suffix())).await;
        let a = seed_site("b660o").await;
        let view = field_permission("view", &kind, "note");
        let desk = site_role(&a, "desk", &[&view]).await;
        let name = format!("b660_admin_{}", suffix());
        app.create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        let (db, account) = (app.db.clone(), name.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE name = $1)",
                "DELETE FROM users WHERE name = $1",
            ] {
                let _ = sqlx::query(sql).bind(&account).execute(&db).await;
            }
        });
        let admin = Browser::sign_in(NETWORK_HOST, &name).await;

        let html = admin.page(&access_page(&kind)).await;
        assert!(html.contains(&role_box(crew, "note", "view")));
        assert!(!html.contains(&desk.to_string()), "a site's role");
        assert!(html.contains("Administrators can always see and change every field."));
        assert!(!html.contains("The owner role always"));
        let mut ticked = open_rows(&["budget"]);
        ticked.extend(OPERATIONS.map(|op| role_box(crew, "note", op)));
        saved(&admin.save_access(&kind, &ticked).await);
        assert_eq!(
            held(crew).await,
            ["edit", "view"].map(|op| field_permission(op, &kind, "note"))
        );
        assert_eq!(
            held(desk).await,
            std::slice::from_ref(&view),
            "not the screen's to change"
        );

        let path = format!("/admin/structure/types/{kind}/fields/note/delete");
        saved(&admin.submit(&path, "field_delete_form", &path, "").await);
        assert!(held(crew).await.is_empty());
        assert_eq!(held(desk).await, [view], "the site's own");
    });
}
