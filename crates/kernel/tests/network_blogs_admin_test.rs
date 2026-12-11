#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The network administrator's blog screens (hosted tenancy part 11, BG4j):
//! `/admin/network/blogs` and `/admin/network/plugins`.
//!
//! Every change is made through the screens' own forms, as a browser posts
//! them, and every effect is observed on a request to the blog's host or in
//! the services' in-memory state, with no restart: a blog created, a domain
//! added, made primary and removed, members added by username and by email,
//! the blog disabled and enabled, a plugin assigned to one blog only. The
//! member form answers the same for an account that exists and one that does
//! not. The screens exist only on the network host in `host` mode, for the
//! network administrator.
//!
//! Requires Postgres + Redis. Builds its own `host` mode app, once for every
//! test in this file.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::plugin::blog_plugins::{self, BlogPolicy, MemberRefusal};
use trovato_kernel::services::{blog_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg4j-admin-test.invalid";
const BASE_DOMAIN: &str = "bg4j-admin-test.invalid";
const PASSWORD: &str = "test-password-123";

/// A catalogue plugin this file alone names: a `plugin_status` row and an
/// in-memory enabling on this file's app, no code. The policy and per blog
/// rows the plugin screens store need nothing more.
const PROBE_PLUGIN: &str = "bg4j_admin_probe";

/// Taken by the test that owns [`PROBE_PLUGIN`]'s rows.
static PROBE_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn host_app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                TestApp::with_config(|config| {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.database_max_connections = 8;
                })
                .await
            })
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// An account, removed when the test ends.
async fn account(app: &TestApp, tag: &str, admin: bool) -> trovato_kernel::models::User {
    let name = format!("bg4j_{tag}_{}", suffix());
    let mail = format!("{name}@bg4j-admin-test.invalid");
    if admin {
        app.create_test_admin(&name, PASSWORD, &mail).await;
    } else {
        app.create_test_user(&name, PASSWORD, &mail).await;
    }
    let user = trovato_kernel::models::User::find_by_name(&app.db, &name)
        .await
        .expect("load the account")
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

/// The session cookies of `name` signed in on `host`.
async fn login_as(app: &TestApp, host: &str, name: &str) -> String {
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "login on {host}");
    extract_cookies(&response)
}

/// GET `path` on `host`: status and body.
async fn get(app: &TestApp, host: &str, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .header("accept", "text/html")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// POST the urlencoded `body` to `path` on `host`: status and `Location`.
async fn post(
    app: &TestApp,
    host: &str,
    cookies: &str,
    path: &str,
    body: String,
) -> (StatusCode, Option<String>) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::HOST, host)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("accept", "text/html")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (status, location)
}

/// Open `page` on the network host and submit its form `form_id` to
/// `action` with `fields` (urlencoded, without the token and build id).
async fn submit(
    app: &TestApp,
    cookies: &str,
    page: &str,
    form_id: &str,
    action: &str,
    fields: &str,
) -> (StatusCode, Option<String>) {
    let (status, html) = get(app, NETWORK_HOST, cookies, page).await;
    assert_eq!(status, StatusCode::OK, "{page}: {html}");
    let mut body = form_fields(&html, form_id);
    if !fields.is_empty() {
        body.push('&');
        body.push_str(fields);
    }
    post(app, NETWORK_HOST, cookies, action, body).await
}

