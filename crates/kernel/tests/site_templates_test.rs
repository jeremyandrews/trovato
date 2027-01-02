#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A new site's own copies of the network's roles, `trovato site
//! adopt-template`, and the catalogue of what the code ships (hosted tenancy
//! part S4, `docs/design/hosted-tenancy.md`, "Catalogue definitions,
//! templates and a site's own").
//!
//! 1. A new site gets its own copy of every ordinary network role, those a
//!    plugin seeded and those an operator wrote, holding only what a site
//!    role may hold. The implicit roles, administrator roles and roles left
//!    with no permission are not copied, and a name the site already has
//!    keeps the site's own role. Each copy records its origin.
//! 2. A copy is the site's own: the network's role and the site's copy
//!    change independently, and only the site's owner gives it to anyone.
//! 3. `trovato site adopt-template` gives an existing site a template's copy,
//!    changes nothing the second time, and with `--replace` puts the
//!    template's permissions on the copy. Unknown sites, kinds and roles are
//!    refused with nothing changed.
//! 4. A site creation that fails leaves no site, role or origin row.
//! 5. A fresh install's catalogue matches every stored definition; an
//!    operator's edit of a shipped gather survives a restart and is reported
//!    as edited (`trovato site catalogue`).
//!
//! The roles the plugins seed come from the plugins' own migrations, run by
//! booting the kernel with them enabled. Every site, account, role, trigger
//! and scratch database a test makes is removed by a cleanup registered where
//! it is made. Network roles another test makes at the same time may be
//! copied into these tests' sites too, so each assertion names its own roles.
//!
//! Requires Postgres + Redis and the plugins built
//! (`./scripts/ci-build-plugins.sh`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::role::site_role_may_hold;
use trovato_kernel::models::{Role, User};
use trovato_kernel::services::{site_roles, tenant_service};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s4-templates.invalid";
const BASE_DOMAIN: &str = "bg57s4-templates.invalid";
const PASSWORD: &str = "test-password-123";

/// The plugins that seed network roles a site gets a copy of.
const ROLE_PLUGINS: [&str; 5] = [
    "trovato_categories",
    "trovato_comments",
    "trovato_media",
    "trovato_oauth2",
    "trovato_redirects",
];

/// The roles those plugins seed, and whether a site gets a copy:
/// `oauth_admin` holds only `administer oauth clients`, which no site role
/// may hold, so it is left with nothing and not copied.
const PLUGIN_ROLES: [(&str, bool); 5] = [
    ("category_admin", true),
    ("comment_moderator", true),
    ("media_admin", true),
    ("oauth_admin", false),
    ("redirect_admin", true),
];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The `host` mode app every test here shares, booted once with the plugins
/// that seed roles enabled, so their migrations have run.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::boot_with_plugins_enabled(&ROLE_PLUGINS, |config| {
                config.plugins_dirs = vec![common::project_root().join("plugins")];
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
    Uuid::now_v7().simple().to_string()[18..].to_string()
}

fn enc(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

// ---------------------------------------------------------------------------
// Sites and roles
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
}

/// Remove the site `machine` with every row it holds, when the test ends.
fn clean_up_site(machine: &str) {
    let (db, machine) = (app().db.clone(), machine.to_string());
    defer_cleanup(move || async move {
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                .bind(&machine)
                .fetch_optional(&db)
                .await
                .expect("look up the site for cleanup");
        let Some(tenant) = tenant else { return };
        for sql in [
            "DELETE FROM mail_outbox WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            // The events of its roles name them only in their details.
            "DELETE FROM security_audit_log WHERE details->>'role_id' IN \
             (SELECT id::text FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            if let Err(e) = sqlx::query(sql).bind(tenant).execute(&db).await {
                panic!("cleanup of site {machine} failed at {sql}: {e}");
            }
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
}

/// A site owned by a new account `owner` with [`PASSWORD`], made through the
/// production service and removed when the test ends.
async fn seed_site(label: &str) -> Site {
    let app = app();
    let machine = format!("{label}-{}", suffix());
    clean_up_site(&machine);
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
    }
}

/// A network role `machine` holding `permissions`, removed when the test
/// ends (a test that deletes it earlier leaves the cleanup nothing to do).
async fn network_role(machine: &str, permissions: &[&str], is_admin: bool) -> Uuid {
    let db = &app().db;
    let role = Role::create_with_machine_name(db, machine, machine)
        .await
        .expect("create the network role");
    common::track_test_role(db, role.id);
    for p in permissions {
        Role::add_permission(db, role.id, p)
            .await
            .expect("grant the network role");
    }
    if is_admin {
        Role::set_is_admin(db, role.id, true)
            .await
            .expect("make the role an administrator role");
    }
    role.id
}

/// The network role `machine`'s id.
async fn network_role_id(machine: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id IS NULL AND machine_name = $1")
        .bind(machine)
        .fetch_optional(&app().db)
        .await
        .expect("look up the network role")
}

/// The site's own role `machine`: its id and what it holds, sorted.
async fn site_role(tenant: Uuid, machine: &str) -> Option<(Uuid, Vec<String>)> {
    let id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
            .bind(tenant)
            .bind(machine)
            .fetch_optional(&app().db)
            .await
            .expect("look up the site role")?;
    let id = id?;
    Some((id, Role::get_permissions(&app().db, id).await.unwrap()))
}

/// What the site's copy of `permissions` holds: what a site role may hold,
/// but the site's own AI permissions, which only its owner gives there.
fn site_holdable(tenant: Uuid, permissions: &[String]) -> Vec<String> {
    let mut held: Vec<String> = permissions
        .iter()
        .filter(|p| {
            site_role_may_hold(tenant, p)
                && !trovato_kernel::models::role::SITE_CHOSEN_PERMISSIONS.contains(&p.as_str())
        })
        .cloned()
        .collect();
    held.sort();
    held
}

/// The site's origin row for the role template `machine`: the template's
/// hash and the copy's role id.
async fn origin(tenant: Uuid, machine: &str) -> Option<(String, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT template_sha256, role_id FROM template_origin \
         WHERE tenant_id = $1 AND kind = 'role' AND template_id = $2",
    )
    .bind(tenant)
    .bind(machine)
    .fetch_optional(&app().db)
    .await
    .expect("read the origin row")
}

