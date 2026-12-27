#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The network administrator's site screens (hosted tenancy part 11, BG4j):
//! `/admin/network/sites` and `/admin/network/plugins`.
//!
//! Every change is made through the screens' own forms, as a browser posts
//! them, and every effect is observed on a request to the site's host or in
//! the services' in-memory state, with no restart: a site created, a domain
//! added, made primary and removed, members added by username and by email,
//! the site disabled and enabled, a plugin assigned to one site only. The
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
use trovato_kernel::plugin::site_plugins::{self, MemberRefusal, SitePolicy};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg4j-admin-test.invalid";
const BASE_DOMAIN: &str = "bg4j-admin-test.invalid";
const PASSWORD: &str = "test-password-123";

/// A catalogue plugin this file alone names: a `plugin_status` row and an
/// in-memory enabling on this file's app, no code. The policy and per site
/// rows the plugin screens store need nothing more.
const PROBE_PLUGIN: &str = "bg4j_admin_probe";

/// Taken by the test that owns [`PROBE_PLUGIN`]'s rows, in every process on
/// the database.
static PROBE_TURN: common::SiteLock = common::SiteLock::new("plugin:bg4j_admin_probe");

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
    // An account belongs to one tenant and signs in on its host only: one
    // signed in on a site's host is that site's.
    app.put_account_on_host(name, host).await;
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

/// The status of signing `name` in on `host`, with nothing moved.
async fn login_status(app: &TestApp, host: &str, name: &str) -> StatusCode {
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    app.request(
        Request::post("/user/login/json")
            .header(header::HOST, host)
            .header("content-type", "application/json")
            .header("x-forwarded-for", &ip)
            .body(Body::from(
                json!({ "username": name, "password": PASSWORD }).to_string(),
            ))
            .unwrap(),
    )
    .await
    .status()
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

/// Remove the site `machine_name` and every row it holds when the test ends,
/// whether the test made it through a screen or a service.
fn own_site(app: &TestApp, machine_name: &str) {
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
        let _ = site_plugins::reload(&db).await;
    });
}

/// A site made through the production service, owned by `owner`.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid) {
    let machine = format!("{label}-{}", suffix());
    own_site(app, &machine);
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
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
        .expect("the site exists")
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