/// Remove the blog `machine_name` and every row it holds when the test ends,
/// whether the test made it through a screen or a service.
fn own_blog(app: &TestApp, machine_name: &str) {
    let (db, machine) = (app.db.clone(), machine_name.to_string());
    defer_cleanup(move || async move {
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                .bind(&machine)
                .fetch_optional(&db)
                .await
                .ok()
                .flatten();
        let Some(tenant) = tenant else { return };
        for sql in [
            "DELETE FROM plugin_tenant WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant_domain WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        let _ = blog_plugins::reload(&db).await;
    });
}

/// A blog made through the production service, owned by `owner`.
async fn seed_blog(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid) {
    let machine = format!("{label}-{}", suffix());
    own_blog(app, &machine);
    let created = trovato_kernel::services::tenant_service::create_blog(
        &app.db,
        label,
        &machine,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create blog");
    (machine, created.tenant.id)
}

/// Wait until `hostname` routes to `tenant` (`None`: to nothing).
async fn wait_for_route(app: &TestApp, hostname: &str, tenant: Option<Uuid>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(hostname).map(|t| t.id) != tenant {
        assert!(
            std::time::Instant::now() < deadline,
            "{hostname} never routed to {tenant:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn wait_for_disabled(app: &TestApp, tenant: Uuid, disabled: bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().is_disabled(tenant) != disabled {
        assert!(
            std::time::Instant::now() < deadline,
            "{tenant} never became disabled = {disabled}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn tenant_of(app: &TestApp, machine: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
        .bind(machine)
        .fetch_one(&app.db)
        .await
        .expect("the blog exists")
}

/// The status messages on `html`, as their text.
fn status_messages(html: &str) -> Vec<String> {
    html.split("notice notice--status")
        .skip(1)
        .filter_map(|part| part.split("</div>").next())
        .map(str::to_string)
        .collect()
}

fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

/// A blog is created, given a domain, a new primary domain, a domain fewer,
/// two members and a pause, all through the screens and each served at once.
#[test]
fn a_blog_made_and_changed_on_the_screen_is_served_at_once() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let by_name = account(app, "byname", false).await;
        let by_mail = account(app, "bymail", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let machine = format!("bg4j-a-{}", suffix());
        own_blog(app, &machine);
        let blog_page = format!("/admin/network/blogs/{machine}");

        // Create.
        let (status, location) = submit(
            app,
            &cookies,
            "/admin/network/blogs",
            "network_blog_create_form",
            "/admin/network/blogs",
            &format!(
                "machine_name={}&name=BG4j+A&owner={}&domain=",
                enc(&machine),
                enc(&owner.name)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some(blog_page.as_str()));
        let tenant = tenant_of(app, &machine).await;
        let address = format!("{machine}.{BASE_DOMAIN}");
        wait_for_route(app, &address, Some(tenant)).await;
        assert_eq!(get(app, &address, "", "/").await.0, StatusCode::OK);
        let (status, list) = get(app, NETWORK_HOST, &cookies, "/admin/network/blogs").await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.contains(&address), "the list names its primary domain");
        let members = blog_roles::list_members(&app.db, tenant).await.unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].user_id, owner.id);
        assert_eq!(members[0].roles, vec!["owner".to_string()]);

        // Add a domain.
        let custom = format!("{machine}.bg4j-custom.invalid");
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_domain_form",
            &format!("{blog_page}/domains"),
            &format!("hostname={}", enc(&custom)),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        wait_for_route(app, &custom, Some(tenant)).await;
        assert_eq!(get(app, &custom, "", "/").await.0, StatusCode::OK);

        // A reserved domain is refused beside the field, the value kept.
        let reserved = format!("other.{BASE_DOMAIN}");
        let (_, html) = get(app, NETWORK_HOST, &cookies, &blog_page).await;
        let body = format!(
            "{}&hostname={}",
            form_fields(&html, "network_blog_domain_form"),
            enc(&reserved)
        );
        let response = app
            .request_with_cookies(
                Request::post(format!("{blog_page}/domains"))
                    .header(header::HOST, NETWORK_HOST)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = text_of(response).await;
        assert!(html.contains("error-summary"), "a summary at the top");
        assert!(
            html.contains("aria-invalid=\"true\""),
            "the field is marked"
        );
        assert!(html.contains(&reserved), "the value is kept");
        assert!(app.state.tenant_domains().lookup(&reserved).is_none());

        // Make it primary.
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_actions_form",
            &format!("{blog_page}/domains/primary"),
            &format!("hostname={}", enc(&custom)),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let primaries: Vec<String> = sqlx::query_scalar(
            "SELECT hostname FROM tenant_domain WHERE tenant_id = $1 AND is_primary",
        )
        .bind(tenant)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(primaries, vec![custom.clone()]);

        // Remove the old address: it no longer serves.
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_actions_form",
            &format!("{blog_page}/domains/remove"),
            &format!("hostname={}", enc(&address)),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        wait_for_route(app, &address, None).await;
        assert_eq!(get(app, &address, "", "/").await.0, StatusCode::NOT_FOUND);
        assert_eq!(get(app, &custom, "", "/").await.0, StatusCode::OK);

        // Members, by username and by email address.
        for (who, role) in [(&by_name.name, "author"), (&by_mail.mail, "moderator")] {
            let (status, _) = submit(
                app,
                &cookies,
                &blog_page,
                "network_blog_member_form",
                &format!("{blog_page}/members"),
                &format!("account={}&roles%5B%5D={role}", enc(who)),
            )
            .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{who}");
        }
        let members = blog_roles::list_members(&app.db, tenant).await.unwrap();
        let roles_of = |id: Uuid| {
            members
                .iter()
                .find(|m| m.user_id == id)
                .map(|m| m.roles.clone())
        };
        assert_eq!(roles_of(by_name.id), Some(vec!["author".to_string()]));
        assert_eq!(roles_of(by_mail.id), Some(vec!["moderator".to_string()]));
        // The role grants on the blog: its permission is read there.
        let context = tenant_scope::scope(
            Scope {
                tenant,
                network_host: false,
            },
            app.state.permissions().user_context(&by_name),
        )
        .await
        .expect("the member's context");
        assert!(context.can("create content"), "an author creates content");

        // Remove a member.
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_actions_form",
            &format!("{blog_page}/members/remove"),
            &format!("user_id={}", by_mail.id),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let members = blog_roles::list_members(&app.db, tenant).await.unwrap();
        assert!(members.iter().all(|m| m.user_id != by_mail.id));

        // Disable, then enable.
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_actions_form",
            &format!("{blog_page}/status"),
            "enabled=0",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        wait_for_disabled(app, tenant, true).await;
        assert_eq!(
            get(app, &custom, "", "/").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_actions_form",
            &format!("{blog_page}/status"),
            "enabled=1",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        wait_for_disabled(app, tenant, false).await;
        assert_eq!(get(app, &custom, "", "/").await.0, StatusCode::OK);
    });
}

/// The create form shows a bad machine name and an unknown owner beside
/// their fields, keeps the values, and creates nothing.
#[test]
fn a_refused_blog_is_shown_again_with_its_errors() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (_, html) = get(app, NETWORK_HOST, &cookies, "/admin/network/blogs").await;
        let nobody = format!("bg4j_nobody_{}", suffix());
        let body = format!(
            "{}&machine_name=Bad+Name&name=X&owner={nobody}&domain=",
            form_fields(&html, "network_blog_create_form")
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/network/blogs")
                    .header(header::HOST, NETWORK_HOST)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = text_of(response).await;
        assert!(html.contains("error-summary"));
        assert!(html.contains("href=\"#machine_name\""), "{html}");
        assert!(html.contains("href=\"#owner\""), "{html}");
        assert!(html.contains("machine_name-error"));
        assert!(html.contains("owner-error"));
        assert!(html.contains(&nobody), "the owner typed is kept");
        let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tenant WHERE machine_name = $1")
            .bind("Bad Name")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(made, 0);

        // The anonymous account has a row but is nobody: it owns no blog,
        // on the screen or through the service the CLI calls.
        let machine = format!("bg4j-anon-{}", suffix());
        own_blog(app, &machine);
        let (_, html) = get(app, NETWORK_HOST, &cookies, "/admin/network/blogs").await;
        let body = format!(
            "{}&machine_name={machine}&name=X&owner=anonymous&domain=",
            form_fields(&html, "network_blog_create_form")
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/network/blogs")
                    .header(header::HOST, NETWORK_HOST)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = text_of(response).await;
        assert!(html.contains("owner-error"), "{html}");
        let refused = tenant_service::create_blog(
            &app.db,
            "X",
            &machine,
            Uuid::nil(),
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
            None,
        )
        .await
        .expect_err("the anonymous account owns no blog");
        assert_eq!(
            refused.downcast_ref::<tenant_service::Refusal>(),
            Some(&tenant_service::Refusal::NoSuchUser(Uuid::nil()))
        );
        let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tenant WHERE machine_name = $1")
            .bind(&machine)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(made, 0);
    });
}

/// Adding a member answers the same, status, address and message, whether
/// an account has the name or not.
#[test]
fn the_member_form_never_tells_whether_an_account_exists() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let known = account(app, "known", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (machine, tenant) = seed_blog(app, "bg4j-m", owner.id).await;
        let blog_page = format!("/admin/network/blogs/{machine}");
        let unknown = format!("bg4j_nobody_{}", suffix());

        let mut answers = Vec::new();
        for who in [&known.name, &unknown] {
            let (status, location) = submit(
                app,
                &cookies,
                &blog_page,
                "network_blog_member_form",
                &format!("{blog_page}/members"),
                &format!("account={}&roles%5B%5D=author", enc(who)),
            )
            .await;
            let (_, page) = get(app, NETWORK_HOST, &cookies, &blog_page).await;
            answers.push((status, location, status_messages(&page)));
        }
        assert_eq!(answers[0].0, StatusCode::SEE_OTHER);
        assert!(!answers[0].2.is_empty(), "a message is shown");
        assert_eq!(answers[0], answers[1]);

        let members = blog_roles::list_members(&app.db, tenant).await.unwrap();
        assert!(members.iter().any(|m| m.user_id == known.id));
        assert_eq!(members.len(), 2, "the owner and the known account only");
    });
}