/// The whole origin row of the role template `machine`, when the copy was
/// made or replaced included.
async fn origin_row(tenant: Uuid, machine: &str) -> Option<(String, Option<Uuid>, i64)> {
    sqlx::query_as(
        "SELECT template_sha256::text, role_id, copied FROM template_origin \
         WHERE tenant_id = $1 AND kind = 'role' AND template_id = $2",
    )
    .bind(tenant)
    .bind(machine)
    .fetch_optional(&app().db)
    .await
    .expect("read the origin row")
}

/// The template ids of every origin row the site has.
async fn origins_of(tenant: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT template_id FROM template_origin WHERE tenant_id = $1 ORDER BY template_id",
    )
    .bind(tenant)
    .fetch_all(&app().db)
    .await
    .expect("read the origin rows")
}

/// The security events recorded about the role `id`, oldest first, by kind.
async fn events(id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT kind FROM security_audit_log WHERE details->>'role_id' = $1 ORDER BY id",
    )
    .bind(id.to_string())
    .fetch_all(&app().db)
    .await
    .expect("read the events")
}

// ---------------------------------------------------------------------------
// Requests and the command line
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host, with their cookies.
struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    fn anonymous(host: &str) -> Self {
        Self {
            host: host.to_string(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    /// Sign `name` in: the status and the browser.
    async fn try_sign_in(host: &str, name: &str) -> (StatusCode, Self) {
        let mut browser = Self::anonymous(host);
        let response = app()
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &browser.ip)
                    .body(Body::from(
                        json!({ "username": name, "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        browser.cookies = extract_cookies(&response);
        (status, browser)
    }

    async fn sign_in(host: &str, name: &str) -> Self {
        let (status, browser) = Self::try_sign_in(host, name).await;
        assert_eq!(status, StatusCode::OK, "sign {name} in on {host}");
        browser
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        body: String,
    ) -> (StatusCode, String) {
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
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn status(&self, path: &str) -> StatusCode {
        self.send(Request::get(path), String::new()).await.0
    }

    async fn page(&self, path: &str) -> String {
        let (status, body) = self.send(Request::get(path), String::new()).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    /// Open `path` and post its form `form_id` back with `fields` added.
    async fn submit(&self, path: &str, form_id: &str, fields: &str) -> (StatusCode, String) {
        let html = self.page(path).await;
        let mut body = form_fields(&html, form_id);
        body.push('&');
        body.push_str(fields);
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }
}

/// Run the `trovato` binary against `database_url`: whether it succeeded,
/// and everything it printed.
async fn cli_on(database_url: &str, args: &[&str]) -> (bool, String) {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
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
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

async fn cli(args: &[&str]) -> (bool, String) {
    cli_on(&trovato_test_utils::env::database_url(), args).await
}

// ---------------------------------------------------------------------------
// A new site's copies
// ---------------------------------------------------------------------------

/// A new site has its own copy of each plugin seeded role and each role an
/// operator wrote, holding exactly what a site role may hold of it, and no
/// copy of an implicit role, an administrator role, or a role every
/// permission of which is the network's. Each copy records where it came
/// from, and its storage key carries the site.
#[test]
fn a_new_site_copies_the_networks_ordinary_roles() {
    run_test(async {
        let app = app();
        let sfx = suffix();
        let written = format!("s4_desk_{sfx}");
        network_role(
            &written,
            &[
                "access administration pages",
                "administer site members",
                // Network only: left out of the copy.
                "administer site configuration",
                "administer users",
                // The site's own AI: only its owner gives it there.
                "use ai",
                "configure ai",
            ],
            false,
        )
        .await;
        let network_only = format!("s4_netonly_{sfx}");
        network_role(
            &network_only,
            &["administer site configuration", "administer users"],
            false,
        )
        .await;
        let empty = format!("s4_empty_{sfx}");
        network_role(&empty, &[], false).await;
        let admin = format!("s4_admin_{sfx}");
        network_role(&admin, &["access administration pages"], true).await;

        let site = seed_site("s4new").await;

        let mut expected = vec![written.clone()];
        for (name, copied) in PLUGIN_ROLES {
            let id = network_role_id(name)
                .await
                .unwrap_or_else(|| panic!("premise: the plugin seeded network role {name}"));
            let network = Role::get_permissions(&app.db, id).await.unwrap();
            let copy = site_role(site.tenant, name).await;
            if copied {
                expected.push(name.to_string());
                let (copy_id, held) = copy.unwrap_or_else(|| panic!("no copy of {name}"));
                assert_eq!(held, site_holdable(site.tenant, &network), "{name}");
                assert!(!held.is_empty(), "{name}");
                let (_, role_id) = origin(site.tenant, name).await.expect("an origin row");
                assert_eq!(role_id, Some(copy_id), "{name}'s origin names its copy");
            } else {
                assert!(copy.is_none(), "{name} holds only network permissions");
                assert!(origin(site.tenant, name).await.is_none(), "{name}");
            }
        }

        let (copy_id, held) = site_role(site.tenant, &written).await.expect("a copy");
        assert_eq!(
            held,
            ["access administration pages", "administer site members"]
        );
        let (hash, role_id) = origin(site.tenant, &written).await.expect("an origin row");
        assert_eq!(role_id, Some(copy_id));
        assert_eq!(hash.len(), 64, "a SHA-256 in hex: {hash}");
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        let (storage, label, is_admin): (String, Option<String>, bool) =
            sqlx::query_as("SELECT name, local_name, is_admin FROM roles WHERE id = $1")
                .bind(copy_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(storage, format!("{written}@{}", site.tenant));
        assert_eq!(label.as_deref(), Some(written.as_str()));
        assert!(!is_admin);
        assert!(
            events(copy_id).await.is_empty(),
            "a site's creation stands for its roles, as for its seeded ones"
        );

        for name in [&network_only, &empty, &admin] {
            assert!(site_role(site.tenant, name).await.is_none(), "{name}");
            assert!(origin(site.tenant, name).await.is_none(), "{name}");
        }
        let origins = origins_of(site.tenant).await;
        for name in [
            "anonymous",
            "authenticated",
            "administrator",
            "system",
            "owner",
            "author",
            "moderator",
        ] {
            assert!(!origins.iter().any(|o| o == name), "{name} in {origins:?}");
        }
        for name in &expected {
            assert!(origins.contains(name), "{name} in {origins:?}");
        }
        let admins: Vec<String> =
            sqlx::query_scalar("SELECT machine_name FROM roles WHERE tenant_id = $1 AND is_admin")
                .bind(site.tenant)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(admins, ["owner"], "only the site's own owner role");
    });
}

/// A network role with the name of a role every site has never touches the
/// site's own: the site's `owner` keeps exactly what it holds, and no origin
/// row says otherwise.
#[test]
fn a_sites_own_owner_is_never_a_copy() {
    run_test(async {
        let app = app();
        let sfx = suffix();
        let before = seed_site("s4own").await;
        let owner_before = site_role(before.tenant, "owner").await.expect("owner");

        // Every run of this test writes the network's roles of these names,
        // so one runs at a time across processes: the lock goes with the
        // transaction, when the test ends or fails.
        let mut one_at_a_time = app.db.begin().await.unwrap();
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('site_templates_test: reserved names'))",
        )
        .execute(&mut *one_at_a_time)
        .await
        .unwrap();
        let mut made = Vec::new();
        for name in ["owner", "author", "moderator"] {
            assert!(
                network_role_id(name).await.is_none(),
                "premise: the network has no role {name} but this test's"
            );
            made.push(
                network_role(
                    name,
                    &["administer site members", "view own site mail"],
                    false,
                )
                .await,
            );
        }
        let site = seed_site("s4own").await;
        for id in made {
            Role::delete(&app.db, id).await.unwrap();
        }
        one_at_a_time.rollback().await.unwrap();
        let owner = site_role(site.tenant, "owner").await.expect("owner");
        assert_eq!(
            owner.1, owner_before.1,
            "the site's owner holds what every owner holds"
        );
        let author_before = site_role(before.tenant, "author").await.unwrap().1;
        let author = site_role(site.tenant, "author").await.unwrap().1;
        assert_eq!(author, author_before);
        let moderator_before = site_role(before.tenant, "moderator").await.unwrap().1;
        let moderator = site_role(site.tenant, "moderator").await.unwrap().1;
        assert_eq!(moderator, moderator_before);
        for name in ["owner", "author", "moderator"] {
            assert!(origin(site.tenant, name).await.is_none(), "{name} {sfx}");
        }
    });
}

/// Changing or deleting the network's role changes nothing on a site, and
/// changing one site's copy changes nothing on the network or another site.
#[test]
fn a_copy_and_its_template_change_apart() {
    run_test(async {
        let app = app();
        let name = format!("s4_apart_{}", suffix());
        let template = network_role(
            &name,
            &["access administration pages", "administer site members"],
            false,
        )
        .await;
        let a = seed_site("s4a").await;
        let b = seed_site("s4b").await;
        let held = vec![
            "access administration pages".to_string(),
            "administer site members".to_string(),
        ];
        assert_eq!(site_role(a.tenant, &name).await.unwrap().1, held);
        assert_eq!(site_role(b.tenant, &name).await.unwrap().1, held);
        let a_origin = origin(a.tenant, &name).await.unwrap();

        // The site's copy changes alone.
        site_roles::remove_permissions(&app.db, &a.machine, &name, &["administer site members"])
            .await
            .unwrap();
        assert_eq!(
            site_role(a.tenant, &name).await.unwrap().1,
            ["access administration pages"]
        );
        assert_eq!(
            Role::get_permissions(&app.db, template).await.unwrap(),
            held
        );
        assert_eq!(site_role(b.tenant, &name).await.unwrap().1, held);

        // The network's role changes alone.
        Role::add_permission(&app.db, template, "view own site mail")
            .await
            .unwrap();
        Role::remove_permission(&app.db, template, "access administration pages")
            .await
            .unwrap();
        assert_eq!(
            site_role(a.tenant, &name).await.unwrap().1,
            ["access administration pages"]
        );
        assert_eq!(site_role(b.tenant, &name).await.unwrap().1, held);

        // Deleted on the network, every copy stays, and so does its origin.
        assert!(Role::delete(&app.db, template).await.unwrap());
        assert_eq!(
            site_role(a.tenant, &name).await.unwrap().1,
            ["access administration pages"]
        );
        assert_eq!(site_role(b.tenant, &name).await.unwrap().1, held);
        assert_eq!(origin(a.tenant, &name).await.unwrap(), a_origin);
    });
}

/// Nobody is given a copy: the site's owner gives it, on their site, and it
/// grants there what it holds. The network role's own assignment grants
/// nothing on the site.
#[test]
fn only_the_sites_owner_gives_a_copy() {
    run_test(async {
        let app = app();
        let name = format!("s4_give_{}", suffix());
        let template = network_role(
            &name,
            &["access administration pages", "administer site members"],
            false,
        )
        .await;
        // A network account holding the template on the network.
        let network_name = common::username("s4net");
        app.create_test_user(
            &network_name,
            PASSWORD,
            &format!("{network_name}@{BASE_DOMAIN}"),
        )
        .await;
        let network_user = User::find_by_name(&app.db, &network_name)
            .await
            .unwrap()
            .expect("the network account");
        {
            let (db, id) = (app.db.clone(), network_user.id);
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await;
            });
        }
        Role::assign_to_user(&app.db, network_user.id, template)
            .await
            .unwrap();

        let site = seed_site("s4give").await;
        let (copy, _) = site_role(site.tenant, &name).await.expect("a copy");
        let members: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_tenant_role WHERE tenant_id = $1 AND role_id = $2",
        )
        .bind(site.tenant)
        .bind(copy)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(members, 0, "nobody is given a copy");

        // A person of the site, holding only `author`.
        let alice = trovato_kernel::tenant_scope::scope(
            trovato_kernel::tenant_scope::Scope {
                tenant: site.tenant,
                network_host: false,
            },
            User::create(
                &app.db,
                trovato_kernel::models::CreateUser {
                    name: "alice".to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("alice-{}@{BASE_DOMAIN}", site.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create alice");
        site_roles::add_member(&app.db, &site.machine, "alice", &["author"])
            .await
            .unwrap();
        let member = Browser::sign_in(&site.host, "alice").await;
        assert_eq!(member.status("/admin/people").await, StatusCode::FORBIDDEN);

        // The network account holds the template, and that is nothing here:
        // it is not an account of the site, and holds nothing on it.
        let (status, _) = Browser::try_sign_in(&site.host, &network_name).await;
        assert_ne!(
            status,
            StatusCode::OK,
            "a network account on the site's host"
        );
        let held = site_roles::held_roles(&app.db, site.tenant, &[network_user.id])
            .await
            .unwrap();
        assert!(held.is_empty(), "{held:?}");

        // The owner gives the copy on the account form.
        let owner = Browser::sign_in(&site.host, "owner").await;
        let roles = owner.page("/admin/people/roles").await;
        assert!(roles.contains(&format!("<code>{name}</code>")), "{roles}");
        let author = site_role(site.tenant, "author").await.unwrap().0;
        let edit = format!("/admin/people/{}/edit", alice.id);
        let fields = format!(
            "name=alice&mail={}&display_name=&status=1&role_{author}=1&role_{copy}=1",
            enc(&alice.mail)
        );
        let (status, body) = owner.submit(&edit, "user_form", &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "not saved: {body}");
        assert_eq!(member.status("/admin/people").await, StatusCode::OK);
        // The network's role, unchanged, still holds both and is still held
        // by the network account alone.
        assert_eq!(
            Role::get_permissions(&app.db, template).await.unwrap(),
            ["access administration pages", "administer site members"]
        );
    });
}

// ---------------------------------------------------------------------------
// trovato site adopt-template
// ---------------------------------------------------------------------------

/// A site made before the template existed gets it with `adopt-template`,
/// a second run changes nothing and says so, and `--replace` puts the
/// template's permissions on the site's copy, printing what it adds and
/// removes, with the events every role change writes.
#[test]
fn adopt_template_copies_once_and_replaces_on_request() {
    run_test(async {
        let app = app();
        let site = seed_site("s4adopt").await;
        let name = format!("s4_late_{}", suffix());
        let template = network_role(
            &name,
            &[
                "access administration pages",
                "administer site members",
                "administer users",
                // The site's own AI: never copied, and never taken away.
                "use ai",
            ],
            false,
        )
        .await;
        assert!(site_role(site.tenant, &name).await.is_none(), "premise");

        let (ok, out) = cli(&["site", "adopt-template", &site.machine, "role", &name]).await;
        assert!(ok, "{out}");
        assert!(out.contains("access administration pages"), "{out}");
        let (copy, held) = site_role(site.tenant, &name).await.expect("adopted");
        assert_eq!(
            held,
            ["access administration pages", "administer site members"]
        );
        let first = origin(site.tenant, &name).await.expect("an origin row");
        assert_eq!(first.1, Some(copy));
        assert_eq!(
            events(copy).await,
            ["role.created", "role.permissions_changed"],
            "the events adding a site role writes"
        );

        let (ok, again) = cli(&["site", "adopt-template", &site.machine, "role", &name]).await;
        assert!(ok, "{again}");
        assert!(again.contains("nothing changed"), "{again}");
        assert_eq!(
            site_role(site.tenant, &name).await.unwrap(),
            (copy, held.clone())
        );
        assert_eq!(origin(site.tenant, &name).await.unwrap(), first);
        assert_eq!(events(copy).await.len(), 2, "no change, no event");

        // The template changes; adopting without --replace still keeps the
        // site's copy as it is.
        Role::add_permission(&app.db, template, "view own site mail")
            .await
            .unwrap();
        Role::remove_permission(&app.db, template, "administer site members")
            .await
            .unwrap();
        let (ok, again) = cli(&["site", "adopt-template", &site.machine, "role", &name]).await;
        assert!(ok && again.contains("nothing changed"), "{again}");
        assert_eq!(site_role(site.tenant, &name).await.unwrap().1, held);
        // The site's owner gives the copy an AI permission of the site's own.
        Role::add_permission(&app.db, copy, "configure ai")
            .await
            .unwrap();

        let (ok, replaced) = cli(&[
            "site",
            "adopt-template",
            &site.machine,
            "role",
            &name,
            "--replace",
        ])
        .await;
        assert!(ok, "{replaced}");
        let added = replaced
            .lines()
            .find(|l| l.starts_with("added: "))
            .unwrap_or_else(|| panic!("no added line: {replaced}"));
        let removed = replaced
            .lines()
            .find(|l| l.starts_with("removed: "))
            .unwrap_or_else(|| panic!("no removed line: {replaced}"));
        assert_eq!(added, "added: view own site mail");
        assert_eq!(removed, "removed: administer site members");
        assert_eq!(
            site_role(site.tenant, &name).await.unwrap(),
            (
                copy,
                vec![
                    "access administration pages".to_string(),
                    "configure ai".to_string(),
                    "view own site mail".to_string()
                ]
            )
        );
        let replaced_origin = origin(site.tenant, &name).await.unwrap();
        assert_ne!(
            replaced_origin.0, first.0,
            "the origin records the hash copied"
        );
        assert_eq!(
            events(copy).await,
            [
                "role.created",
                "role.permissions_changed",
                "role.permissions_changed"
            ]
        );

        // A copy time no write of this second could give, so that one
        // rewriting the row shows.
        sqlx::query(
            "UPDATE template_origin SET copied = 1 \
             WHERE tenant_id = $1 AND kind = 'role' AND template_id = $2",
        )
        .bind(site.tenant)
        .bind(&name)
        .execute(&app.db)
        .await
        .unwrap();
        let settled = origin_row(site.tenant, &name).await;
        assert_eq!(settled.as_ref().map(|o| o.2), Some(1));
        // Again with --replace: already the template's, nothing changes.
        let (ok, again) = cli(&[
            "site",
            "adopt-template",
            &site.machine,
            "role",
            &name,
            "--replace",
        ])
        .await;
        assert!(ok, "{again}");
        assert!(again.contains("nothing changed"), "{again}");
        assert_eq!(events(copy).await.len(), 3);
        assert_eq!(
            origin_row(site.tenant, &name).await,
            settled,
            "a replacement that changes nothing records nothing"
        );

        // A role the site made itself under a template's name, already
        // holding what the template gives, is no copy, before or after a
        // replacement that changes nothing.
        let own = format!("s4_own_{}", suffix());
        network_role(&own, &["access administration pages"], false).await;
        {
            let mut conn = app.db.acquire().await.unwrap();
            site_roles::create_role_in(
                &mut conn,
                site.tenant,
                &own,
                &["access administration pages"],
            )
            .await
            .unwrap();
        }
        for args in [vec![], vec!["--replace"]] {
            let mut command = vec!["site", "adopt-template", &site.machine, "role", &own];
            command.extend(args);
            let (ok, out) = cli(&command).await;
            assert!(ok && out.contains("nothing changed"), "{out}");
            assert!(origin(site.tenant, &own).await.is_none(), "{out}");
        }

        // A copy takes a label no role of the site has: here the template's
        // label and its machine name are both taken.
        let crowded = format!("s4_crowded_{}", suffix());
        network_role(&crowded, &["access administration pages"], false).await;
        site_roles::create_site_role(
            &app.db,
            &trovato_kernel::services::audit::AuditTrail::disabled(),
            site.tenant,
            &format!("s4_holder_{}", suffix()),
            &crowded,
        )
        .await
        .unwrap();
        let (ok, out) = cli(&["site", "adopt-template", &site.machine, "role", &crowded]).await;
        assert!(ok, "{out}");
        let label: String = sqlx::query_scalar(
            "SELECT COALESCE(local_name, machine_name)::text FROM roles \
             WHERE tenant_id = $1 AND machine_name = $2",
        )
        .bind(site.tenant)
        .bind(&crowded)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(label, format!("{crowded} 2"));
    });
}

/// An unknown site, an unknown kind, an unknown role and a role that is no
/// template are each refused in plain words, and nothing changes.
#[test]
fn adopt_template_refuses_what_it_cannot_copy() {
    run_test(async {
        let app = app();
        let site = seed_site("s4refuse").await;
        let name = format!("s4_known_{}", suffix());
        network_role(&name, &["access administration pages"], false).await;
        let admin = format!("s4_adm_{}", suffix());
        network_role(&admin, &["access administration pages"], true).await;
        let netonly = format!("s4_only_{}", suffix());
        network_role(&netonly, &["administer users"], false).await;
        // Made after the site, so the site holds a copy of none of them.
        assert!(site_role(site.tenant, &name).await.is_none(), "premise");
        let roles_before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM roles WHERE tenant_id = $1")
                .bind(site.tenant)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let origins_before = origins_of(site.tenant).await;

        let missing_site = format!("s4-no-such-{}", suffix());
        let cases: [(&[&str], &str); 7] = [
            (
                &["site", "adopt-template", &missing_site, "role", &name],
                "no such site",
            ),
            (
                &[
                    "site",
                    "adopt-template",
                    &site.machine,
                    "text_format",
                    &name,
                ],
                "the kinds are: role",
            ),
            (
                &[
                    "site",
                    "adopt-template",
                    &site.machine,
                    "role",
                    "s4_no_such_role",
                ],
                "the network has no role",
            ),
            (
                &["site", "adopt-template", &site.machine, "role", &admin],
                "administrator",
            ),
            (
                &["site", "adopt-template", &site.machine, "role", "anonymous"],
                "not a template",
            ),
            (
                &["site", "adopt-template", &site.machine, "role", "owner"],
                "not a template",
            ),
            (
                &["site", "adopt-template", &site.machine, "role", &netonly],
                "no permission a site role may hold",
            ),
        ];
        for (args, says) in cases {
            let (ok, out) = cli(args).await;
            assert!(!ok, "{args:?} must be refused:\n{out}");
            assert!(out.contains(says), "{args:?} says {says:?}:\n{out}");
            assert!(
                !out.contains("Error: error returned from database"),
                "a plain message:\n{out}"
            );
        }
        let roles_after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM roles WHERE tenant_id = $1")
                .bind(site.tenant)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(roles_after, roles_before, "no role was added");
        assert_eq!(origins_of(site.tenant).await, origins_before);
    });
}

// ---------------------------------------------------------------------------
// A creation that fails
// ---------------------------------------------------------------------------

/// A step of a site's creation that fails after its roles were copied
/// leaves no site, no role of it and no origin row: one transaction.
#[test]
fn a_failed_creation_leaves_no_site_role_or_origin() {
    run_test(async {
        let app = app();
        let sfx = suffix();
        let name = format!("s4_fail_{sfx}");
        network_role(&name, &["access administration pages"], false).await;
        let machine = format!("s4fail-{sfx}");
        clean_up_site(&machine);
        // Recording this site's origin fails, and only this site's.
        let function = format!("s4_refuse_origin_{sfx}");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE FUNCTION {function}() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF NEW.tenant_id IN (SELECT id FROM tenant WHERE machine_name = '{machine}') THEN \
                 RAISE EXCEPTION 's4 refused this origin'; \
               END IF; \
               RETURN NEW; \
             END $$"
        )))
        .execute(&app.db)
        .await
        .expect("the refusing function");
        {
            let (db, function) = (app.db.clone(), function.clone());
            defer_cleanup(move || async move {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "DROP TRIGGER IF EXISTS {function} ON template_origin"
                )))
                .execute(&db)
                .await
                .expect("drop the trigger");
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "DROP FUNCTION IF EXISTS {function}()"
                )))
                .execute(&db)
                .await
                .expect("drop the function");
            });
        }
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER {function} BEFORE INSERT ON template_origin \
             FOR EACH ROW EXECUTE FUNCTION {function}()"
        )))
        .execute(&app.db)
        .await
        .expect("the refusing trigger");

        let failed = tenant_service::create_site_with_new_owner(
            &app.db,
            "s4fail",
            &machine,
            "owner",
            "",
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
            None,
        )
        .await;
        let Err(refused) = failed else {
            panic!("the creation must fail");
        };
        let refused = format!("{refused:#}");
        assert!(
            refused.contains("s4 refused this origin"),
            "failed where: {refused}"
        );
        let left: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM tenant WHERE machine_name = $1), \
                    (SELECT COUNT(*) FROM tenant_domain WHERE hostname = $2), \
                    (SELECT COUNT(*) FROM roles r LEFT JOIN tenant t ON t.id = r.tenant_id \
                       WHERE r.tenant_id IS NOT NULL AND r.machine_name = $3 \
                         AND (t.id IS NULL OR t.machine_name = $1)), \
                    (SELECT COUNT(*) FROM template_origin o \
                       LEFT JOIN tenant t ON t.id = o.tenant_id \
                       WHERE o.template_id = $3 AND (t.id IS NULL OR t.machine_name = $1))",
        )
        .bind(&machine)
        .bind(format!("{machine}.{BASE_DOMAIN}"))
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(left, (0, 0, 0, 0), "the failed creation left rows");
    });
}