/// A site is created, given a domain, a new primary domain, a domain fewer,
/// two members and a pause, all through the screens and each served at once.
#[test]
fn a_site_made_and_changed_on_the_screen_is_served_at_once() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let by_name = account(app, "byname", false).await;
        let by_mail = account(app, "bymail", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let machine = format!("bg4j-a-{}", suffix());
        own_site(app, &machine);
        let site_page = format!("/admin/network/sites/{machine}");

        // Create.
        let (status, location) = submit(
            app,
            &cookies,
            "/admin/network/sites",
            "network_site_create_form",
            "/admin/network/sites",
            &format!(
                "machine_name={}&name=BG4j+A&owner={}&domain=",
                enc(&machine),
                enc(&owner.name)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some(site_page.as_str()));
        let tenant = tenant_of(app, &machine).await;
        let address = format!("{machine}.{BASE_DOMAIN}");
        // The accounts added below are the site's own: only those are found.
        app.put_account_on_tenant(by_name.id, tenant).await;
        app.put_account_on_tenant(by_mail.id, tenant).await;
        wait_for_route(app, &address, Some(tenant)).await;
        assert_eq!(get(app, &address, "", "/").await.0, StatusCode::OK);
        let (status, list) = get(app, NETWORK_HOST, &cookies, "/admin/network/sites").await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.contains(&address), "the list names its primary domain");
        let members = site_roles::list_members(&app.db, tenant).await.unwrap();
        assert_eq!(members.len(), 1);
        // The form made a new account of the site, named as typed.
        assert_eq!(members[0].name, owner.name);
        assert_ne!(members[0].user_id, owner.id);
        assert_eq!(members[0].roles, vec!["owner".to_string()]);

        // Add a domain.
        let custom = format!("{machine}.bg4j-custom.invalid");
        let (status, _) = submit(
            app,
            &cookies,
            &site_page,
            "network_site_domain_form",
            &format!("{site_page}/domains"),
            &format!("hostname={}", enc(&custom)),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        wait_for_route(app, &custom, Some(tenant)).await;
        assert_eq!(get(app, &custom, "", "/").await.0, StatusCode::OK);

        // A reserved domain is refused beside the field, the value kept.
        let reserved = format!("other.{BASE_DOMAIN}");
        let (_, html) = get(app, NETWORK_HOST, &cookies, &site_page).await;
        let body = format!(
            "{}&hostname={}",
            form_fields(&html, "network_site_domain_form"),
            enc(&reserved)
        );
        let response = app
            .request_with_cookies(
                Request::post(format!("{site_page}/domains"))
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
            &site_page,
            "network_site_actions_form",
            &format!("{site_page}/domains/primary"),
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
            &site_page,
            "network_site_actions_form",
            &format!("{site_page}/domains/remove"),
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
                &site_page,
                "network_site_member_form",
                &format!("{site_page}/members"),
                &format!("account={}&roles%5B%5D={role}", enc(who)),
            )
            .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{who}");
        }
        let members = site_roles::list_members(&app.db, tenant).await.unwrap();
        let roles_of = |id: Uuid| {
            members
                .iter()
                .find(|m| m.user_id == id)
                .map(|m| m.roles.clone())
        };
        assert_eq!(roles_of(by_name.id), Some(vec!["author".to_string()]));
        assert_eq!(roles_of(by_mail.id), Some(vec!["moderator".to_string()]));
        // The role grants on the site: its permission is read there.
        let context = tenant_scope::scope(
            Scope {
                tenant,
                network_host: false,
            },
            app.state.permissions().user_context(&by_name),
        )
        .await
        .expect("the member's context");
        assert!(
            context.can("create page content"),
            "an author creates content"
        );

        // Remove a member.
        let (status, _) = submit(
            app,
            &cookies,
            &site_page,
            "network_site_actions_form",
            &format!("{site_page}/members/remove"),
            &format!("user_id={}", by_mail.id),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let members = site_roles::list_members(&app.db, tenant).await.unwrap();
        assert!(members.iter().all(|m| m.user_id != by_mail.id));

        // Disable, then enable.
        let (status, _) = submit(
            app,
            &cookies,
            &site_page,
            "network_site_actions_form",
            &format!("{site_page}/status"),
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
            &site_page,
            "network_site_actions_form",
            &format!("{site_page}/status"),
            "enabled=1",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        wait_for_disabled(app, tenant, false).await;
        assert_eq!(get(app, &custom, "", "/").await.0, StatusCode::OK);
    });
}

/// The create form shows a bad machine name and a missing owner username
/// beside their fields, keeps the values, and creates nothing. (The owner is
/// a new account of the site, so no username is "unknown" any more.)
#[test]
fn a_refused_site_is_shown_again_with_its_errors() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (_, html) = get(app, NETWORK_HOST, &cookies, "/admin/network/sites").await;
        let nobody = format!("bg4j_nobody_{}@example.test", suffix());
        let body = format!(
            "{}&machine_name=Bad+Name&name=X&owner=&owner_mail={nobody}&domain=",
            form_fields(&html, "network_site_create_form")
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/network/sites")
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
        assert!(html.contains(&nobody), "the owner address typed is kept");
        let made: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tenant WHERE machine_name = $1")
            .bind("Bad Name")
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(made, 0);

        // The anonymous account has a row but is nobody: it owns no site,
        // on the screen or through the service the CLI calls.
        let machine = format!("bg4j-anon-{}", suffix());
        own_site(app, &machine);
        let (_, html) = get(app, NETWORK_HOST, &cookies, "/admin/network/sites").await;
        let body = format!(
            "{}&machine_name={machine}&name=X&owner=anonymous&domain=",
            form_fields(&html, "network_site_create_form")
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/network/sites")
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
        let refused = tenant_service::create_site(
            &app.db,
            "X",
            &machine,
            Uuid::nil(),
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
            None,
        )
        .await
        .expect_err("the anonymous account owns no site");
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
        let (machine, tenant) = seed_site(app, "bg4j-m", owner.id).await;
        // The known account is one of the site's own: only those are found.
        app.put_account_on_tenant(known.id, tenant).await;
        let site_page = format!("/admin/network/sites/{machine}");
        let unknown = format!("bg4j_nobody_{}", suffix());

        let mut answers = Vec::new();
        for who in [&known.name, &unknown] {
            let (status, location) = submit(
                app,
                &cookies,
                &site_page,
                "network_site_member_form",
                &format!("{site_page}/members"),
                &format!("account={}&roles%5B%5D=author", enc(who)),
            )
            .await;
            let (_, page) = get(app, NETWORK_HOST, &cookies, &site_page).await;
            answers.push((status, location, status_messages(&page)));
        }
        assert_eq!(answers[0].0, StatusCode::SEE_OTHER);
        assert!(!answers[0].2.is_empty(), "a message is shown");
        assert_eq!(answers[0], answers[1]);

        let members = site_roles::list_members(&app.db, tenant).await.unwrap();
        assert!(members.iter().any(|m| m.user_id == known.id));
        assert_eq!(members.len(), 2, "the owner and the known account only");
    });
}

