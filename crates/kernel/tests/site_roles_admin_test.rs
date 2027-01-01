#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's owner manages the site's own roles and permissions (BG145).
//!
//! On a site's own host `/admin/people/roles` and `/admin/people/permissions`
//! are open to holders of `administer site members`, over that site's roles
//! alone, and the role tools do the same through MCP. A role of another site
//! or of the network answers like one that does not exist, nobody grants what
//! they do not hold, and a site's `owner` role can never lose the way back
//! in.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app, once for every
//! test here, and removes every site, account and role it makes.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use trovato_kernel::auth_scope::TokenGrant;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::models::role::well_known::AUTHENTICATED_ROLE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateUser, Role, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError, proposals};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg145-roles.invalid";
const BASE_DOMAIN: &str = "bg145-roles.invalid";
const PASSWORD: &str = "test-password-123";

const ROLES: &str = "/admin/people/roles";
const ADD: &str = "/admin/people/roles/add";
const GRID: &str = "/admin/people/permissions";
const ROLE_FORM: &str = "role_form";
const DELETE_FORM: &str = "role_delete_form";
const GRID_FORM: &str = "permissions_form";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_rate_limits(|config| {
                config.database_max_connections = 8;
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some(NETWORK_HOST.to_string());
                config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                config.site_url = format!("https://{NETWORK_HOST}");
            }))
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
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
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