// ---------------------------------------------------------------------------
// The catalogue
// ---------------------------------------------------------------------------

/// `trovato site catalogue` on `database_url`: `(owner, kind, id, state)` per
/// line.
async fn catalogue(database_url: &str) -> Vec<(String, String, String, String)> {
    let (ok, out) = cli_on(database_url, &["site", "catalogue"]).await;
    assert!(ok, "trovato site catalogue:\n{out}");
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            assert_eq!(f.len(), 4, "owner, kind, id and state: {l:?}");
            (f[0].into(), f[1].into(), f[2].into(), f[3].into())
        })
        .collect()
}

/// Boot the kernel, with no plugin, on the scratch database `db`: a start.
async fn start_on(db: &trovato_test_utils::ScratchDb, plugins: &std::path::Path) -> TestApp {
    let (url, plugins) = (db.url(), plugins.to_path_buf());
    TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![plugins];
        config.disabled_plugins = Vec::new();
    })
    .await
}

/// On a fresh install every catalogue row matches the definition stored;
/// after an operator edits a shipped gather, a restart keeps the edit and the
/// catalogue reports it edited, and nothing else.
#[test]
fn the_catalogue_reports_an_edited_gather_and_keeps_the_edit() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg57s4_catalogue").await;
        // Installed as `trovato install` and the install form install a site:
        // that step ships a definition too (the `page` body's editor).
        assert!(
            trovato_kernel::services::install::finish_site_setup(
                db.pool(),
                "Catalogue",
                None,
                None
            )
            .await
            .is_ok(),
            "install the site"
        );
        let plugins = tempfile::tempdir().unwrap();
        let first = start_on(&db, plugins.path()).await;

        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT owner, kind, id, sha256 FROM catalogue_definition ORDER BY kind, id",
        )
        .fetch_all(&first.db)
        .await
        .unwrap();
        for kind in ["gather", "item_type", "text_format"] {
            assert!(
                rows.iter()
                    .any(|(owner, k, _, _)| owner == "kernel" && k == kind),
                "the kernel ships a {kind}: {rows:?}"
            );
        }
        assert!(
            rows.iter()
                .any(|(_, k, id, _)| k == "gather" && id == "core.all_items"),
            "{rows:?}"
        );
        let listed = catalogue(&db.url()).await;
        assert_eq!(listed.len(), rows.len(), "{listed:?}");
        for (owner, kind, id, state) in &listed {
            assert_eq!(state, "shipped", "{owner} {kind} {id} on a fresh install");
        }

        sqlx::query(
            "INSERT INTO site_gather_query (tenant_id, query_id, label, definition, display, \
                                            plugin, created, changed) \
             SELECT $1, query_id, 'Everything we have', definition, display, plugin, created, \
                    changed \
               FROM gather_query WHERE query_id = 'core.all_items'",
        )
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&first.db)
        .await
        .unwrap();
        // A row of an owner that ships nothing now goes at the next start; a
        // row of a plugin that ships definitions but is not enabled here
        // stays, as what it seeded stays while it is disabled.
        let hash = "0".repeat(64);
        for (owner, id) in [
            ("trovato_retired", "retired.listing"),
            ("trovato_media", "media.disabled_listing"),
        ] {
            sqlx::query(
                "INSERT INTO catalogue_definition (kind, id, owner, sha256, recorded) \
                 VALUES ('gather', $1, $2, $3, 0)",
            )
            .bind(id)
            .bind(owner)
            .bind(&hash)
            .execute(&first.db)
            .await
            .unwrap();
        }
        drop(first);
        let second = start_on(&db, plugins.path()).await;
        let label: String = sqlx::query_scalar(
            "SELECT label FROM site_gather_query WHERE query_id = 'core.all_items'",
        )
        .fetch_one(&second.db)
        .await
        .unwrap();
        assert_eq!(
            label, "Everything we have",
            "a start keeps the operator's edit"
        );
        let kept: Vec<(String, String)> = sqlx::query_as(
            "SELECT owner::text, id::text FROM catalogue_definition WHERE recorded = 0",
        )
        .fetch_all(&second.db)
        .await
        .unwrap();
        assert_eq!(
            kept,
            [(
                "trovato_media".to_string(),
                "media.disabled_listing".to_string()
            )],
            "the retired owner's row went, the disabled plugin's stayed"
        );
        let after: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT owner, kind, id, sha256 FROM catalogue_definition WHERE recorded <> 0 \
             ORDER BY kind, id",
        )
        .fetch_all(&second.db)
        .await
        .unwrap();
        assert_eq!(
            after, rows,
            "the shipped hashes are the code's, never the edit's"
        );
        for (owner, kind, id, state) in catalogue(&db.url()).await {
            let expected = match id.as_str() {
                "core.all_items" => "edited",
                "media.disabled_listing" => "missing",
                _ => "shipped",
            };
            assert_eq!(state, expected, "{owner} {kind} {id}");
        }
    });
}