/// A plugin made operator assigned and assigned to site A on the screens
/// runs on A only, and site B's owner neither sees nor enables it.
#[test]
fn a_plugin_assigned_on_the_screen_runs_on_that_site_only() {
    run_test(async {
        let app = host_app();
        PROBE_TURN.hold().await;
        // Another process's last change reaches this one's snapshot on a
        // cache generation bump, a moment later; read what is stored now.
        site_plugins::reload(&app.db)
            .await
            .expect("reload the site plugins");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM plugin_tenant WHERE plugin = $1",
                "DELETE FROM plugin_site_policy WHERE plugin = $1",
                "DELETE FROM plugin_status WHERE name = $1",
            ] {
                let _ = sqlx::query(sql).bind(PROBE_PLUGIN).execute(&db).await;
            }
            host_app().state.set_plugin_enabled(PROBE_PLUGIN, false);
            let _ = site_plugins::reload(&db).await;
        });
        trovato_kernel::plugin::status::install_plugin(&app.db, PROBE_PLUGIN, "1.0.0")
            .await
            .expect("put the probe in the catalogue");
        app.state.set_plugin_enabled(PROBE_PLUGIN, true);

        let admin = account(app, "admin", true).await;
        let owner_a = account(app, "ownera", false).await;
        let owner_b = account(app, "ownerb", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (machine_a, a) = seed_site(app, "bg4j-pa", owner_a.id).await;
        let (_, b) = seed_site(app, "bg4j-pb", owner_b.id).await;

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
            site_plugins::policy_of(PROBE_PLUGIN),
            SitePolicy::OperatorAssigned
        );

        let site_page = format!("/admin/network/sites/{machine_a}");
        let (_, page) = get(app, NETWORK_HOST, &cookies, &site_page).await;
        assert!(
            page.contains(&format!("act-assign-{PROBE_PLUGIN}")),
            "offered to assign"
        );
        let (status, _) = submit(
            app,
            &cookies,
            &site_page,
            "network_site_actions_form",
            &format!("{site_page}/plugins/assign"),
            &format!("plugin={PROBE_PLUGIN}"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(site_plugins::active_on(a, PROBE_PLUGIN), "runs on A");
        assert!(!site_plugins::active_on(b, PROBE_PLUGIN), "not on B");
        assert_eq!(site_plugins::sites_running(PROBE_PLUGIN), vec![a]);
        let (_, plugins) = get(app, NETWORK_HOST, &cookies, "/admin/network/plugins").await;
        assert!(plugins.contains(&machine_a), "the page lists the site");

        // Site B's owner is not offered it and cannot enable it.
        let installed = app.state.network_enabled_plugins();
        assert!(
            site_plugins::offered_to(b, &installed)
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
            site_plugins::set_by_member(&app.db, &context, &installed, PROBE_PLUGIN, true).await
        })
        .await;
        assert_eq!(refused, Err(MemberRefusal::NotOffered));
        assert!(!site_plugins::active_on(b, PROBE_PLUGIN));
    });
}