/// A network account, removed when the test ends.
async fn network_account(tag: &str, admin: bool) -> User {
    let app = app();
    let name = common::username(tag);
    let mail = format!("{name}@{BASE_DOMAIN}");
    if admin {
        app.create_test_admin(&name, PASSWORD, &mail).await;
    } else {
        app.create_test_user(&name, PASSWORD, &mail).await;
    }
    let user = User::find_by_name(&app.db, &name)
        .await
        .unwrap()
        .expect("the account exists");
    let (db, id) = (app.db.clone(), user.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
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

async fn roles_of(site: &Site, user: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT r.machine_name FROM user_tenant_role utr JOIN roles r ON r.id = utr.role_id \
         WHERE utr.tenant_id = $1 AND utr.user_id = $2 ORDER BY r.machine_name",
    )
    .bind(site.tenant)
    .bind(user)
    .fetch_all(&app().db)
    .await
    .expect("the account's roles")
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
        let response = app()
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("x-forwarded-for", &self.ip)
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

    /// Open `page` and post its form `form_id` to `action` with `fields`.
    async fn submit(&self, page: &str, form_id: &str, action: &str, fields: &str) -> Answer {
        let html = self.page(page).await;
        let mut body = form_fields(&html, form_id);
        // What a browser sends of the form as drawn: the second factor box
        // when it is ticked, as it starts on a new role (B676).
        if form_id == ROLE_FORM && factor_ticked(&html) {
            body.push_str("&requires_second_factor=1");
        }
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

/// Run the `trovato` binary: its exit code and everything it printed.
async fn cli(args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run trovato");
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// `html` without what differs on every answer: the id asked for and the
/// page's own CSRF token.
fn comparable(html: &str, id: Uuid) -> String {
    let html = html.replace(&id.to_string(), "ID");
    let marker = r#"name="csrf-token" content=""#;
    match html.split_once(marker) {
        Some((before, rest)) => {
            let after = rest.split_once('"').map_or("", |(_, after)| after);
            let token = &rest[..rest.len() - after.len()];
            format!(
                "{before}{}",
                after.replace(token.trim_end_matches('"'), "TOKEN")
            )
        }
        None => html,
    }
}

/// The role as it is stored: its names and what it holds, `None` when it is
/// not there.
async fn stored(id: Uuid) -> Option<(String, String, Vec<String>)> {
    let (machine, label): (String, String) =
        sqlx::query_as("SELECT machine_name, COALESCE(local_name, name) FROM roles WHERE id = $1")
            .bind(id)
            .fetch_optional(&app().db)
            .await
            .expect("read the role")?;
    let mut held = Role::get_permissions(&app().db, id).await.unwrap();
    held.sort();
    Some((machine, label, held))
}

async fn held(id: Uuid) -> Vec<String> {
    stored(id).await.expect("the role is there").2
}

/// The security events recorded about the role `id`, oldest first: the kind
/// and the details without the role's id.
async fn events(id: Uuid) -> Vec<(String, Value)> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT kind, details FROM security_audit_log WHERE details->>'role_id' = $1 ORDER BY id",
    )
    .bind(id.to_string())
    .fetch_all(&app().db)
    .await
    .expect("read the events");
    rows.into_iter()
        .map(|(kind, mut details)| {
            details.as_object_mut().unwrap().remove("role_id");
            (kind, details)
        })
        .collect()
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

fn box_of(html: &str, permission: &str) -> GridBox {
    boxes(html)
        .into_iter()
        .find(|b| b.name == permission)
        .unwrap_or_else(|| panic!("no box for {permission:?}"))
}

/// The body a browser posts for the role's page with `ticked` and `unticked`
/// changed: every enabled box as it is shown otherwise, no disabled one, and
/// the hidden fields.
fn grid_body(html: &str, ticked: &[&str], unticked: &[&str]) -> String {
    let mut body = form_fields(html, GRID_FORM);
    for (at, _) in html.match_indices("<input type=\"") {
        let tag = &html[at..at + html[at..].find('>').unwrap()];
        if attribute(tag, "form").as_deref() != Some(GRID_FORM) || tag.contains(" disabled") {
            continue;
        }
        let name = attribute(tag, "name").unwrap();
        let value = attribute(tag, "value").unwrap_or_default();
        let on = match (tag.contains("type=\"checkbox\""), permission_of(html, tag)) {
            (true, Some(p)) if ticked.contains(&p.as_str()) => true,
            (true, Some(p)) if unticked.contains(&p.as_str()) => false,
            (true, _) => tag.contains(" checked"),
            (false, _) => true,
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

    async fn rename(&self, role: Uuid, label: &str) -> Answer {
        let path = format!("{ROLES}/{role}/edit");
        self.submit(&path, ROLE_FORM, &path, &format!("name={}", enc(label)))
            .await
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
}

impl Agent {
    async fn new(tenant: Uuid, user: Uuid) -> Self {
        let (token, _) = ApiToken::create(&app().db, user, "bg145", &TokenGrant::full())
            .await
            .expect("a token");
        Self {
            tenant,
            user,
            principal: Principal::api_token(user, token.id),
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

    /// The tool's own error, for a call that is refused before a proposal.
    async fn refused(&self, tool: &str, input: Value) -> ToolError {
        tenant_scope::scope(
            scope_of(self.tenant),
            tools::invoke(
                &app().state,
                &self.principal,
                Channel::Mcp,
                tool,
                input.clone(),
                Mode::Execute,
            ),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("{tool} {input} was not refused"))
    }
}

fn set_input(role: Uuid, within: &[&str], wanted: &[&str]) -> Value {
    json!({ "roles": [{ "id": role, "permissions": wanted }], "within": within })
}

// ---------------------------------------------------------------------------
// What an owner can do
// ---------------------------------------------------------------------------

/// A's owner adds a role, gives it to a member, grants, renames, revokes and
/// deletes it. The member's access follows on the next request, and their
/// account and other role stay.
#[test]
fn an_owner_manages_a_role_of_their_own_site_from_start_to_end() {
    run_test(async {
        let a = seed_site("bg145a").await;
        let alice = person(&a, "alice", &["author"]).await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let member = Browser::sign_in(&a.host, "alice").await;
        let members = "/admin/people";

        // The menu and the account form lead there.
        let dashboard = owner.page("/admin").await;
        for path in [ROLES, GRID] {
            assert!(dashboard.contains(&format!(r#"href="{path}""#)), "{path}");
        }
        assert!(
            owner
                .page("/admin/people/add")
                .await
                .contains(&format!(r#"<p><a href="{GRID}">"#))
        );

        let desk = owner.add_role(&a, "  Front desk ", "front_desk").await;
        assert_eq!(
            stored(desk).await.unwrap(),
            ("front_desk".into(), "Front desk".into(), vec![])
        );
        // With no machine name, one is made from the label.
        saved(
            &owner
                .submit(ADD, ROLE_FORM, ADD, "name=Night+shift&machine_name=")
                .await,
        );
        role_id(&a, "night_shift").await;

        let edit = format!("/admin/people/{}/edit", alice.id);
        let author = role_id(&a, "author").await;
        let fields = format!(
            "name=alice&mail={}&display_name=&status=1&role_{author}=1&role_{desk}=1",
            enc(&alice.mail)
        );
        saved(&owner.submit(&edit, "user_form", &edit, &fields).await);
        assert_eq!(roles_of(&a, alice.id).await, ["author", "front_desk"]);
        assert_eq!(member.get(members).await.status, StatusCode::FORBIDDEN);

        let grants = ["access administration pages", "administer site members"];
        saved(&owner.set(desk, &grants, &[]).await);
        assert_eq!(held(desk).await, grants);
        assert_eq!(member.get(members).await.status, StatusCode::OK);

        // The list: its label, its machine name, one member, two permissions.
        let list = owner.page(ROLES).await;
        assert!(list.contains("Front desk") && list.contains("<code>front_desk</code>"));
        let row = &list[list.find("<code>front_desk</code>").unwrap()..];
        let row = &row[..row.find("</tr>").unwrap()];
        assert!(row.contains(">2</a>") && row.contains(">1</td>"), "{row}");

        saved(&owner.rename(desk, "Reception").await);
        let (machine, label, _) = stored(desk).await.unwrap();
        assert_eq!(
            (machine.as_str(), label.as_str()),
            ("front_desk", "Reception")
        );
        assert_eq!(member.get(members).await.status, StatusCode::OK);

        saved(&owner.set(desk, &[], &["administer site members"]).await);
        assert_eq!(held(desk).await, ["access administration pages"]);
        assert_eq!(member.get(members).await.status, StatusCode::FORBIDDEN);
        assert_eq!(member.get("/admin").await.status, StatusCode::OK);

        let delete = format!("{ROLES}/{desk}/delete");
        let confirm = owner.page(&delete).await;
        assert!(
            confirm.contains("Reception") && confirm.contains("1 user(s) hold it"),
            "{confirm}"
        );
        saved(&owner.submit(&delete, DELETE_FORM, &delete, "").await);
        assert!(stored(desk).await.is_none());
        assert_eq!(member.get("/admin").await.status, StatusCode::FORBIDDEN);
        assert_eq!(roles_of(&a, alice.id).await, ["author"]);

        let kinds: Vec<String> = events(desk)
            .await
            .into_iter()
            .map(|(kind, _)| kind)
            .collect();
        assert_eq!(
            kinds,
            [
                "role.created",
                "user.roles_changed",
                "role.permissions_changed",
                "role.changed",
                "role.permissions_changed",
                "role.deleted",
            ]
        );
    });
}

/// The same change made on the screen, by the tool over MCP and, where it has
/// one, by the command line stores the same role and writes the same events.
#[test]
fn the_screen_the_tool_and_the_command_line_do_the_same() {
    run_test(async {
        let a = seed_site("bg145b").await;
        let b = seed_site("bg145c").await;
        let c = seed_site("bg145d").await;
        let grants = ["access content", "access files"];

        let owner = Browser::sign_in(&a.host, "owner").await;
        let on_a = owner.add_role(&a, "Desk", "desk").await;
        saved(&owner.set(on_a, &grants, &[]).await);
        saved(&owner.set(on_a, &[], &["access content"]).await);

        let agent = Agent::new(b.tenant, b.owner).await;
        agent
            .call(
                "role_create",
                json!({ "label": "Desk", "machine_name": "desk" }),
            )
            .await
            .unwrap();
        let on_b = role_id(&b, "desk").await;
        agent
            .call("role_permissions_set", set_input(on_b, &grants, &grants))
            .await
            .unwrap();
        agent
            .call(
                "role_permissions_set",
                set_input(on_b, &["access content"], &[]),
            )
            .await
            .unwrap();
        let listed = agent.call("role_list", json!({})).await.unwrap();
        let desk = listed["roles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["machine_name"] == "desk")
            .unwrap()
            .clone();
        assert_eq!(desk["label"], "Desk");
        assert_eq!(desk["members"], 0);
        assert_eq!(desk["permissions"], json!(["access files"]));
        assert!(!listed.to_string().contains("is_admin"), "{listed}");

        assert_eq!(stored(on_a).await, stored(on_b).await);

        // The command line names a role by its machine name, so its label
        // starts as the same text.
        let add = ["site", "role", "add", &c.machine, "desk"];
        let taken: Vec<&str> = grants.iter().flat_map(|p| ["--permission", *p]).collect();
        let (code, out) = cli(&[&add[..], &taken[..]].concat()).await;
        assert_eq!(code, Some(0), "{out}");
        let on_c = role_id(&c, "desk").await;
        let remove = [
            "site",
            "role",
            "remove",
            &c.machine,
            "desk",
            "--permission",
            "access content",
        ];
        let (code, out) = cli(&remove).await;
        assert_eq!(code, Some(0), "{out}");
        assert_eq!(held(on_a).await, held(on_c).await);

        for (role, browser) in [(on_a, true), (on_b, false)] {
            if browser {
                saved(&owner.rename(role, "Reception").await);
                let delete = format!("{ROLES}/{role}/delete");
                saved(&owner.submit(&delete, DELETE_FORM, &delete, "").await);
            } else {
                agent
                    .call("role_update", json!({ "id": role, "label": "Reception" }))
                    .await
                    .unwrap();
                without_second_factor(role).await;
                agent
                    .call("role_delete", json!({ "id": role }))
                    .await
                    .unwrap();
            }
        }
        let (code, out) = cli(&remove[..5]).await;
        assert_eq!(code, Some(0), "{out}");

        let screen = events(on_a).await;
        assert_eq!(screen.len(), 5, "{screen:?}");
        assert_eq!(screen, events(on_b).await);
        // The same kinds and grants, but no rename, which it cannot do.
        let mut expected = screen;
        expected.remove(3);
        for (_, details) in &mut expected {
            details["role"] = json!("desk");
        }
        assert_eq!(expected, events(on_c).await);

        // Who did it is recorded on both.
        for (role, site) in [(on_a, &a), (on_b, &b)] {
            let others: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM security_audit_log WHERE details->>'role_id' = $1 \
                 AND actor_id IS DISTINCT FROM $2",
            )
            .bind(role.to_string())
            .bind(site.owner)
            .fetch_one(&app().db)
            .await
            .unwrap();
            assert_eq!(others, 0);
        }
    });
}

// ---------------------------------------------------------------------------
// What stays out of reach
// ---------------------------------------------------------------------------

/// A role of B or of the network answers on every route and tool as one that
/// does not exist, and nothing changes.
#[test]
fn a_role_of_another_site_or_the_network_answers_like_no_role() {
    run_test(async {
        let a = seed_site("bg145e").await;
        let b = seed_site("bg145f").await;
        site_roles::add_role(&app().db, &b.machine, "secret_desk", &["access content"])
            .await
            .unwrap();
        let theirs = role_id(&b, "secret_desk").await;
        let network = Role::create(&app().db, &format!("bg145 network {}", suffix()))
            .await
            .unwrap();
        common::track_test_role(&app().db, network.id);
        let owner = Browser::sign_in(&a.host, "owner").await;
        let agent = Agent::new(a.tenant, a.owner).await;
        let own = owner.add_role(&a, "Own", "own").await;

        let list = owner.page(ROLES).await;
        let grid = owner.page(GRID).await;
        let tool = agent
            .call("role_list", json!({}))
            .await
            .unwrap()
            .to_string();
        for page in [&list, &grid, &tool] {
            assert!(page.contains(&own.to_string()));
            for id in [theirs, network.id, AUTHENTICATED_ROLE_ID] {
                assert!(!page.contains(&id.to_string()));
            }
            assert!(!page.contains("secret_desk") && !page.contains(&network.name));
        }

        let foreign = [
            theirs,
            role_id(&b, "owner").await,
            network.id,
            AUTHENTICATED_ROLE_ID,
            Uuid::nil(),
        ];
        let mut before = Vec::new();
        for id in foreign {
            before.push(stored(id).await);
        }
        let nobody = Uuid::now_v7();
        for what in ["edit", "delete", "grid"] {
            let mut answers = Vec::new();
            for id in [nobody].into_iter().chain(foreign) {
                let (shown, posted) = match what {
                    "grid" => (
                        owner.get(&grid_of(id)).await,
                        forged_grid(&owner, own, id, &["access content"], &[]).await,
                    ),
                    _ => {
                        let form = if what == "edit" {
                            ROLE_FORM
                        } else {
                            DELETE_FORM
                        };
                        let page = owner.page(&format!("{ROLES}/{own}/{what}")).await;
                        let path = format!("{ROLES}/{id}/{what}");
                        (
                            owner.get(&path).await,
                            owner
                                .post(&path, format!("{}&name=Mine", form_fields(&page, form)))
                                .await,
                        )
                    }
                };
                answers.push((
                    shown.status,
                    comparable(&shown.body, id),
                    posted.status,
                    comparable(&posted.body, id),
                ));
            }
            assert_eq!(answers[0].0, StatusCode::NOT_FOUND, "{what}");
            assert_eq!(answers[0].2, StatusCode::NOT_FOUND, "{what}");
            for answer in &answers[1..] {
                assert_eq!(answer, &answers[0], "{what}");
            }
        }
        for (tool, input) in [
            ("role_update", json!({ "label": "Mine" })),
            ("role_delete", json!({})),
            ("role_permissions_set", Value::Null),
        ] {
            let mut answers = Vec::new();
            for id in [nobody].into_iter().chain(foreign) {
                let input = if input.is_null() {
                    set_input(id, &["access content"], &[])
                } else {
                    let mut input = input.clone();
                    input["id"] = json!(id);
                    input
                };
                let error = agent.refused(tool, input).await;
                assert!(
                    matches!(error, ToolError::NotFound { .. }),
                    "{tool}: {error}"
                );
                answers.push(error.to_string());
            }
            assert!(
                answers.iter().all(|a| *a == answers[0]),
                "{tool}: {answers:?}"
            );
        }
        for (id, before) in foreign.into_iter().zip(before) {
            assert_eq!(stored(id).await, before);
        }

        // Nor is the every permission setting known on a site.
        for (tool, input) in [
            ("role_create", json!({ "label": "All", "is_admin": true })),
            (
                "role_update",
                json!({ "id": own, "label": "All", "is_admin": true }),
            ),
        ] {
            let error = agent.refused(tool, input).await;
            assert!(
                matches!(error, ToolError::InvalidInput { .. }),
                "{tool}: {error}"
            );
        }
        for page in [ADD.to_string(), format!("{ROLES}/{own}/edit")] {
            assert!(!owner.page(&page).await.contains("is_admin"), "{page}");
        }
        owner
            .submit(ADD, ROLE_FORM, ADD, "name=All&machine_name=all&is_admin=1")
            .await;
        let admins: Vec<String> =
            sqlx::query_scalar("SELECT machine_name FROM roles WHERE tenant_id = $1 AND is_admin")
                .bind(a.tenant)
                .fetch_all(&app().db)
                .await
                .unwrap();
        assert_eq!(admins, ["owner"], "the site's owner role alone, as seeded");
        let shown = tenant_scope::scope(scope_of(a.tenant), async {
            let tool = tools::registry().get("role_create").unwrap();
            serde_json::to_string(&tool.descriptor()).unwrap()
        })
        .await;
        assert!(!shown.contains("is_admin"), "{shown}");
    });
}

/// Someone who manages a site's people and is not an owner grants and revokes
/// only what they hold and what a site role may hold, whatever they post, and
/// renames or deletes only a role they cover.
#[test]
fn an_owner_hands_out_only_what_they_hold() {
    run_test(async {
        let a = seed_site("bg145g").await;
        // They list what the owner role lists, without its setting.
        site_roles::add_role(
            &app().db,
            &a.machine,
            "deputy",
            site_roles::OWNER_PERMISSIONS,
        )
        .await
        .unwrap();
        let deputy = person(&a, "deputy", &["deputy"]).await;
        // A permission a site role may hold, and the deputy's does not.
        let lacked = "set item retention";
        site_roles::add_role(&app().db, &a.machine, "keeper", &[lacked, "access content"])
            .await
            .unwrap();
        let keeper = role_id(&a, "keeper").await;
        let deputy_browser = Browser::sign_in(&a.host, "deputy").await;
        let agent = Agent::new(a.tenant, deputy.id).await;
        let desk = deputy_browser.add_role(&a, "Desk", "desk").await;

        // Shown as it is, disabled, with the reason; what no site role may
        // hold is not offered at all.
        let page = deputy_browser.page(&grid_of(keeper)).await;
        let shown = box_of(&page, lacked);
        assert!(shown.checked && shown.disabled, "{shown:?}");
        assert!(page.contains("You do not hold this permission"));
        let shown = box_of(&deputy_browser.page(&grid_of(desk)).await, lacked);
        assert!(!shown.checked && shown.disabled, "{shown:?}");
        for b in boxes(&page) {
            assert!(
                !trovato_kernel::models::role::is_network_only(&b.name),
                "{b:?}"
            );
        }
        let open = box_of(&page, "view revisions");
        assert!(!open.checked && !open.disabled, "{open:?}");

        // They may still change the boxes they do hold on it.
        saved(
            &deputy_browser
                .set(keeper, &["view revisions"], &["access content"])
                .await,
        );
        assert_eq!(held(keeper).await, [lacked, "view revisions"]);

        for permission in [
            lacked,
            "administer users",
            "administer site",
            "use ai",
            "made up",
        ] {
            let answer =
                forged_grid(&deputy_browser, desk, desk, &[permission], &[permission]).await;
            assert!(
                answer.status.is_client_error(),
                "{permission}: {}",
                answer.status
            );
            agent
                .refused(
                    "role_permissions_set",
                    set_input(desk, &[permission], &[permission]),
                )
                .await;
            assert!(held(desk).await.is_empty(), "{permission}");
        }
        let answer = forged_grid(&deputy_browser, desk, keeper, &[lacked], &[]).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        let error = agent
            .refused("role_permissions_set", set_input(keeper, &[lacked], &[]))
            .await;
        assert!(matches!(error, ToolError::Forbidden { .. }), "{error}");
        // A refused part refuses the whole.
        let both = ["access content", lacked];
        forged_grid(&deputy_browser, desk, desk, &both, &both).await;
        assert!(held(desk).await.is_empty());

        without_second_factor(desk).await;
        for what in ["edit", "delete"] {
            let path = format!("{ROLES}/{keeper}/{what}");
            assert_eq!(
                deputy_browser.get(&path).await.status,
                StatusCode::FORBIDDEN,
                "{what}"
            );
            let form = if what == "edit" {
                ROLE_FORM
            } else {
                DELETE_FORM
            };
            let html = deputy_browser.page(&format!("{ROLES}/{desk}/{what}")).await;
            let body = format!("{}&name=Mine", form_fields(&html, form));
            assert_eq!(
                deputy_browser.post(&path, body).await.status,
                StatusCode::FORBIDDEN,
                "{what}"
            );
        }
        for (tool, input) in [
            ("role_update", json!({ "id": keeper, "label": "Mine" })),
            ("role_delete", json!({ "id": keeper })),
        ] {
            let error = agent.refused(tool, input).await;
            assert!(
                matches!(error, ToolError::Forbidden { .. }),
                "{tool}: {error}"
            );
        }
        assert_eq!(stored(keeper).await.unwrap().1, "keeper");
    });
}

/// The owner role keeps its way back in, the roles every site has stay,
/// `system` is read only, and an implicit role never manages members: in the
/// admin, over MCP and from the command line.
#[test]
fn what_a_site_depends_on_cannot_be_taken_away() {
    run_test(async {
        let a = seed_site("bg145h").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let agent = Agent::new(a.tenant, a.owner).await;
        let desk = owner.add_role(&a, "Desk", "desk").await;
        let owner_role = role_id(&a, "owner").await;
        let members = "administer site members";

        let before = held(owner_role).await;
        let page = owner.page(&grid_of(owner_role)).await;
        for permission in ["access administration pages", members] {
            let shown = box_of(&page, permission);
            assert!(shown.checked && shown.disabled, "{shown:?}");
            let answer = forged_grid(&owner, desk, owner_role, &[permission], &[]).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{permission}");
            assert!(answer.body.contains("always keeps"), "{}", answer.body);
            let error = agent
                .refused(
                    "role_permissions_set",
                    set_input(owner_role, &[permission], &[]),
                )
                .await;
            assert!(error.to_string().contains("always keeps"), "{error}");
            let (code, out) = cli(&[
                "site",
                "role",
                "remove",
                &a.machine,
                "owner",
                "--permission",
                permission,
            ])
            .await;
            assert_ne!(code, Some(0), "{out}");
            assert!(out.contains("always keeps"), "{out}");
        }
        assert_eq!(held(owner_role).await, before);
        // Every box of the page is ticked and locked, so no other permission
        // can be taken from it either.
        let shown = box_of(&page, "use page builder");
        assert!(shown.checked && shown.disabled, "{shown:?}");
        let answer = forged_grid(&owner, desk, owner_role, &["use page builder"], &[]).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
        assert_eq!(held(owner_role).await, before);

        for name in [
            "owner",
            "author",
            "moderator",
            "anonymous",
            "authenticated",
            "system",
        ] {
            let id = role_id(&a, name).await;
            let before = stored(id).await;
            let path = format!("{ROLES}/{id}/delete");
            assert!(owner.get(&path).await.status.is_client_error(), "{name}");
            let html = owner.page(&format!("{ROLES}/{desk}/delete")).await;
            let answer = owner.post(&path, form_fields(&html, DELETE_FORM)).await;
            assert!(answer.status.is_client_error(), "{name}: {}", answer.status);
            agent.refused("role_delete", json!({ "id": id })).await;
            let (code, out) = cli(&["site", "role", "remove", &a.machine, name]).await;
            assert_ne!(code, Some(0), "{name}: {out}");
            assert_eq!(stored(id).await, before, "{name}");
            assert!(
                !owner.page(ROLES).await.contains(&format!("{path}\"")),
                "{name}"
            );
        }

        // `system` is listed, and nothing of it changes.
        let system = role_id(&a, "system").await;
        let before = stored(system).await;
        let list = owner.page(ROLES).await;
        assert!(list.contains("<code>system</code>"));
        assert!(!list.contains(&format!("{ROLES}/{system}/edit")));
        let page = owner.page(&grid_of(system)).await;
        assert!(boxes(&page).iter().all(|b| b.disabled));
        assert!(!page.contains("Save permissions"));
        let edit = format!("{ROLES}/{system}/edit");
        assert!(owner.get(&edit).await.status.is_client_error());
        let html = owner.page(&format!("{ROLES}/{desk}/edit")).await;
        let body = format!("{}&name=Mine", form_fields(&html, ROLE_FORM));
        assert!(owner.post(&edit, body).await.status.is_client_error());
        agent
            .refused("role_update", json!({ "id": system, "label": "Mine" }))
            .await;
        for wanted in [&["access content"][..], &[]] {
            let answer = forged_grid(&owner, desk, system, &["access content"], wanted).await;
            assert!(
                answer.status.is_client_error(),
                "{wanted:?}: {}",
                answer.status
            );
            agent
                .refused(
                    "role_permissions_set",
                    set_input(system, &["access content"], wanted),
                )
                .await;
        }
        assert_eq!(stored(system).await, before);

        for name in ["anonymous", "authenticated"] {
            let id = role_id(&a, name).await;
            let before = held(id).await;
            let answer = forged_grid(&owner, desk, id, &[members], &[members]).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{name}");
            agent
                .refused(
                    "role_permissions_set",
                    set_input(id, &[members], &[members]),
                )
                .await;
            let (code, out) = cli(&[
                "site",
                "role",
                "add",
                &a.machine,
                name,
                "--permission",
                members,
            ])
            .await;
            assert_ne!(code, Some(0), "{name}: {out}");
            assert_eq!(held(id).await, before, "{name}");
            // Their labels and other grants are the owner's to change.
            saved(&owner.rename(id, &format!("Everyone {name}")).await);
            saved(&owner.set(id, &["view revisions"], &[]).await);
            assert!(held(id).await.contains(&"view revisions".to_string()));
        }
    });
}

/// A label is trimmed, and refused when it is empty, too long, holds a
/// control character or names another role of the site. Another site's label
/// is no reason to refuse, and labels already the same can be kept.
#[test]
fn a_role_label_is_checked_on_the_form_and_over_mcp() {
    run_test(async {
        let a = seed_site("bg145i").await;
        let b = seed_site("bg145j").await;
        let owner = Browser::sign_in(&a.host, "owner").await;
        let agent = Agent::new(a.tenant, a.owner).await;
        let desk = owner.add_role(&a, "Desk", "desk").await;
        let other = owner.add_role(&a, "Other", "other").await;
        Browser::sign_in(&b.host, "owner")
            .await
            .add_role(&b, "Unique", "unique")
            .await;

        let long = "x".repeat(256);
        for label in ["", "   ", "Other", " Other ", "a\u{7}b", long.as_str()] {
            let answer = owner.rename(desk, label).await;
            assert_eq!(
                answer.status,
                StatusCode::OK,
                "{label:?} shows the form again"
            );
            assert!(
                answer.body.contains("aria-invalid"),
                "{label:?}: {}",
                answer.body
            );
            let error = agent
                .refused("role_update", json!({ "id": desk, "label": label }))
                .await;
            assert!(
                matches!(error, ToolError::InvalidInput { .. }),
                "{label:?}: {error}"
            );
            let fields = format!("name={}&machine_name=third", enc(label));
            assert_eq!(
                owner.submit(ADD, ROLE_FORM, ADD, &fields).await.status,
                StatusCode::OK
            );
            agent
                .refused(
                    "role_create",
                    json!({ "label": label, "machine_name": "third" }),
                )
                .await;
        }
        for machine in ["desk", "owner", "Not A Name", "a@b"] {
            let fields = format!("name=Fresh&machine_name={}", enc(machine));
            assert_eq!(
                owner.submit(ADD, ROLE_FORM, ADD, &fields).await.status,
                StatusCode::OK
            );
            agent
                .refused(
                    "role_create",
                    json!({ "label": "Fresh", "machine_name": machine }),
                )
                .await;
        }
        assert_eq!(stored(desk).await.unwrap().1, "Desk");
        // Not the copies of the network's roles the site was created with
        // (S4): which there are depends on what the database holds.
        let roles: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM roles r WHERE r.tenant_id = $1 AND NOT EXISTS \
             (SELECT 1 FROM template_origin o WHERE o.role_id = r.id)",
        )
        .bind(a.tenant)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(roles, 8, "six roles every site has, and two");

        saved(&owner.rename(desk, "Unique").await);
        // Two labels that are the same already: saving either unchanged works.
        sqlx::query("UPDATE roles SET local_name = 'Unique' WHERE id = $1")
            .bind(other)
            .execute(&app().db)
            .await
            .unwrap();
        saved(&owner.rename(desk, "Unique").await);

        // Two adds at once of one label: one role.
        let one = json!({ "label": "Twice", "machine_name": "twice_a" });
        let two = json!({ "label": "Twice", "machine_name": "twice_b" });
        let (one, two) = tokio::join!(
            agent.call("role_create", one),
            agent.call("role_create", two)
        );
        assert_ne!(one.is_ok(), two.is_ok(), "{one:?} {two:?}");
    });
}

/// An author, a moderator and a visitor of A are refused every page and tool.
#[test]
fn nobody_else_on_the_site_reaches_the_roles() {
    run_test(async {
        let a = seed_site("bg145k").await;
        let desk = site_roles::add_role(&app().db, &a.machine, "desk", &["access content"])
            .await
            .unwrap();
        let author = person(&a, "writer", &["author"]).await;
        let moderator = person(&a, "mod", &["moderator"]).await;
        let before = stored(desk).await;
        let browsers = [
            Browser::sign_in(&a.host, "writer").await,
            Browser::sign_in(&a.host, "mod").await,
            Browser::anonymous(&a.host),
        ];
        for browser in &browsers {
            for path in [
                ROLES.to_string(),
                ADD.to_string(),
                GRID.to_string(),
                grid_of(desk),
                format!("{ROLES}/{desk}/edit"),
                format!("{ROLES}/{desk}/delete"),
            ] {
                let answer = browser.get(&path).await;
                assert_ne!(answer.status, StatusCode::OK, "{path}");
                // The page may say the address back, and nothing of the role.
                assert!(!answer.body.contains("access content"), "{path}");
                assert!(!answer.body.contains("<code>desk</code>"), "{path}");
            }
            for path in [
                ADD.to_string(),
                GRID.to_string(),
                format!("{ROLES}/{desk}/edit"),
                format!("{ROLES}/{desk}/delete"),
            ] {
                let answer = browser.post(&path, format!("name=Mine&role={desk}")).await;
                assert!(
                    answer.status == StatusCode::FORBIDDEN || answer.status.is_redirection(),
                    "{path}: {}",
                    answer.status
                );
            }
        }
        let agents = [
            Agent::new(a.tenant, author.id).await,
            Agent::new(a.tenant, moderator.id).await,
            Agent {
                tenant: a.tenant,
                user: Uuid::nil(),
                principal: Principal::anonymous(),
            },
        ];
        for agent in &agents {
            for (tool, input) in [
                ("role_list", json!({})),
                ("role_create", json!({ "label": "Mine" })),
                ("role_update", json!({ "id": desk, "label": "Mine" })),
                (
                    "role_permissions_set",
                    set_input(desk, &["access content"], &[]),
                ),
                ("role_delete", json!({ "id": desk })),
            ] {
                let error = agent.refused(tool, input).await;
                assert!(
                    matches!(
                        error,
                        ToolError::Forbidden { .. } | ToolError::Unauthenticated
                    ),
                    "{tool}: {error}"
                );
            }
        }
        assert_eq!(stored(desk).await, before);
    });
}

/// On the network host the tools act on the network's roles, for `administer
/// users`, and the screens are the ones they were.
#[test]
fn the_network_host_keeps_its_own_roles_and_screens() {
    run_test(async {
        let a = seed_site("bg145l").await;
        let theirs = role_id(&a, "owner").await;
        let admin = network_account("bg145admin", true).await;
        let agent = Agent::new(DEFAULT_TENANT_ID, admin.id).await;
        let label = format!("bg145 net {}", suffix());
        agent
            .call("role_create", json!({ "label": label, "is_admin": true }))
            .await
            .unwrap();
        let role = Role::find_by_name(&app().db, &label)
            .await
            .unwrap()
            .unwrap();
        common::track_test_role(&app().db, role.id);
        assert!(role.is_admin && role.tenant_id.is_none());
        let error = agent
            .refused("role_update", json!({ "id": theirs, "label": "Mine" }))
            .await;
        assert!(matches!(error, ToolError::NotFound { .. }), "{error}");
        agent
            .call(
                "role_permissions_set",
                set_input(role.id, &["administer site"], &["administer site"]),
            )
            .await
            .unwrap();
        assert_eq!(held(role.id).await, ["administer site"]);

        let browser = Browser::sign_in(NETWORK_HOST, &admin.name).await;
        let list = browser.page(ROLES).await;
        assert!(list.contains(&label) && !list.contains(&theirs.to_string()));
        assert!(
            browser
                .page(&format!("{ROLES}/{}/edit", role.id))
                .await
                .contains("is_admin")
        );
        let grid = browser.page(GRID).await;
        assert!(grid.contains(&format!("_{}\"", role.id)));
        assert!(
            grid.contains(&format!("_{AUTHENTICATED_ROLE_ID}\"")),
            "every role at once"
        );
        assert!(!grid.contains(&theirs.to_string()));
    });
}

/// Turn off the second factor the site's role `id` requires by default
/// (B676), as its owner could at the form: a role that requires one is deleted
/// only by an administrator at the role's page in a browser, and the tests that
/// call this delete it otherwise, to test something else.
async fn without_second_factor(id: Uuid) {
    sqlx::query("UPDATE roles SET requires_second_factor = false WHERE id = $1")
        .bind(id)
        .execute(&app().db)
        .await
        .expect("turn the role's second factor off");
}

/// Whether the role form on `html` shows the second factor box ticked.
fn factor_ticked(html: &str) -> bool {
    let Some(form) = common::form_in(html, ROLE_FORM) else {
        return false;
    };
    let Some(at) = form.find("name=\"requires_second_factor\"") else {
        return false;
    };
    let from = form[..at].rfind('<').unwrap_or(0);
    let to = at + form[at..].find('>').unwrap_or(0);
    form[from..to].contains("checked")
}