/// A plugin made operator assigned and assigned to blog A on the screens
/// runs on A only, and blog B's owner neither sees nor enables it.
#[test]
fn a_plugin_assigned_on_the_screen_runs_on_that_blog_only() {
    run_test(async {
        let app = host_app();
        common::hold_until_cleanup(PROBE_TURN.lock().await);
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM plugin_tenant WHERE plugin = $1",
                "DELETE FROM plugin_blog_policy WHERE plugin = $1",
                "DELETE FROM plugin_status WHERE name = $1",
            ] {
                let _ = sqlx::query(sql).bind(PROBE_PLUGIN).execute(&db).await;
            }
            host_app().state.set_plugin_enabled(PROBE_PLUGIN, false);
            let _ = blog_plugins::reload(&db).await;
        });
        trovato_kernel::plugin::status::install_plugin(&app.db, PROBE_PLUGIN, "1.0.0")
            .await
            .expect("put the probe in the catalogue");
        app.state.set_plugin_enabled(PROBE_PLUGIN, true);

        let admin = account(app, "admin", true).await;
        let owner_a = account(app, "ownera", false).await;
        let owner_b = account(app, "ownerb", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (machine_a, a) = seed_blog(app, "bg4j-pa", owner_a.id).await;
        let (_, b) = seed_blog(app, "bg4j-pb", owner_b.id).await;

        let (status, location) = submit(
            app,
            &cookies,
            "/admin/network/plugins",
            "network_plugin_policy_form",
            "/admin/network/plugins",
            &format!("policy-{PROBE_PLUGIN}=operator_assigned"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some("/admin/network/plugins"));
        assert_eq!(
            blog_plugins::policy_of(PROBE_PLUGIN),
            BlogPolicy::OperatorAssigned
        );

        let blog_page = format!("/admin/network/blogs/{machine_a}");
        let (_, page) = get(app, NETWORK_HOST, &cookies, &blog_page).await;
        assert!(
            page.contains(&format!("act-assign-{PROBE_PLUGIN}")),
            "offered to assign"
        );
        let (status, _) = submit(
            app,
            &cookies,
            &blog_page,
            "network_blog_actions_form",
            &format!("{blog_page}/plugins/assign"),
            &format!("plugin={PROBE_PLUGIN}"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(blog_plugins::active_on(a, PROBE_PLUGIN), "runs on A");
        assert!(!blog_plugins::active_on(b, PROBE_PLUGIN), "not on B");
        assert_eq!(blog_plugins::blogs_running(PROBE_PLUGIN), vec![a]);
        let (_, plugins) = get(app, NETWORK_HOST, &cookies, "/admin/network/plugins").await;
        assert!(plugins.contains(&machine_a), "the page lists the blog");

        // Blog B's owner is not offered it and cannot enable it.
        let installed = app.state.network_enabled_plugins();
        assert!(
            blog_plugins::offered_to(b, &installed)
                .iter()
                .all(|o| o.plugin != PROBE_PLUGIN)
        );
        let scope_b = Scope {
            tenant: b,
            network_host: false,
        };
        let refused = tenant_scope::scope(scope_b, async {
            let context = app
                .state
                .permissions()
                .user_context(&owner_b)
                .await
                .expect("B's owner's context");
            blog_plugins::set_by_member(&app.db, &context, &installed, PROBE_PLUGIN, true).await
        })
        .await;
        assert_eq!(refused, Err(MemberRefusal::NotOffered));
        assert!(!blog_plugins::active_on(b, PROBE_PLUGIN));
    });
}

/// Nobody but the network administrator on the network host reaches the
/// screens: anonymous and a blog's owner are refused, a blog's host answers
/// not found, and a single site has no such page.
#[test]
fn only_the_network_administrator_on_the_network_host_reaches_the_screens() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let (machine, _) = seed_blog(app, "bg4j-r", owner.id).await;
        let blog_host = format!("{machine}.{BASE_DOMAIN}");
        let tenant = tenant_of(app, &machine).await;
        wait_for_route(app, &blog_host, Some(tenant)).await;
        let paths = [
            "/admin/network/blogs".to_string(),
            format!("/admin/network/blogs/{machine}"),
            "/admin/network/plugins".to_string(),
        ];

        let admin_cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let owner_cookies = login_as(app, NETWORK_HOST, &owner.name).await;
        let admin_on_blog = login_as(app, &blog_host, &admin.name).await;
        let owner_on_blog = login_as(app, &blog_host, &owner.name).await;
        for path in &paths {
            assert_eq!(
                get(app, NETWORK_HOST, &admin_cookies, path).await.0,
                StatusCode::OK,
                "{path}"
            );
            let anonymous = get(app, NETWORK_HOST, "", path).await.0;
            assert!(
                matches!(anonymous, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
                "{path}: anonymous got {anonymous}"
            );
            assert_eq!(
                get(app, NETWORK_HOST, &owner_cookies, path).await.0,
                StatusCode::FORBIDDEN,
                "{path}: a blog's owner"
            );
            assert_eq!(
                get(app, &blog_host, &admin_on_blog, path).await.0,
                StatusCode::NOT_FOUND,
                "{path}: on a blog's host"
            );
            assert_eq!(
                get(app, &blog_host, &owner_on_blog, path).await.0,
                StatusCode::NOT_FOUND,
                "{path}: the owner on their blog's host"
            );
        }
        let (status, _) = post(
            app,
            &blog_host,
            &admin_on_blog,
            &format!("/admin/network/blogs/{machine}/status"),
            "enabled=0".to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // The dashboard links to them on the network host only.
        let (_, dashboard) = get(app, NETWORK_HOST, &admin_cookies, "/admin").await;
        assert!(dashboard.contains("href=\"/admin/network/blogs\""));
        let (_, dashboard) = get(app, &blog_host, &admin_on_blog, "/admin").await;
        assert!(!dashboard.contains("/admin/network/blogs"));

        // A single site has no such screen.
        let single = common::shared_app().await;
        let name = format!("bg4j_single_{}", suffix());
        let cookies = single
            .create_and_login_admin(&name, PASSWORD, &format!("{name}@bg4j-admin-test.invalid"))
            .await;
        let db = single.db.clone();
        let cleanup_name = name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(cleanup_name)
                .execute(&db)
                .await;
        });
        for path in &paths {
            let response = single
                .request_with_cookies(
                    Request::get(path.as_str()).body(Body::empty()).unwrap(),
                    &cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let response = single
            .request_with_cookies(
                Request::get("/admin").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        assert!(!text_of(response).await.contains("/admin/network/blogs"));
    });
}

/// A post without the form's token changes nothing.
#[test]
fn a_post_without_the_token_is_refused() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let machine = format!("bg4j-c-{}", suffix());
        own_blog(app, &machine);
        let (status, _) = post(
            app,
            NETWORK_HOST,
            &cookies,
            "/admin/network/blogs",
            format!(
                "machine_name={machine}&name=C&owner={}&domain=",
                enc(&owner.name)
            ),
        )
        .await;
        assert!(
            matches!(status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN),
            "got {status}"
        );
        let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tenant WHERE machine_name = $1")
            .bind(&machine)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(made, 0);

        let (other, tenant) = seed_blog(app, "bg4j-cs", owner.id).await;
        let (status, _) = post(
            app,
            NETWORK_HOST,
            &cookies,
            &format!("/admin/network/blogs/{other}/status"),
            "enabled=0".to_string(),
        )
        .await;
        assert!(
            matches!(status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN),
            "got {status}"
        );
        assert!(!app.state.tenant_domains().is_disabled(tenant));
        let enabled: bool = sqlx::query_scalar("SELECT status FROM tenant WHERE id = $1")
            .bind(tenant)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(enabled);
    });
}