/// Nobody but the network administrator on the network host reaches the
/// screens: anonymous and a site's owner are refused, a site's host answers
/// not found, and a single site has no such page.
#[test]
fn only_the_network_administrator_on_the_network_host_reaches_the_screens() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let (machine, _) = seed_site(app, "bg4j-r", owner.id).await;
        let site_host = format!("{machine}.{BASE_DOMAIN}");
        let tenant = tenant_of(app, &machine).await;
        wait_for_route(app, &site_host, Some(tenant)).await;
        let paths = [
            "/admin/network/sites".to_string(),
            format!("/admin/network/sites/{machine}"),
            "/admin/network/plugins".to_string(),
        ];

        let admin_cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        // An account belongs to one tenant: a site's owner does not sign in
        // on the network host, nor the network administrator on a site's.
        assert_eq!(
            login_status(app, NETWORK_HOST, &owner.name).await,
            StatusCode::UNAUTHORIZED,
            "a site's owner on the network host"
        );
        assert_eq!(
            login_status(app, &site_host, &admin.name).await,
            StatusCode::UNAUTHORIZED,
            "the network administrator on a site's host"
        );
        // An administrator of the site's own signs in there.
        let site_admin = account(app, "badmin", true).await;
        let admin_on_site = login_as(app, &site_host, &site_admin.name).await;
        let owner_on_site = login_as(app, &site_host, &owner.name).await;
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
                get(app, &site_host, &admin_on_site, path).await.0,
                StatusCode::NOT_FOUND,
                "{path}: on a site's host"
            );
            assert_eq!(
                get(app, &site_host, &owner_on_site, path).await.0,
                StatusCode::NOT_FOUND,
                "{path}: the owner on their site's host"
            );
        }
        let (status, _) = post(
            app,
            &site_host,
            &admin_on_site,
            &format!("/admin/network/sites/{machine}/status"),
            "enabled=0".to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // The dashboard links to them on the network host only.
        let (_, dashboard) = get(app, NETWORK_HOST, &admin_cookies, "/admin").await;
        assert!(dashboard.contains("href=\"/admin/network/sites\""));
        let (_, dashboard) = get(app, &site_host, &admin_on_site, "/admin").await;
        assert!(!dashboard.contains("/admin/network/sites"));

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
        assert!(!text_of(response).await.contains("/admin/network/sites"));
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
        own_site(app, &machine);
        let (status, _) = post(
            app,
            NETWORK_HOST,
            &cookies,
            "/admin/network/sites",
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

        let (other, tenant) = seed_site(app, "bg4j-cs", owner.id).await;
        let (status, _) = post(
            app,
            NETWORK_HOST,
            &cookies,
            &format!("/admin/network/sites/{other}/status"),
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

/// The second catalogue plugin the policy save test needs, beside
/// [`PROBE_PLUGIN`] (both taken under [`PROBE_TURN`]).
const PROBE_PLUGIN_2: &str = "bg4j_admin_probe_two";

/// The stored policy of `plugin`, from the database.
async fn stored_policy(app: &TestApp, plugin: &str) -> Option<String> {
    sqlx::query_scalar("SELECT policy FROM plugin_site_policy WHERE plugin = $1")
        .bind(plugin)
        .fetch_optional(&app.db)
        .await
        .unwrap()
}

/// Two administrators' policy forms, opened before either saves, each
/// changing a different plugin: both changes stand. A form whose plugin was
/// changed by someone else since it was opened saves nothing, the plugin it
/// did not conflict on included.
#[test]
fn a_policy_form_opened_before_another_save_never_undoes_it() {
    run_test(async {
        let app = host_app();
        PROBE_TURN.hold().await;
        // Another process's last change reaches this one's snapshot on a
        // cache generation bump, a moment later; read what is stored now.
        site_plugins::reload(&app.db)
            .await
            .expect("reload the site plugins");
        let db = app.db.clone();
        defer_cleanup(move || async move {
            for plugin in [PROBE_PLUGIN, PROBE_PLUGIN_2] {
                for sql in [
                    "DELETE FROM plugin_tenant WHERE plugin = $1",
                    "DELETE FROM plugin_site_policy WHERE plugin = $1",
                    "DELETE FROM plugin_status WHERE name = $1",
                ] {
                    let _ = sqlx::query(sql).bind(plugin).execute(&db).await;
                }
                host_app().state.set_plugin_enabled(plugin, false);
            }
            let _ = site_plugins::reload(&db).await;
        });
        for plugin in [PROBE_PLUGIN, PROBE_PLUGIN_2] {
            trovato_kernel::plugin::status::install_plugin(&app.db, plugin, "1.0.0")
                .await
                .expect("put the probe in the catalogue");
            app.state.set_plugin_enabled(plugin, true);
        }
        let admin = account(app, "admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let form = "network_plugin_policy_form";
        let open = || async {
            let (status, html) = get(app, NETWORK_HOST, &cookies, "/admin/network/plugins").await;
            assert_eq!(status, StatusCode::OK);
            html
        };

        // Both forms opened, each showing both plugins as `required`.
        let first = open().await;
        let second = open().await;
        assert!(
            first.contains(&format!("name=\"was-{PROBE_PLUGIN}\"")),
            "each select carries the policy it was shown with: {first}"
        );
        // A browser posts every select, changed or not.
        let all = |one: &str, two: &str| {
            format!(
                "policy-{PROBE_PLUGIN}={one}&was-{PROBE_PLUGIN}=required\
                 &policy-{PROBE_PLUGIN_2}={two}&was-{PROBE_PLUGIN_2}=required"
            )
        };
        let (status, _) = post(
            app,
            NETWORK_HOST,
            &cookies,
            "/admin/network/plugins",
            format!(
                "{}&{}",
                form_fields(&first, form),
                all("operator_assigned", "required")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let (status, _) = post(
            app,
            NETWORK_HOST,
            &cookies,
            "/admin/network/plugins",
            format!(
                "{}&{}",
                form_fields(&second, form),
                all("required", "network_only")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            stored_policy(app, PROBE_PLUGIN).await.as_deref(),
            Some("operator_assigned"),
            "the second form's untouched select did not undo the first save"
        );
        assert_eq!(
            stored_policy(app, PROBE_PLUGIN_2).await.as_deref(),
            Some("network_only")
        );

        // A form opened now, then the first plugin changed elsewhere: the
        // form's save of both plugins stores neither.
        let third = open().await;
        site_plugins::set_policy(&app.db, PROBE_PLUGIN, site_plugins::SitePolicy::SiteChoice)
            .await
            .expect("another administrator's change");
        let response = app
            .request_with_cookies(
                Request::post("/admin/network/plugins")
                    .header(header::HOST, NETWORK_HOST)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "{}&policy-{PROBE_PLUGIN}=network_only&was-{PROBE_PLUGIN}=operator_assigned\
                         &policy-{PROBE_PLUGIN_2}=required&was-{PROBE_PLUGIN_2}=network_only",
                        form_fields(&third, form)
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "shown again, not saved");
        let html = text_of(response).await;
        assert!(
            html.contains("Another administrator changed this policy"),
            "{html}"
        );
        assert_eq!(
            stored_policy(app, PROBE_PLUGIN).await.as_deref(),
            Some("site_choice"),
            "the other administrator's change stands"
        );
        assert_eq!(
            stored_policy(app, PROBE_PLUGIN_2).await.as_deref(),
            Some("network_only"),
            "all or none: the plugin with no conflict was not saved either"
        );
    });
}

/// The status action takes only its two buttons' values: a token-valid post
/// with no value, or another, leaves the site enabled.
#[test]
fn a_status_post_without_a_choice_changes_nothing() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (machine, tenant) = seed_site(app, "bg4j-st", owner.id).await;
        let page = format!("/admin/network/sites/{machine}");
        let action = format!("{page}/status");
        for fields in ["", "enabled=yes"] {
            let (status, location) = submit(
                app,
                &cookies,
                &page,
                "network_site_actions_form",
                &action,
                fields,
            )
            .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{fields:?}");
            assert_eq!(location.as_deref(), Some(page.as_str()));
            let enabled: bool = sqlx::query_scalar("SELECT status FROM tenant WHERE id = $1")
                .bind(tenant)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert!(enabled, "{fields:?} left the site enabled");
        }
    });
}

/// A site no name matches is the not found page; a lookup the database
/// fails is a server error, never reported as a missing site.
#[test]
fn a_failed_site_lookup_is_a_server_error_not_a_missing_site() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;
        let (status, _) = get(
            app,
            NETWORK_HOST,
            &cookies,
            &format!("/admin/network/sites/bg4j-none-{}", suffix()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // PostgreSQL refuses a NUL byte in text: the lookup itself fails.
        let (status, _) = get(app, NETWORK_HOST, &cookies, "/admin/network/sites/a%00b").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    });
}

/// The `<title>` of an admin page, between its tags.
fn title_of(html: &str) -> &str {
    let start = html.find("<title>").expect("a title") + "<title>".len();
    let end = start + html[start..].find("</title>").expect("a closed title");
    &html[start..end]
}

/// A hosted site's screen is headed with that site's name, and its title
/// still ends with the main site's name, as on every other admin page.
#[test]
fn a_site_screen_title_ends_with_the_main_site_name() {
    run_test(async {
        let app = host_app();
        let admin = account(app, "admin", true).await;
        let owner = account(app, "owner", false).await;
        let (machine, _) = seed_site(app, "bg69-title", owner.id).await;
        let cookies = login_as(app, NETWORK_HOST, &admin.name).await;

        let (status, list) = get(app, NETWORK_HOST, &cookies, "/admin/network/sites").await;
        assert_eq!(status, StatusCode::OK);
        let main_site = title_of(&list)
            .rsplit(", ")
            .next()
            .expect("the list's title names the main site")
            .to_string();
        assert_ne!(main_site, "bg69-title", "premise: two different names");

        let (status, page) = get(
            app,
            NETWORK_HOST,
            &cookies,
            &format!("/admin/network/sites/{machine}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            page.contains("<h1") && page.contains(">bg69-title</h1>"),
            "the heading names the managed site"
        );
        let title = title_of(&page);
        assert!(
            title.starts_with("bg69-title, "),
            "the title leads with the heading: {title}"
        );
        assert!(
            title.ends_with(&format!(", {main_site}")),
            "the title ends with the main site's name {main_site:?}: {title}"
        );
        assert_eq!(
            title.matches("bg69-title").count(),
            1,
            "the managed site's name is in the title once: {title}"
        );
    });
}

/// Removing a domain and making it primary take one lock on the site: a
/// removal waiting on a promotion of the same domain is refused once the
/// promotion commits, and a promotion waiting on the removal of its domain
/// is refused with the old primary still primary, never reported as done.
#[test]
fn removing_and_promoting_a_domain_never_interleave() {
    run_test(async {
        let app = host_app();
        let owner = account(app, "owner", false).await;
        let (machine, tenant) = seed_site(app, "bg4j-lk", owner.id).await;
        let primary = format!("{machine}.{BASE_DOMAIN}");
        let extra = format!("extra-{machine}.example.org");
        let other = format!("other-{machine}.example.org");
        for hostname in [&extra, &other] {
            tenant_service::add_domain(
                &app.db,
                &machine,
                hostname,
                Some(BASE_DOMAIN),
                Some(NETWORK_HOST),
            )
            .await
            .expect("a second domain");
        }
        let primary_of = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT hostname FROM tenant_domain WHERE tenant_id = $1 AND is_primary",
            )
            .bind(tenant)
            .fetch_all(&app.db)
            .await
            .unwrap()
        };
        let lock = "SELECT id FROM tenant WHERE id = $1 FOR UPDATE";

        // A promotion holds the lock; the removal of the same domain waits.
        let mut held = app.db.begin().await.unwrap();
        sqlx::query(lock)
            .bind(tenant)
            .execute(&mut *held)
            .await
            .unwrap();
        let removal = tokio::spawn({
            let (db, machine, extra) = (app.db.clone(), machine.clone(), extra.clone());
            async move { tenant_service::remove_domain(&db, &machine, &extra).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !removal.is_finished(),
            "the removal waits for the site's lock"
        );
        sqlx::query("UPDATE tenant_domain SET is_primary = FALSE WHERE tenant_id = $1")
            .bind(tenant)
            .execute(&mut *held)
            .await
            .unwrap();
        sqlx::query("UPDATE tenant_domain SET is_primary = TRUE WHERE hostname = $1")
            .bind(&extra)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
        let refused = removal
            .await
            .unwrap()
            .expect_err("the domain is primary now");
        assert_eq!(
            refused.downcast_ref::<tenant_service::Refusal>(),
            Some(&tenant_service::Refusal::PrimaryDomain(extra.clone()))
        );
        assert_eq!(primary_of().await, vec![extra.clone()], "one primary, kept");

        // A removal holds the lock; the promotion of the removed domain waits
        // and is refused, the primary unchanged.
        let mut held = app.db.begin().await.unwrap();
        sqlx::query(lock)
            .bind(tenant)
            .execute(&mut *held)
            .await
            .unwrap();
        let promotion = tokio::spawn({
            let (db, machine, other) = (app.db.clone(), machine.clone(), other.clone());
            async move { tenant_service::set_primary_domain(&db, &machine, &other).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !promotion.is_finished(),
            "the promotion waits for the site's lock"
        );
        sqlx::query("DELETE FROM tenant_domain WHERE hostname = $1")
            .bind(&other)
            .execute(&mut *held)
            .await
            .unwrap();
        held.commit().await.unwrap();
        let refused = promotion.await.unwrap().expect_err("the domain is gone");
        assert!(
            matches!(
                refused.downcast_ref::<tenant_service::Refusal>(),
                Some(tenant_service::Refusal::NotADomainOfSite { .. })
            ),
            "{refused:#}"
        );
        assert_eq!(
            primary_of().await,
            vec![extra],
            "the site keeps its primary"
        );
        assert!(!primary.is_empty());
    });
}

/// A create or a domain addition that passes the check for a free name but
/// loses the race to another one committed meanwhile is refused beside its
/// field, as the check would have refused it: never a server error.
#[test]
fn a_name_taken_during_a_create_is_refused_as_taken() {
    run_test(async {
        let app = host_app();
        let owner = account(app, "owner", false).await;

        // Another create of the same machine name, not yet committed: the
        // check sees nothing, the insert waits, then loses.
        let machine = format!("bg4j-race-{}", suffix());
        own_site(app, &machine);
        let mut other = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO tenant (id, name, machine_name, status, created) \
             VALUES (gen_random_uuid(), 'other', $1, TRUE, 0)",
        )
        .bind(&machine)
        .execute(&mut *other)
        .await
        .unwrap();
        let create = tokio::spawn({
            let (db, machine, owner) = (app.db.clone(), machine.clone(), owner.id);
            async move {
                tenant_service::create_site(
                    &db,
                    "Race",
                    &machine,
                    owner,
                    Some(BASE_DOMAIN),
                    Some(NETWORK_HOST),
                    None,
                )
                .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        other.commit().await.unwrap();
        let refused = create.await.unwrap().expect_err("the name was taken");
        assert_eq!(
            refused.downcast_ref::<tenant_service::Refusal>(),
            Some(&tenant_service::Refusal::MachineNameTaken(machine.clone()))
        );

        // The same for a domain another site takes while it is added.
        let (site_a, _) = seed_site(app, "bg4j-ra", owner.id).await;
        let (site_b, tenant_b) = seed_site(app, "bg4j-rb", owner.id).await;
        let hostname = format!("race-{}.example.org", suffix());
        let mut other = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO tenant_domain (id, tenant_id, hostname, is_primary, created) \
             VALUES (gen_random_uuid(), $1, $2, FALSE, 0)",
        )
        .bind(tenant_b)
        .bind(&hostname)
        .execute(&mut *other)
        .await
        .unwrap();
        let add = tokio::spawn({
            let (db, site_a, hostname) = (app.db.clone(), site_a.clone(), hostname.clone());
            async move {
                tenant_service::add_domain(
                    &db,
                    &site_a,
                    &hostname,
                    Some(BASE_DOMAIN),
                    Some(NETWORK_HOST),
                )
                .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        other.commit().await.unwrap();
        let refused = add.await.unwrap().expect_err("the domain was taken");
        assert_eq!(
            refused.downcast_ref::<tenant_service::Refusal>(),
            Some(&tenant_service::Refusal::HostnameTaken {
                hostname,
                holder: site_b,
            })
        );
    });
}