/// Deleting a field of the main site's type waits for every site being made,
/// whose creation copies the type and the roles together: the site's copy has the
/// field then, and the grant over it is the site's own, which the main site's
/// deletion does not take away.
#[test]
fn a_field_deleted_while_a_site_is_made_waits_and_leaves_the_sites_own_grant() {
    run_test(async {
        let app = app();
        let site = seed_site("s4field").await;
        let kind = format!("s4f_{}", suffix());
        let view = format!("view field {kind} note");
        let (author, _) = site_role(site.tenant, "author").await.expect("author");

        // What a site's creation holds until it commits, and a grant a copy
        // of a network role carries, not yet committed.
        let mut making = app.db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock_shared(96, 2)")
            .execute(&mut *making)
            .await
            .unwrap();
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
            .bind(author)
            .bind(&view)
            .execute(&mut *making)
            .await
            .unwrap();

        let deleting = {
            let kind = kind.clone();
            tokio::spawn(async move {
                app.state
                    .roles()
                    .revoke_field_permissions(&kind, Some("note"))
                    .await
            })
        };
        // The deletion is seen waiting for the lock, never finished first.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            assert!(
                !deleting.is_finished(),
                "the field's deletion went ahead of the site being made"
            );
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
                 AND classid = 96 AND objid = 2 AND mode = 'ExclusiveLock' AND NOT granted)",
            )
            .fetch_one(&app.db)
            .await
            .unwrap();
            if waiting {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the deletion never asked for the lock"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        making.commit().await.unwrap();
        deleting.await.unwrap().unwrap();

        let left: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM role_permissions WHERE role_id = $1 AND permission = $2)",
        )
        .bind(author)
        .bind(&view)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(left, "the main site's deletion took the site's own grant");
    });
}
