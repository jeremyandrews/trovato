#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Each site has its own audit trail (BG57s26).
//!
//! What is done on a site, whether by a person, a tool, the assistant or a
//! job, is on that site's `/admin/reports/audit` and `/admin/reports/tools`,
//! on the operator's, and on no other site's, whichever way it is asked for.
//! A row that names no site is the operator's alone, and a row a network
//! administrator left on a site names nobody there.
//!
//! Requires Postgres + Redis. Each test makes its own sites and removes them
//! with everything on them.

mod common;

use std::collections::BTreeSet;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateUser, User};
use trovato_kernel::plugin::{DbPolicy, PluginInfo};
use trovato_kernel::services::audit::AuditActor;
use trovato_kernel::services::{site_roles, site_templates, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s26-audit.invalid";
const BASE_DOMAIN: &str = "bg57s26-audit.invalid";
const PASSWORD: &str = "test-password-123";

const PLUGIN: &str = "trovato_audit_log";
const AUDIT: &str = "/admin/reports/audit";
const TOOLS: &str = "/admin/reports/tools";
/// The stock gather over the audit log, as the JSON API runs it.
const API: &str = "/api/v1/query/audit_log_admin/execute";
const PERMISSION: &str = "view site audit trail";
/// What a site shows in place of a network administrator.
const NETWORK_ADMIN: &str = "Network administrator";
/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_site_owner_audit_trail.sql";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Held by a test that runs the placing job: the job reads every row there is,
/// so two at once, each with its own time since when accounts have a site, would
/// place each other's rows.
static PLACING: common::SiteLock = common::SiteLock::new("audit_placing");

/// A replay of the erasures deletes every account that is back, also one another
/// test just put back and is about to have replayed itself. `retention_test` takes
/// the same name.
static REPLAY: common::SiteLock = common::SiteLock::new("erasure_replay");

/// A `host` mode app.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let app = TestApp::with_config(|config| {
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.site_url = format!("https://{NETWORK_HOST}");
                    config.runtime.site_url = format!("https://{NETWORK_HOST}");
                })
                .await;
                // The plugin's own migrations make its table and its gather,
                // which an app built on a fresh database has not read yet.
                common::ensure_plugin_tables(&app, PLUGIN);
                app.ensure_plugin_enabled(PLUGIN).await;
                app.state
                    .gather()
                    .reload_from_db()
                    .await
                    .expect("reload gathers");
                app
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

/// The app with the audit log on.
async fn ready() -> &'static TestApp {
    common::ensure_plugin_tables(app(), PLUGIN);
    app().ensure_plugin_enabled(PLUGIN).await;
    app()
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

// ---------------------------------------------------------------------------
// Sites and accounts
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
    /// The name of its owner's account, which no other site has.
    owner_name: String,
}

/// Remove `tenant` with everything these tests leave on it when the test ends.
fn removed_at_the_end(tenant: Uuid) {
    let db = app().db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM audit_log WHERE user_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM tool_proposal WHERE tenant_id = $1",
            "DELETE FROM security_audit_log WHERE actor_id IN (SELECT id FROM users WHERE tenant_id = $1)",
            common::tiles::REMOVE_OF_SITE,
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
}

async fn seed_site(label: &str) -> Site {
    let app = ready().await;
    let machine = format!("{label}-{}", suffix());
    let owner_name = format!("owner-{machine}");
    let created = tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        &owner_name,
        &format!("{owner_name}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    removed_at_the_end(tenant);
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host: created.primary_domain.expect("a primary domain"),
        tenant,
        machine,
        owner: created.owner_id,
        owner_name,
    }
}

impl Site {
    /// An account of this site holding `role`, with [`PASSWORD`]: its name and
    /// id.
    async fn person(&self, label: &str, role: &str) -> (String, Uuid) {
        let name = format!("{label}-{}", self.machine);
        let user = tenant_scope::scope(
            scope_of(self.tenant),
            User::create(
                &app().db,
                CreateUser {
                    name: name.clone(),
                    password: PASSWORD.to_string(),
                    mail: format!("{name}@{BASE_DOMAIN}"),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create the account");
        site_roles::add_member(&app().db, &self.machine, &name, &[role])
            .await
            .expect("give the role");
        (name, user.id)
    }

    async fn sign_in(&self) -> Browser {
        Browser::sign_in(&self.host, &self.owner_name).await
    }

    /// `name` called here by `user` through `channel`.
    async fn tool(
        &self,
        user: Uuid,
        channel: Channel,
        name: &str,
        input: Value,
    ) -> Result<Value, ToolError> {
        tenant_scope::scope(
            scope_of(self.tenant),
            tools::invoke(
                &app().state,
                &Principal::session(user),
                channel,
                name,
                input,
                Mode::Execute,
            ),
        )
        .await
        .map(Invoked::into_value)
    }

    /// One audit row recorded here, as a write service records it in a
    /// request of `user` from `ip`.
    async fn record(&self, user: Option<Uuid>, ip: &str, entity_id: &str, details: Value) {
        let actor = AuditActor {
            user_id: user,
            ip: ip.to_string(),
            user_agent: String::new(),
        };
        tenant_scope::scope(
            scope_of(self.tenant),
            actor.scope(
                app()
                    .state
                    .audit_trail()
                    .record("update", "bg57s26", entity_id, None, details),
            ),
        )
        .await;
    }
}

/// An administrator of the network: its name, its address and its id.
struct Admin {
    name: String,
    mail: String,
    id: Uuid,
}

async fn network_admin() -> Admin {
    let app = ready().await;
    let name = common::username("bg57s26boss");
    let mail = format!("{name}@{BASE_DOMAIN}");
    app.create_test_admin(&name, PASSWORD, &mail).await;
    let id = common::user_id_of(app, &name).await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id = $1",
            "DELETE FROM audit_log WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
    });
    Admin { name, mail, id }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host.
struct Browser {
    host: String,
    cookies: String,
}

impl Browser {
    async fn sign_in(host: &str, name: &str) -> Self {
        let ip = common::test_ip_for(name);
        app().state.rate_limiter().reset("login", &ip).await.ok();
        let response = app()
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
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "sign {name} in on {host}"
        );
        Self {
            host: host.to_string(),
            cookies: extract_cookies(&response),
        }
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

    async fn get(&self, path: &str) -> (StatusCode, String) {
        self.send(Request::get(path), String::new()).await
    }

    async fn page(&self, path: &str) -> String {
        let (status, body) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{} {path}: {body}", self.host);
        body
    }

    /// The table of the report at `path`: its rows, without the filter form
    /// above them, which repeats what was searched for. Empty when it says
    /// that nothing was found.
    async fn rows(&self, path: &str) -> String {
        let html = self.page(path).await;
        html.split_once("<tbody>")
            .and_then(|(_, rest)| rest.split_once("</tbody>"))
            .map(|(rows, _)| rows.to_string())
            .unwrap_or_default()
    }

    /// How many rows the report at `path` lists.
    async fn count(&self, path: &str) -> usize {
        self.rows(path).await.matches("<tr>").count()
    }
}

async fn cell<T>(sql: &'static str, bind: &str) -> Vec<T>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
{
    sqlx::query_scalar(sql)
        .bind(bind)
        .fetch_all(&app().db)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// An audit row as the previous release writes one: no site named. Removed
/// when the test ends.
async fn older_audit(entity: (&str, &str), user: Option<Uuid>, ago: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO audit_log (id, action, entity_type, entity_id, user_id, ip_address, details, created) \
         VALUES ($1, 'update', $2, $3, $4, '192.0.2.77', '{}', $5)",
    )
    .bind(id)
    .bind(entity.0)
    .bind(entity.1)
    .bind(user)
    .bind(chrono::Utc::now().timestamp() - ago)
    .execute(&app().db)
    .await
    .expect("the previous release writes its row");
    let db = app().db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM audit_log WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// A tool row as the previous release writes one. Removed when the test ends.
async fn older_tool(user: Option<Uuid>, input: Value, outcome: &str, ago: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tool_invocation (id, created, tool, effect, channel, user_id, \
         credential_kind, input, outcome, duration_ms) \
         VALUES ($1, $2, 'item_update', 'write', 'api', $3, 'session', $4, $5, 1)",
    )
    .bind(id)
    .bind(chrono::Utc::now().timestamp() - ago)
    .bind(user)
    .bind(input)
    .bind(outcome)
    .execute(&app().db)
    .await
    .expect("the previous release writes its row");
    let db = app().db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// What is done on a site is on its own two reports and the operator's, and
/// on no other site's: by page, filter, search, API and direct address.
#[test]
fn what_is_done_on_a_site_shows_there_and_on_no_other_site() {
    run_test(async {
        let sites = [seed_site("bg57s26a").await, seed_site("bg57s26b").await];
        let boss = network_admin().await;
        let operator = Browser::sign_in(NETWORK_HOST, &boss.name).await;

        // On each site: an item saved and deleted, a role added, a call that
        // fails, one that is refused, one of the assistant's and a job's.
        let mut marks = Vec::new();
        for site in &sites {
            let title = format!("Title of {}", site.machine);
            let made = site
                .tool(
                    site.owner,
                    Channel::Form,
                    "item_create",
                    json!({ "content_type": "page", "title": title, "fields": {} }),
                )
                .await
                .expect("the owner creates an item");
            let item = made["id"].as_str().expect("the item's id").to_string();
            site.tool(
                site.owner,
                Channel::Form,
                "item_delete",
                json!({ "id": item }),
            )
            .await
            .expect("the owner deletes it");
            let role = format!("r{}", suffix());
            let made = site
                .tool(
                    site.owner,
                    Channel::Form,
                    "role_create",
                    json!({ "label": role, "machine_name": role }),
                )
                .await
                .expect("the owner adds a role");
            let role_id = made["id"].as_str().expect("the role's id").to_string();
            let missing = Uuid::now_v7().to_string();
            site.tool(
                site.owner,
                Channel::Form,
                "item_delete",
                json!({ "id": missing }),
            )
            .await
            .expect_err("there is no such item");
            let (author, author_id) = site.person("author", site_roles::AUTHOR).await;
            site.tool(
                author_id,
                Channel::Api,
                "role_create",
                json!({ "label": "No", "machine_name": "no" }),
            )
            .await
            .expect_err("an author adds no role");
            site.tool(site.owner, Channel::Assistant, "role_list", json!({}))
                .await
                .expect("the assistant lists the roles");
            let principal = Principal::session(site.owner);
            tenant_scope::for_job(
                Some(site.tenant),
                tools::invoke(
                    &app().state,
                    &principal,
                    Channel::SiteAi,
                    "role_list",
                    json!({}),
                    Mode::Execute,
                ),
            )
            .await
            .expect("a job lists the roles");
            marks.push((item, role_id, author));
        }

        for (n, site) in sites.iter().enumerate() {
            let (item, role, author) = &marks[n];
            let (other_item, other_role, other_author) = &marks[1 - n];
            let other = &sites[1 - n];
            let browser = site.sign_in().await;

            // Its own rows, on the page and by every filter.
            let audit = browser.rows(AUDIT).await;
            for own in [item, role] {
                assert!(audit.contains(own.as_str()), "{own} on its own site");
                assert!(
                    browser
                        .rows(&format!("{AUDIT}?q={own}"))
                        .await
                        .contains(own.as_str())
                );
            }
            assert!(audit.contains(&site.owner_name), "who did it: {audit}");
            assert!(
                browser
                    .count(&format!("{AUDIT}?q={}", site.owner_name))
                    .await
                    >= 3,
                "the item's two rows and the role's"
            );
            let api = browser.page(API).await;
            assert!(api.contains(item.as_str()), "{api}");

            let tools_page = browser.rows(TOOLS).await;
            assert!(tools_page.contains(&site.owner_name) && tools_page.contains(author.as_str()));
            for (filter, wanted) in [
                ("tool=item_create", item.as_str()),
                ("outcome=not_found", site.owner_name.as_str()),
                ("outcome=forbidden", author.as_str()),
                ("channel=assistant", site.owner_name.as_str()),
                ("channel=site_ai", site.owner_name.as_str()),
            ] {
                let rows = browser.rows(&format!("{TOOLS}?{filter}")).await;
                let wanted = if filter == "tool=item_create" {
                    // Its input names the title: the id is made by the call.
                    site.machine.as_str()
                } else {
                    wanted
                };
                assert!(rows.contains(wanted), "{filter}: {rows}");
            }
            assert_eq!(browser.count(&format!("{TOOLS}?q={author}")).await, 1);

            // Nothing of the other's, whichever way it is asked for.
            for path in [
                AUDIT.to_string(),
                format!("{AUDIT}?sort=user"),
                format!("{AUDIT}?page=2"),
                format!("{AUDIT}?q={other_item}"),
                format!("{AUDIT}?q={other_role}"),
                format!("{AUDIT}?q={}", other.owner_name),
                format!("{AUDIT}?site={}", other.machine),
                format!("{AUDIT}?site={}", other.tenant),
                TOOLS.to_string(),
                format!("{TOOLS}?q={other_author}"),
                format!("{TOOLS}?q={}", other.owner_name),
                format!("{TOOLS}?site={}", other.machine),
                format!("{TOOLS}?outcome=forbidden"),
                format!("{TOOLS}?page=2"),
            ] {
                let rows = browser.rows(&path).await;
                for foreign in [
                    other_item,
                    other_role,
                    other_author,
                    &other.owner_name,
                    &other.machine,
                ] {
                    assert!(!rows.contains(foreign.as_str()), "{path} shows {foreign}");
                }
            }
            for foreign in [other_item, other_role] {
                assert_eq!(browser.count(&format!("{AUDIT}?q={foreign}")).await, 0);
                for path in [
                    API.to_string(),
                    format!("{API}?entity_type=item"),
                    format!("{API}?page=2"),
                    "/gather/audit_log_admin".to_string(),
                ] {
                    let (_, body) = browser.get(&path).await;
                    assert!(!body.contains(foreign.as_str()), "{path} shows {foreign}");
                }
            }

            // The operator has them too.
            for own in [item, role] {
                assert!(
                    operator
                        .rows(&format!("{AUDIT}?q={own}"))
                        .await
                        .contains(own.as_str())
                );
            }
            assert_eq!(operator.count(&format!("{TOOLS}?q={author}")).await, 1);
        }
    });
}

/// The permission opens both reports on a site and nothing else does; every
/// owner has it, of a new site and of one there already was.
#[test]
fn the_reports_ask_for_the_sites_own_permission() {
    run_test(async {
        let site = seed_site("bg57s26perm").await;
        site.record(Some(site.owner), "192.0.2.1", "kept-entity", json!({}))
            .await;
        let (author, _) = site.person("author", site_roles::AUTHOR).await;
        let author = Browser::sign_in(&site.host, &author).await;
        site_roles::add_role(&app().db, &site.machine, "auditor", &[PERMISSION])
            .await
            .expect("a site role can hold it");
        let (auditor, _) = site.person("auditor", "auditor").await;
        let auditor = Browser::sign_in(&site.host, &auditor).await;
        let owner = site.sign_in().await;
        for path in [AUDIT, TOOLS, API] {
            let (status, body) = author.get(path).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "an author at {path}");
            assert!(!body.contains("kept-entity"));
            let nobody = Browser {
                host: site.host.clone(),
                cookies: String::new(),
            };
            let (status, body) = nobody.get(path).await;
            assert!(!status.is_success(), "a visitor at {path}: {status}");
            assert!(!body.contains("kept-entity"));
            for browser in [&auditor, &owner] {
                browser.page(path).await;
            }
        }
        assert!(auditor.rows(AUDIT).await.contains("kept-entity"));

        // Both are in the owner's menu and not in the author's.
        for (browser, listed) in [(&owner, true), (&author, false)] {
            let (_, home) = browser.get("/admin/reports/overview").await;
            for path in [AUDIT, TOOLS] {
                assert_eq!(home.contains(&format!("href=\"{path}\"")), listed, "{path}");
            }
        }

        // No site role holds the operator's own permission.
        assert!(
            site_roles::add_role(&app().db, &site.machine, "spy", &["view audit log"])
                .await
                .is_err()
        );
        let holders: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name FROM roles r JOIN role_permissions p ON p.role_id = r.id \
             WHERE r.tenant_id = $1 AND p.permission = $2 ORDER BY 1",
        )
        .bind(site.tenant)
        .bind(PERMISSION)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(holders, ["auditor", "owner"]);
    });
}

/// The migration gives the permission to every site's owner and to nobody
/// else, twice as well as once.
#[test]
fn the_migration_reaches_every_sites_owner() {
    run_test(async {
        ready().await;
        let dir = common::project_root().join("crates/kernel/migrations");
        let file = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().ends_with(MIGRATION))
            .expect("the migration exists");
        let sql = std::fs::read_to_string(file).unwrap();
        // On one transaction, rolled back, over this test's own roles alone.
        let mut tx = app().db.begin().await.expect("begin");
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("bg57s26-upgrade-{}", site.simple()))
            .execute(&mut *tx)
            .await
            .expect("a site made before the upgrade");
        let mut made = Vec::new();
        // The label is the site's to change, the machine name is not: an owner
        // role under another label is one, and a role labelled so is not.
        for (tenant, machine, local) in [
            (site, "owner", "Chief"),
            (site, "desk", "owner"),
            (site, "author", "author"),
            (DEFAULT_TENANT_ID, "owner", "owner"),
        ] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO roles (id, name, tenant_id, local_name, machine_name) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(format!("bg57s26-{local}-{}", id.simple()))
            .bind(tenant)
            .bind(local)
            .bind(machine)
            .execute(&mut *tx)
            .await
            .expect("a role");
            made.push(id);
        }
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
        assert_eq!(held, [made[0]]);
    });
}

/// A network administrator's row on a site shows there as "Network
/// administrator", with no name, address, id or IP by any way of asking, and
/// the operator still reads who it was.
#[test]
fn a_network_administrators_row_names_nobody_on_the_site() {
    run_test(async {
        let site = seed_site("bg57s26mask").await;
        let boss = network_admin().await;
        let ip = "203.0.113.45";
        let operator = Browser::sign_in(NETWORK_HOST, &boss.name).await;

        // Through the network's own screen: a domain added to the site.
        let page = format!("/admin/network/sites/{}", site.machine);
        let html = operator.page(&page).await;
        let hostname = format!("{}.example", site.machine);
        let (status, body) = operator
            .send(
                Request::post(format!("{page}/domains"))
                    .header("content-type", "application/x-www-form-urlencoded"),
                format!(
                    "{}&hostname={hostname}",
                    form_fields(&html, "network_site_domain_form")
                ),
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");

        // And as a write service records one: what holds an account's name,
        // address or IP goes by its key, the person's own id wherever it is.
        site.record(
            Some(boss.id),
            ip,
            "masked-entity",
            json!({
                "mail": boss.mail,
                "by": boss.id,
                "from": { "ip_address": ip, "path": format!("/user/{}", boss.id) },
                "kept": "plain words",
            }),
        )
        .await;
        site.record(Some(boss.id), ip, &boss.id.to_string(), json!({}))
            .await;
        // A tool called with the person's own address in its input.
        let _ = site
            .tool(
                boss.id,
                Channel::Api,
                "role_create",
                json!({ "label": boss.mail, "machine_name": "masked_role" }),
            )
            .await;
        // The site's own, to compare with.
        site.record(Some(site.owner), "192.0.2.9", "own-entity", json!({}))
            .await;

        let owner = site.sign_in().await;
        let secrets = [
            boss.name.clone(),
            boss.mail.clone(),
            boss.id.to_string(),
            ip.to_string(),
        ];
        let audit = owner.rows(AUDIT).await;
        for shown in [hostname.as_str(), "masked-entity", "plain words"] {
            assert!(audit.contains(shown), "{shown}: {audit}");
        }
        assert!(audit.contains(NETWORK_ADMIN), "{audit}");
        assert!(audit.contains(&site.owner_name) && audit.contains("192.0.2.9"));
        let calls = owner.rows(TOOLS).await;
        assert!(
            calls.contains("role_create") && calls.contains(NETWORK_ADMIN),
            "{calls}"
        );
        for path in [
            AUDIT.to_string(),
            format!("{AUDIT}?sort=user"),
            format!("{AUDIT}?sort=-user"),
            format!("{AUDIT}?q=masked"),
            TOOLS.to_string(),
            API.to_string(),
            "/gather/audit_log_admin".to_string(),
        ] {
            let body = owner.page(&path).await;
            for secret in &secrets {
                assert!(!body.contains(secret.as_str()), "{path} shows {secret}");
            }
        }
        // A search for the person finds and counts nothing; one for what the
        // page shows finds the rows.
        for secret in &secrets {
            for path in [AUDIT, TOOLS] {
                assert_eq!(
                    owner.count(&format!("{path}?q={secret}")).await,
                    0,
                    "{path}?q={secret}"
                );
            }
        }
        assert_eq!(owner.count(&format!("{AUDIT}?q=network+admin")).await, 3);
        assert_eq!(owner.count(&format!("{TOOLS}?q=network+admin")).await, 1);

        // The operator loses nothing.
        let rows = operator
            .rows(&format!("{AUDIT}?q={}&site={}", boss.name, site.machine))
            .await;
        for shown in [&boss.name, &boss.mail, ip, "masked-entity", &hostname] {
            assert!(rows.contains(shown), "{shown}: {rows}");
        }
        let calls = operator.rows(&format!("{TOOLS}?q={}", boss.name)).await;
        assert!(calls.contains(&boss.name) && calls.contains(&boss.mail));
    });
}

/// What a site keeps of a network administrator's row never depends on who the
/// administrator is: the same change by two of them, one whose name is in what
/// was changed, leaves equal rows. So no row answers whether a word is the name.
#[test]
fn a_row_does_not_tell_whether_a_word_is_the_administrators_name() {
    run_test(async {
        let site = seed_site("bg57s26same").await;
        let (named, other) = (network_admin().await, network_admin().await);
        let word = named.name.clone();
        for boss in [&named, &other] {
            site.record(
                Some(boss.id),
                "203.0.113.9",
                &format!("{word}.example"),
                json!({ "title": format!("About {word}"), "mail": boss.mail, "name": word }),
            )
            .await;
            // An account of the site: its name goes by its key, whosever it is.
            tenant_scope::scope(
                scope_of(site.tenant),
                app().state.audit_trail().record(
                    "update",
                    "user",
                    site.owner,
                    Some(boss.id),
                    json!({ "name": word, "changed": ["name"] }),
                ),
            )
            .await;
            let _ = site
                .tool(
                    boss.id,
                    Channel::Api,
                    "role_create",
                    json!({ "label": word, "machine_name": "same_role" }),
                )
                .await;
            // A tool nobody has, called by the word, with the word as a key.
            let _ = site
                .tool(boss.id, Channel::Api, &word, json!({ &*word: 1 }))
                .await;
            let _ = site
                .tool(boss.id, Channel::Api, "role_create", json!({ &*word: 1 }))
                .await;
        }
        let audit: Vec<Value> = cell(
            "SELECT to_jsonb(r) - 'id' - 'created' FROM audit_log r \
             WHERE tenant_id = $1::uuid AND by_network ORDER BY id",
            &site.tenant.to_string(),
        )
        .await;
        assert_eq!(audit.len(), 4, "{audit:?}");
        assert_eq!(audit[..2], audit[2..]);
        assert!(
            audit[0]["details"]["title"] == format!("About {word}")
                && audit[0]["entity_id"] == format!("{word}.example"),
            "what the site shows anyway stays: {audit:?}"
        );
        assert!(audit[1]["details"].get("name").is_none(), "{audit:?}");
        let calls: Vec<Value> = cell(
            "SELECT to_jsonb(r) - 'id' - 'created' - 'duration_ms' - 'outcome' \
             FROM tool_invocation r WHERE tenant_id = $1::uuid AND by_network ORDER BY id",
            &site.tenant.to_string(),
        )
        .await;
        assert_eq!(calls.len(), 6, "{calls:?}");
        assert_eq!(calls[..3], calls[3..]);
        assert!(!format!("{calls:?}").contains(&word), "{calls:?}");
    });
}

/// A tool call of a network administrator's keeps on the site no id of the
/// credential or proposal it came by; the operator's record has them.
#[test]
fn a_network_administrators_call_keeps_no_credential_on_the_site() {
    run_test(async {
        let site = seed_site("bg57s26cred").await;
        let boss = network_admin().await;
        let (credential, proposal) = (Uuid::now_v7(), Uuid::now_v7());
        let record = tools::audit::Record {
            tool: "role_create".to_string(),
            effect: "write".to_string(),
            channel: "mcp".to_string(),
            user_id: Some(boss.id),
            credential_id: Some(credential),
            credential_kind: "api_token".to_string(),
            oauth_client_id: Some("client-of-the-boss".to_string()),
            input: tools::audit::Input::new(None, json!({}), Some(boss.id)),
            outcome: "ok".to_string(),
            proposal_id: Some(proposal),
            duration_ms: 1,
        };
        tenant_scope::scope(
            scope_of(site.tenant),
            tools::audit::write(&app().db, record),
        )
        .await
        .expect("write the row");
        let kept: Vec<(Option<Uuid>, Option<String>, Option<Uuid>)> = sqlx::query_as(
            "SELECT credential_id, oauth_client_id, proposal_id FROM tool_invocation \
             WHERE tenant_id = $1 AND by_network",
        )
        .bind(site.tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(kept, [(None, None, None)]);
        let whose: Vec<(Option<Uuid>, Option<String>, Option<Uuid>)> = sqlx::query_as(
            "SELECT credential_id, oauth_client_id, proposal_id FROM audit_network_actor \
             WHERE user_id = $1",
        )
        .bind(boss.id)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(
            whose,
            [(
                Some(credential),
                Some("client-of-the-boss".to_string()),
                Some(proposal)
            )]
        );
    });
}

/// Somebody signed in on another site is a visitor here: not a network
/// administrator, and not named.
#[test]
fn a_visitor_from_another_site_is_nobody_here() {
    run_test(async {
        let (here, there) = (
            seed_site("bg57s26here").await,
            seed_site("bg57s26there").await,
        );
        here.record(Some(there.owner), "192.0.2.61", "from-elsewhere", json!({}))
            .await;
        let rows: Vec<(bool, Option<Uuid>, String)> = sqlx::query_as(
            "SELECT by_network, user_id, ip_address FROM audit_log \
             WHERE tenant_id = $1 AND entity_id = 'from-elsewhere'",
        )
        .bind(here.tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(rows, [(false, None, "192.0.2.61".to_string())]);
        let shown = here
            .sign_in()
            .await
            .rows(&format!("{AUDIT}?q=from-elsewhere"))
            .await;
        assert!(
            !shown.contains(NETWORK_ADMIN) && !shown.contains(&there.owner_name),
            "{shown}"
        );
    });
}

/// The stock gather over the audit log answers the operator with who acted, as
/// the report does, and a site's host never.
#[test]
fn the_operators_gather_names_who_acted_and_a_sites_does_not() {
    run_test(async {
        let site = seed_site("bg57s26gath").await;
        let boss = network_admin().await;
        let kind = format!("k{}", suffix());
        tenant_scope::scope(
            scope_of(site.tenant),
            AuditActor {
                user_id: Some(boss.id),
                ip: "203.0.113.71".to_string(),
                user_agent: String::new(),
            }
            .scope(app().state.audit_trail().record(
                "update",
                &kind,
                boss.id,
                None,
                json!({ "mail": boss.mail, "kept": "plain words" }),
            )),
        )
        .await;
        let operator = Browser::sign_in(NETWORK_HOST, &boss.name).await;
        let owner = site.sign_in().await;
        for base in [API, "/gather/audit_log_admin"] {
            let path = format!("{base}?entity_type={kind}");
            let whole = operator.page(&path).await;
            let masked = owner.page(&path).await;
            assert!(whole.contains(&kind) && masked.contains(&kind), "{path}");
            assert!(whole.contains(&boss.id.to_string()), "{path}: {whole}");
            for secret in [
                boss.id.to_string(),
                boss.mail.clone(),
                "203.0.113.71".into(),
            ] {
                assert!(!masked.contains(&secret), "{path} shows {secret}");
            }
        }
        let whole = operator.page(&format!("{API}?entity_type={kind}")).await;
        for shown in ["203.0.113.71", &boss.mail, "plain words"] {
            assert!(whole.contains(shown), "{shown}: {whole}");
        }
    });
}

/// The Tool filter on a site offers no name the site has no part in, and the
/// address answers the same for a tool of another site as for none.
#[test]
fn the_tool_filter_on_a_site_tells_nothing_of_other_sites_tools() {
    run_test(async {
        let (a, b) = (
            seed_site("bg57s26tool").await,
            seed_site("bg57s26else").await,
        );
        for (site, tool) in [(&a, "own_private_tool"), (&b, "their_private_tool")] {
            tenant_scope::scope(
                scope_of(site.tenant),
                tools::invoke(
                    &app().state,
                    &Principal::session(site.owner),
                    Channel::Api,
                    tool,
                    json!({}),
                    Mode::Execute,
                ),
            )
            .await
            .expect_err("nobody has it");
        }
        let owner = a.sign_in().await;
        let html = owner.page(TOOLS).await;
        assert!(html.contains("value=\"own_private_tool\""), "{html}");
        assert!(html.contains("value=\"role_create\""), "the kernel's own");
        assert!(!html.contains("their_private_tool"), "{html}");
        assert_eq!(
            owner.count(&format!("{TOOLS}?tool=own_private_tool")).await,
            1
        );
        for tool in ["their_private_tool", "no_such_tool"] {
            assert_eq!(
                owner.count(&format!("{TOOLS}?tool={tool}")).await,
                0,
                "{tool}"
            );
        }
    });
}

/// What the command line does to a site is in the site's audit log, as a
/// network administrator's.
#[test]
fn the_command_lines_changes_to_a_site_are_in_its_trail() {
    run_test(async {
        ready().await;
        let machine = format!("bg57s26cli-{}", suffix());
        let hostname = format!("{machine}.example");
        let member = format!("owner-{machine}");
        trovato(&["site", "create", &machine, "--owner", &member]).await;
        let tenant: Uuid = sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
            .bind(&machine)
            .fetch_one(&app().db)
            .await
            .expect("the site was made");
        removed_at_the_end(tenant);
        // A plugin a site may have or not. It has no files and is enabled
        // nowhere, so no other test sees it do anything.
        let plugin = format!("bg57s26_{}", suffix());
        let (db, gone) = (app().db.clone(), plugin.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM plugin_tenant WHERE plugin = $1",
                "DELETE FROM plugin_site_policy WHERE plugin = $1",
                "DELETE FROM plugin_status WHERE name = $1",
            ] {
                sqlx::query(sql).bind(&gone).execute(&db).await.unwrap();
            }
        });
        trovato_kernel::plugin::status::auto_install_new_plugins(
            &app().db,
            &[(plugin.as_str(), "1.0.0", false)],
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO plugin_site_policy (plugin, policy, updated_at) \
             VALUES ($1, 'operator_assigned', 0)",
        )
        .bind(&plugin)
        .execute(&app().db)
        .await
        .unwrap();
        let mut running = Vec::new();
        for args in [
            vec!["site", "domain", "add", &machine, &hostname],
            vec!["site", "domain", "primary", &machine, &hostname],
            vec![
                "site", "member", "add", &machine, &member, "--role", "author",
            ],
            vec!["site", "disable", &machine],
            vec!["site", "enable", &machine],
            // It is already.
            vec!["site", "enable", &machine],
            vec!["site", "plugin", "enable", &machine, &plugin],
            // It is already.
            vec!["site", "plugin", "enable", &machine, &plugin],
            vec!["site", "plugin", "disable", &machine, &plugin],
            vec!["site", "limits", &machine, "--requests", "500"],
            // Only shows them.
            vec!["site", "limits", &machine],
            vec!["site", "limits", &machine, "--clear"],
        ] {
            recorded_or_done(&mut running, tenant, &args).await;
        }
        succeeded(running).await;
        let first = sqlx::query_scalar::<_, String>(
            "SELECT hostname FROM tenant_domain WHERE tenant_id = $1 AND hostname <> $2",
        )
        .bind(tenant)
        .bind(&hostname)
        .fetch_one(&app().db)
        .await
        .expect("its first address");
        trovato(&["site", "domain", "remove", &machine, &first]).await;
        let rows: Vec<(String, String, String, bool, Option<Uuid>)> = sqlx::query_as(
            "SELECT action, entity_type, entity_id, by_network, user_id FROM audit_log \
             WHERE tenant_id = $1 ORDER BY id",
        )
        .bind(tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        let expected: Vec<(String, String, String, bool, Option<Uuid>)> = [
            ("create", "site", &machine),
            ("create", "domain", &hostname),
            ("update", "domain", &hostname),
            ("add_member", "site", &machine),
            ("update", "site", &machine),
            ("update", "site", &machine),
            ("enable", "plugin", &plugin),
            ("disable", "plugin", &plugin),
            ("update", "site", &machine),
            ("update", "site", &machine),
            ("delete", "domain", &first),
        ]
        .into_iter()
        .map(|(action, kind, id)| (action.into(), kind.into(), id.clone(), true, None))
        .collect();
        assert_eq!(rows, expected);
    });
}

/// Run the command line on this database, with the audit log's plugin.
async fn trovato(args: &[&str]) {
    run_trovato(args).await.unwrap_or_else(|e| panic!("{e}"));
}

/// [`trovato`], with what it printed as the error when it fails.
async fn run_trovato(args: &[&str]) -> Result<(), String> {
    let root = common::project_root();
    let work = tempfile::tempdir().unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", root.join("plugins"))
        .env("COOKIE_SECURE", "never")
        .env("TENANT_RESOLUTION_METHOD", "host")
        .env("NETWORK_HOST", NETWORK_HOST)
        .env("BASE_DOMAIN", BASE_DOMAIN)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("{args:?}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

/// A command that is still running.
type Running = tokio::task::JoinHandle<Result<(), String>>;

/// Start `trovato` with `args`, and return once the site's log has one more row
/// or the command has ended.
///
/// A command writes its row after its change, and then waits a second for the
/// running servers. The next command may start in that second: what it does and
/// records still comes after. One that records nothing is waited for to its end.
/// Nothing fails here, so that no command is left running: see [`succeeded`].
async fn recorded_or_done(running: &mut Vec<Running>, tenant: Uuid, args: &[&str]) {
    let rows = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_one(&app().db)
            .await
            .ok()
    };
    // Where the log cannot be read, the command is waited for to its end.
    let before = rows().await.unwrap_or(i64::MAX);
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    let command = tokio::spawn(async move {
        run_trovato(&args.iter().map(String::as_str).collect::<Vec<_>>()).await
    });
    while !command.is_finished() && rows().await.is_none_or(|now| now <= before) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    running.push(command);
}

/// Wait for every command, and only then fail if one did: the test's rows go
/// when it fails, and a command may not still be using them.
async fn succeeded(running: Vec<Running>) {
    let mut failed = Vec::new();
    for command in running {
        match command.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => failed.push(e),
            Err(e) => failed.push(e.to_string()),
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// An item type given to a site from the command line is a change to that site,
/// so the site's trail has it, as a network administrator's.
#[test]
fn a_type_given_to_a_site_is_in_its_trail() {
    run_test(async {
        let app = ready().await;
        let (site, other) = (seed_site("typed").await, seed_site("untyped").await);
        let name = format!("s26_{}", suffix());
        let types = app.state.content_types();
        let removed = name.clone();
        defer_cleanup(move || async move {
            common::remove_type(&app.db, &removed)
                .await
                .expect("remove the test's type");
        });
        types
            .create(&name, "Event", None, json!({ "fields": [] }))
            .await
            .expect("the main site writes a type");
        for _ in 0..2 {
            // The second finds the site's copy as the template is, and
            // changes nothing.
            site_templates::adopt(&app.db, &site.machine, "item_type", &name, false)
                .await
                .expect("give the site the type");
        }

        let path = format!("{AUDIT}?q={name}");
        let owner = site.sign_in().await;
        let rows = owner.rows(&path).await;
        assert_eq!(rows.matches("<tr>").count(), 1, "{rows}");
        assert!(rows.contains(NETWORK_ADMIN), "{rows}");
        assert_eq!(other.sign_in().await.count(&path).await, 0);
    });
}

/// A content type that a site takes over brings the comment type it names, and the
/// site's trail says so of each, with the weights and lenses that came along.
#[test]
fn a_comment_type_that_comes_with_a_content_type_is_in_the_sites_trail() {
    run_test(async {
        let app = ready().await;
        let site = seed_site("commented").await;
        let (host, comments) = (format!("s11h_{}", suffix()), format!("s11c_{}", suffix()));
        let made = [host.clone(), comments.clone()];
        defer_cleanup(move || async move {
            for name in made {
                common::remove_type(&app.db, &name)
                    .await
                    .expect("remove the test's type");
            }
        });
        common::forget_vector_jobs_on_exit(&app.db, &host);
        common::forget_vector_jobs_on_exit(&app.db, &comments);
        let types = app.state.content_types();
        types
            .create_comment_type(&comments, "Remark", None)
            .await
            .expect("the main site writes a comment type");
        types
            .add_field(&comments, "remark", "Remark", "text")
            .await
            .expect("a field of it");
        let naming = json!({ "fields": [], "comment_type": comments });
        types
            .create(&host, "Talk", None, naming)
            .await
            .expect("a content type that names it");
        app.state
            .search()
            .configure_field(&comments, "remark", 'B')
            .await
            .expect("the main site weights it");
        site_templates::adopt(&app.db, &site.machine, "item_type", &host, false)
            .await
            .expect("give the site the type");
        let told: Vec<(String, Value)> = sqlx::query_as(
            "SELECT action, details FROM audit_log \
             WHERE tenant_id = $1 AND entity_id = ANY($2) ORDER BY created, id",
        )
        .bind(site.tenant)
        .bind(vec![host.clone(), comments.clone()])
        .fetch_all(&app.db)
        .await
        .expect("read the trail");
        assert_eq!(
            told,
            [
                (
                    "create".to_string(),
                    json!({ "name": comments, "search_weights": true })
                ),
                ("create".to_string(), json!({ "name": host })),
            ]
        );
    });
}

/// A site's search weights and lenses are that site's, so who changes them, puts
/// them back or brings them from the main site is in its trail (BG57 part S11), and
/// in no other site's.
#[test]
fn a_sites_search_weights_and_lenses_are_in_its_trail() {
    run_test(async {
        use trovato_kernel::config_storage::{
            ConfigEntity, ConfigLens, ConfigStorage, DirectConfigStorage,
        };
        let app = ready().await;
        let (site, other) = (seed_site("weighted").await, seed_site("unweighted").await);
        let name = format!("s11_{}", suffix());
        let removed = name.clone();
        defer_cleanup(move || async move {
            common::remove_type(&app.db, &removed)
                .await
                .expect("remove the test's type");
        });
        common::forget_vector_jobs_on_exit(&app.db, &name);
        let text = json!({ "fields": [{
            "field_name": "words", "field_type": { "Text": { "max_length": null } },
            "label": "Words", "required": false, "cardinality": 1, "settings": {},
            "personal_data": false,
        }] });
        app.state
            .content_types()
            .create(&name, "Notice", None, text)
            .await
            .expect("the main site writes a type");
        app.state
            .search()
            .configure_field(&name, "words", 'B')
            .await
            .expect("the main site weights it");
        let details = async |tenant: Uuid| -> Vec<(String, String, Value)> {
            sqlx::query_as(
                "SELECT action, entity_type, details FROM audit_log \
                 WHERE tenant_id = $1 AND split_part(entity_id, '.', 1) = $2 ORDER BY created, id",
            )
            .bind(tenant)
            .bind(&name)
            .fetch_all(&app.db)
            .await
            .expect("read the trail")
        };
        let row = |action: &str, entity: &str, details: Value| {
            (action.to_string(), entity.to_string(), details)
        };

        // From the command line.
        site_templates::adopt(&app.db, &site.machine, "item_type", &name, false)
            .await
            .expect("give the site the type");
        // This server hears of it now and not at its next poll.
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("load the types");
        // On the site's own screens.
        let owner = site.sign_in().await;
        let page = format!("/admin/structure/types/{name}/search");
        let remove = format!("{page}/words/delete");
        let restore = format!("{page}/restore");
        for (form, path, action, fields) in [
            ("search_weight_delete_form", &remove, &remove, ""),
            (
                "search_weight_form",
                &page,
                &format!("{page}/add"),
                "&field_name=words&weight=C",
            ),
            ("search_weights_restore_form", &restore, &restore, ""),
        ] {
            let body = form_fields(&owner.page(path).await, form) + fields;
            let request = Request::post(action.as_str())
                .header("content-type", "application/x-www-form-urlencoded");
            let (status, answer) = owner.send(request, body).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{action}: {answer}");
        }
        // A config import into the site. The second changes nothing.
        let lens = ConfigEntity::Lens(ConfigLens {
            item_type: name.clone(),
            lens: "full".to_string(),
            layout: Default::default(),
            fields: vec![serde_json::from_value(json!({ "field": "words" })).unwrap()],
            groups: Vec::new(),
        });
        for _ in 0..2 {
            tenant_scope::scope(
                scope_of(site.tenant),
                DirectConfigStorage::new(app.db.clone()).save(&lens),
            )
            .await
            .expect("import a lens");
        }
        // Back to the template: the site has the main site's weight again, and
        // no lens.
        site_templates::adopt(&app.db, &site.machine, "item_type", &name, true)
            .await
            .expect("give the site the template again");

        assert_eq!(
            details(site.tenant).await,
            [
                row(
                    "create",
                    "item_type",
                    json!({ "name": name, "search_weights": true })
                ),
                row(
                    "update",
                    "search_weights",
                    json!({ "field": "words", "weight": "none" })
                ),
                row(
                    "update",
                    "search_weights",
                    json!({ "field": "words", "weight": "C" })
                ),
                row("restore", "search_weights", json!({})),
                row("update", "lens", json!({})),
                row(
                    "update",
                    "item_type",
                    json!({ "name": name, "added": [], "removed": [],
                            "search_weights": true, "lenses": ["full"] })
                ),
            ]
        );
        assert_eq!(details(other.tenant).await, []);
        let rows = owner.rows(&format!("{AUDIT}?q={name}")).await;
        assert_eq!(rows.matches("<tr>").count(), 6, "{rows}");
        assert_eq!(rows.matches(NETWORK_ADMIN).count(), 3, "{rows}");
    });
}

/// A row that names no site, as the previous release writes one, is the
/// operator's to read and nobody else's.
#[test]
fn a_row_with_no_site_is_the_operators_alone() {
    run_test(async {
        let site = seed_site("bg57s26none").await;
        let boss = network_admin().await;
        let entity = format!("e{}", suffix());
        let id = older_audit(("bg57s26", &entity), Some(site.owner), 0).await;
        older_tool(Some(site.owner), json!({ "id": entity }), "ok", 0).await;
        let named: Vec<bool> = cell(
            "SELECT tenant_id IS NOT NULL FROM audit_log WHERE id = $1::uuid",
            &id.to_string(),
        )
        .await;
        assert_eq!(named, [false], "nothing is written for it");

        let owner = site.sign_in().await;
        for path in [
            AUDIT.to_string(),
            format!("{AUDIT}?q={entity}"),
            format!("{AUDIT}?q={}", site.owner_name),
            format!("{AUDIT}?site=none"),
            TOOLS.to_string(),
            format!("{TOOLS}?q={}", site.owner_name),
            format!("{TOOLS}?site=none"),
        ] {
            assert_eq!(owner.count(&path).await, 0, "{path}");
        }
        assert!(!owner.page(API).await.contains(&entity));

        let operator = Browser::sign_in(NETWORK_HOST, &boss.name).await;
        for (path, listed) in [
            (format!("{AUDIT}?q={entity}"), 1),
            (format!("{AUDIT}?q={entity}&site=none"), 1),
            (format!("{AUDIT}?q={entity}&site={}", site.machine), 0),
            (format!("{AUDIT}?q={entity}&site=default"), 0),
            (format!("{TOOLS}?q={}", site.owner_name), 1),
            (format!("{TOOLS}?q={}&site=none", site.owner_name), 1),
            (
                format!("{TOOLS}?q={}&site={}", site.owner_name, site.machine),
                0,
            ),
        ] {
            assert_eq!(operator.count(&path).await, listed, "{path}");
        }
    });
}

/// The operator's reports name each row's site and filter by it; a single
/// site's reports are as they were.
#[test]
fn the_operators_reports_name_the_site() {
    run_test(async {
        let (a, b) = (seed_site("bg57s26col").await, seed_site("bg57s26row").await);
        let boss = network_admin().await;
        let shared = format!("s{}", suffix());
        for site in [&a, &b] {
            site.record(Some(site.owner), "", &shared, json!({})).await;
            let (_, member) = site.person("m", site_roles::AUTHOR).await;
            let _ = site
                .tool(
                    member,
                    Channel::Api,
                    "role_create",
                    json!({ "label": shared }),
                )
                .await;
        }
        // The main site's own.
        let main = Uuid::now_v7().to_string();
        tenant_scope::scope(
            scope_of(DEFAULT_TENANT_ID),
            app().state.audit_trail().record(
                "update",
                "bg57s26",
                &main,
                Some(boss.id),
                json!({ "mark": shared }),
            ),
        )
        .await;
        let stored: Vec<Option<Uuid>> = cell(
            "SELECT tenant_id FROM audit_log WHERE entity_id = $1",
            &main,
        )
        .await;
        assert_eq!(stored, [Some(DEFAULT_TENANT_ID)]);

        let operator = Browser::sign_in(NETWORK_HOST, &boss.name).await;
        let html = operator.page(&format!("{AUDIT}?q={shared}")).await;
        assert!(html.contains("<th scope=\"col\">Site</th>"), "{html}");
        assert!(html.contains("name=\"site\""), "a filter by site");
        assert_eq!(operator.count(&format!("{AUDIT}?q={shared}")).await, 2);
        for (site, other) in [(&a, &b), (&b, &a)] {
            for path in [
                format!("{AUDIT}?q={shared}&site={}", site.machine),
                format!("{TOOLS}?site={}&outcome=forbidden", site.machine),
            ] {
                let rows = operator.rows(&path).await;
                assert_eq!(rows.matches("<tr>").count(), 1, "{path}: {rows}");
                assert!(!rows.contains(&other.machine), "{path}: {rows}");
            }
        }
        assert_eq!(
            operator
                .count(&format!("{AUDIT}?q={main}&site=default"))
                .await,
            1
        );

        // No site has the column or the filter.
        let owner = a.sign_in().await;
        // Nor has a single site.
        let alone = common::shared_app().await;
        common::ensure_plugin_tables(alone, PLUGIN);
        alone.ensure_plugin_enabled(PLUGIN).await;
        let (_, cookies) = common::owned_login(alone, "bg57s26one", true).await;
        for path in [AUDIT, TOOLS] {
            let html = owner.page(path).await;
            let response = alone
                .request_with_cookies(
                    Request::get(path)
                        .header("accept", "text/html")
                        .body(Body::empty())
                        .unwrap(),
                    &cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap();
            for html in [html, String::from_utf8_lossy(&bytes).into_owned()] {
                assert!(!html.contains(">Site</th>"), "{path}");
                assert!(!html.contains("name=\"site\""), "{path}");
            }
        }
    });
}

/// Deleting an account handles its rows on its site as it always has, and the
/// ledger names the site. A replay after a restore erases an account whether
/// its entry names a site or not.
#[test]
fn an_erasure_names_the_site_and_is_replayed_with_and_without_one() {
    run_test(async {
        REPLAY.hold().await;
        let site = seed_site("bg57s26erase").await;
        let (_, gone) = site.person("leaver", site_roles::AUTHOR).await;
        let (_, older) = site.person("older", site_roles::AUTHOR).await;
        let db = app().db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM erased_account WHERE user_id = ANY($1)")
                .bind(&[gone, older][..])
                .execute(&db)
                .await;
        });
        let entity = format!("e{}", suffix());
        site.record(Some(gone), "198.51.100.7", &entity, json!({}))
            .await;
        let _ = site
            .tool(gone, Channel::Api, "role_create", json!({ "label": "No" }))
            .await;
        let delete = |id: Uuid| {
            tenant_scope::scope(scope_of(site.tenant), async move {
                let actor =
                    trovato_kernel::services::system_account::context_or_unloaded(&app().db).await;
                app()
                    .state
                    .users()
                    .delete(id, &actor, app().state.session_registry())
                    .await
                    .expect("delete the account")
            })
        };
        assert!(delete(gone).await);
        let ledger = |id: Uuid| async move {
            cell::<Option<Uuid>>(
                "SELECT tenant_id FROM erased_account WHERE user_id = $1::uuid",
                &id.to_string(),
            )
            .await
        };
        assert_eq!(ledger(gone).await, [Some(site.tenant)]);

        let owner = site.sign_in().await;
        let rows = owner.rows(&format!("{AUDIT}?q={entity}")).await;
        assert!(rows.contains("actor_hash"), "{rows}");
        assert!(!rows.contains("198.51.100.7") && !rows.contains(&gone.to_string()));
        assert_eq!(owner.count(&format!("{TOOLS}?outcome=forbidden")).await, 1);
        // The deletion itself is on the site's trail.
        let deletions = owner.rows(&format!("{AUDIT}?q=delete")).await;
        assert!(deletions.contains("<td>user</td>"), "{deletions}");

        // A backup brings both back; the older one's entry names no site.
        sqlx::query("INSERT INTO erased_account (user_id) VALUES ($1)")
            .bind(older)
            .execute(&app().db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             VALUES ($1, $2, '', $2 || '@example.com', 1, $3)",
        )
        .bind(gone)
        .bind(format!("back-{}", suffix()))
        .bind(site.tenant)
        .execute(&app().db)
        .await
        .expect("restore the account");
        let mut deleted = BTreeSet::new();
        trovato_kernel::services::user_erasure::replay_erasures(
            &app().db,
            app().state.users(),
            app().state.session_registry(),
            |id| {
                deleted.insert(id);
            },
        )
        .await
        .expect("replay the erasures");
        assert!(deleted.contains(&gone) && deleted.contains(&older));
        for id in [gone, older] {
            assert_eq!(ledger(id).await, [Some(site.tenant)], "learned on replay");
        }
    });
}

/// Erasing a network administrator's account takes who they were out of what
/// the operator reads of their rows on a site too; the rows stay.
#[test]
fn an_erased_network_administrator_is_forgotten_on_every_site() {
    run_test(async {
        let site = seed_site("bg57s26gone").await;
        let boss = network_admin().await;
        // One who stays: the last administrator there is cannot be deleted.
        network_admin().await;
        let entity = format!("e{}", suffix());
        site.record(
            Some(boss.id),
            "198.51.100.8",
            &entity,
            json!({ "username": boss.name, "title": "kept" }),
        )
        .await;
        let left = || async {
            sqlx::query_as::<_, (Option<Uuid>, String, Value)>(
                "SELECT n.user_id, n.ip_address, n.details FROM audit_network_actor n \
                 JOIN audit_log a ON a.id = n.row_id WHERE a.entity_id = $1",
            )
            .bind(&entity)
            .fetch_all(&app().db)
            .await
            .unwrap()
        };
        let before = left().await;
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].0, Some(boss.id));
        assert_eq!(before[0].1, "198.51.100.8");

        let db = app().db.clone();
        let id = boss.id;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM erased_account WHERE user_id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        trovato_kernel::models::User::delete(&app().db, boss.id)
            .await
            .expect("delete the administrator");
        let after = left().await;
        assert_eq!(after.len(), 1);
        assert_eq!((after[0].0, after[0].1.as_str()), (None, ""));
        let details = after[0].2.to_string();
        assert!(!details.contains(&boss.name), "{details}");
        assert!(
            details.contains("kept") && details.contains("actor_hash"),
            "{details}"
        );
        let owner = site.sign_in().await;
        assert_eq!(owner.count(&format!("{AUDIT}?q={entity}")).await, 1);
    });
}

/// A plugin on a site reads the site's rows alone, writes none, and reaches
/// neither the tool record nor the erasure ledger, by any database call.
#[test]
fn a_plugin_on_a_site_reaches_no_other_sites_rows() {
    run_test(async {
        use common::db_probe::{call, call_within, execute_raw, query_raw};
        let (a, b) = (
            seed_site("bg57s26plug").await,
            seed_site("bg57s26spy").await,
        );
        common::ensure_plugin_tables(common::shared_app().await, PLUGIN);
        let entity = format!("e{}", suffix());
        b.record(Some(b.owner), "192.0.2.4", &entity, json!({}))
            .await;
        older_audit(("bg57s26", &entity), Some(b.owner), 0).await;
        a.record(
            Some(a.owner),
            "192.0.2.5",
            &format!("own-{entity}"),
            json!({}),
        )
        .await;

        let dir = common::project_root().join("plugins").join(PLUGIN);
        let mut info = PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml"))).unwrap();
        let capabilities = info.capabilities.as_mut().expect("it declares some");
        capabilities.db_tables = ["audit_log", "tool_invocation", "erased_account"]
            .map(str::to_string)
            .to_vec();
        capabilities.raw_sql = true;
        let policy = DbPolicy::derive(&info, &dir);
        let services = common::shared_app().await.state.tap_services().clone();

        tenant_scope::scope(scope_of(a.tenant), async {
            // Reads: the site's own row and no other, raw and structured.
            for (func, args) in [
                (
                    "query-raw",
                    vec![
                        format!("SELECT * FROM audit_log WHERE entity_id LIKE '%{entity}'"),
                        "[]".to_string(),
                    ],
                ),
                (
                    "query-raw",
                    vec![
                        format!(
                            "SELECT a.* FROM (SELECT * FROM audit_log) a WHERE a.entity_id LIKE '%{entity}'"
                        ),
                        "[]".to_string(),
                    ],
                ),
            ] {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let (code, rows) = call_within(
                    &policy,
                    trovato_kernel::plugin::limits::ResourceLimits::default(),
                    services.clone(),
                    func,
                    &args,
                    true,
                )
                .await;
                assert!(code > 0, "{func} {args:?}: {code}");
                let rows: Vec<Value> = serde_json::from_str(&rows).expect("rows");
                assert_eq!(rows.len(), 1, "{func}: {rows:?}");
                assert_eq!(rows[0]["entity_id"], format!("own-{entity}"));
            }
            // Writes: none, of any row.
            for sql in [
                "DELETE FROM audit_log".to_string(),
                "UPDATE audit_log SET entity_id = 'x'".to_string(),
                format!(
                    "INSERT INTO audit_log (action, entity_type, entity_id) \
                     VALUES ('forged', 'bg57s26', '{entity}')"
                ),
                format!(
                    "INSERT INTO audit_log (action, entity_type, entity_id, tenant_id) \
                     VALUES ('forged', 'bg57s26', '{entity}', '{}')",
                    b.tenant
                ),
            ] {
                assert!(execute_raw(&policy, &sql).await < 0, "{sql}");
            }
            let row = json!({
                "action": "forged", "entity_type": "bg57s26", "entity_id": entity,
                "tenant_id": b.tenant,
            })
            .to_string();
            assert!(call(&policy, "insert", &["audit_log", &row], true).await < 0);
            let all = json!({ "entity_id": entity }).to_string();
            assert!(call(&policy, "delete", &["audit_log", &all], false).await < 0);

            // The network's own two: not read, not written.
            for table in ["tool_invocation", "erased_account", "audit_network_actor"] {
                let read = query_raw(&policy, &format!("SELECT * FROM {table}"), &json!([])).await;
                assert!(read < 0, "{table}: {read}");
                assert!(execute_raw(&policy, &format!("DELETE FROM {table}")).await < 0);
                let all = json!({}).to_string();
                assert!(call(&policy, "delete", &[table, &all], false).await < 0);
            }
        })
        .await;

        let kept: Vec<String> = cell(
            "SELECT action FROM audit_log WHERE entity_id = $1 ORDER BY 1",
            &entity,
        )
        .await;
        assert_eq!(
            kept,
            ["update", "update"],
            "B's row and the one with no site"
        );
    });
}

/// A site's rows go with it, with who acted kept for the operator; the ledger
/// of erased accounts stays.
#[test]
fn a_deleted_sites_rows_go_with_it() {
    run_test(async {
        ready().await;
        let boss = network_admin().await;
        let tenant = Uuid::now_v7();
        removed_at_the_end(tenant);
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(tenant)
            .bind(format!("bg57s26-gone-{}", tenant.simple()))
            .execute(&app().db)
            .await
            .unwrap();
        let entity = format!("e{}", suffix());
        let actor = AuditActor {
            user_id: Some(boss.id),
            ip: "192.0.2.3".to_string(),
            user_agent: String::new(),
        };
        tenant_scope::scope(
            scope_of(tenant),
            actor.scope(app().state.audit_trail().record(
                "update",
                "bg57s26",
                &entity,
                None,
                json!({}),
            )),
        )
        .await;
        let kept = |sql: &'static str| async move { cell::<i64>(sql, &tenant.to_string()).await };
        let rows = "SELECT count(*) FROM audit_log WHERE tenant_id = $1::uuid";
        let people = "SELECT count(*) FROM audit_network_actor WHERE tenant_id = $1::uuid";
        assert_eq!((kept(rows).await, kept(people).await), (vec![1], vec![1]));
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(tenant)
            .execute(&app().db)
            .await
            .expect("delete the site");
        assert_eq!((kept(rows).await, kept(people).await), (vec![0], vec![0]));
    });
}

// ---------------------------------------------------------------------------
// Placing the older rows
// ---------------------------------------------------------------------------

/// Run the job that places older rows, from the start, `batches` batches of
/// `size` rows at most, keeping its place under `name`. Returns how many rows
/// it placed.
///
/// `accounts` is since when an account's site is what it is
/// ([`accounts_have_a_site_since`]).
async fn place(name: &str, size: i64, batches: usize, accounts: Option<i64>) -> u64 {
    trovato_kernel::services::audit_placing::place_since(&app().db, name, size, batches, accounts)
        .await
        .expect("the job runs")
}

/// A time `ago` seconds before now, as the time the accounts were divided
/// between the sites (BG56). The job reads the real one from the migrations'
/// record, which this database shares with every other test.
async fn accounts_have_a_site_since(ago: i64) -> Option<i64> {
    let real = trovato_kernel::services::audit_placing::accounts_divided(&app().db)
        .await
        .expect("read when the accounts were divided");
    assert!(real.is_some(), "this database ran the migration");
    Some(chrono::Utc::now().timestamp() - ago)
}

/// Make the site `tenant` as old as `ago` seconds.
async fn created_ago(tenant: Uuid, ago: i64) {
    sqlx::query("UPDATE tenant SET created = $2 WHERE id = $1")
        .bind(tenant)
        .bind(chrono::Utc::now().timestamp() - ago)
        .execute(&app().db)
        .await
        .expect("age the site");
}

/// A comment by `site`'s owner on its item `item`: its id.
async fn comment_on(site: &Site, item: &str) -> String {
    common::comments::Seed::new(item.parse().unwrap(), site.owner, "a reply")
        .store(&app().db)
        .await
        .to_string()
}

/// An account decides the site of a row only since accounts have a site of
/// their own, and never of a row older than the site: before that it wrote on
/// any. A row an erasure emptied of its account is not placed either, for its
/// words may be a network administrator's.
#[test]
fn a_row_from_before_its_account_had_a_site_is_not_placed() {
    run_test(async {
        PLACING.hold().await;
        let (a, b) = (seed_site("bg57s26was").await, seed_site("bg57s26new").await);
        let on_a = item_on(&a).await;
        created_ago(a.tenant, 7_200).await;
        created_ago(b.tenant, 1_800).await;
        let divided = accounts_have_a_site_since(3_600).await;
        let erased = older_audit(("item", &on_a), None, 60 * 5).await;
        sqlx::query("UPDATE audit_log SET details = '{\"actor_hash\": \"x\"}' WHERE id = $1")
            .bind(erased)
            .execute(&app().db)
            .await
            .unwrap();
        let rows = [
            // Before the division: written on another site, for all one knows.
            (older_audit(("role", "x"), Some(a.owner), 5_000).await, None),
            (
                older_tool(Some(a.owner), json!({}), "ok", 5_000).await,
                None,
            ),
            // The item says so all the same.
            (
                older_audit(("item", &on_a), Some(a.owner), 5_000).await,
                Some(a.tenant),
            ),
            // Since, and the site was there.
            (
                older_audit(("role", "x"), Some(a.owner), 3_000).await,
                Some(a.tenant),
            ),
            // Since, on an account of a site made later.
            (older_audit(("role", "x"), Some(b.owner), 3_000).await, None),
            (erased, None),
        ];
        let name = common::owned_name("bg57s26was");
        let (db, key) = (app().db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM audit_placing WHERE name LIKE $1 || '%'")
                .bind(key)
                .execute(&db)
                .await;
        });
        place(&name, 500, 1_000, divided).await;
        for (n, (id, site)) in rows.iter().enumerate() {
            let found: Option<Uuid> = sqlx::query_scalar(
                "SELECT tenant_id FROM audit_log WHERE id = $1 \
                 UNION ALL SELECT tenant_id FROM tool_invocation WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&app().db)
            .await
            .unwrap();
            assert_eq!(found, *site, "row {n}");
        }
        // With no record of the division, no account decides.
        let row = older_audit(("role", "x"), Some(a.owner), 3_000).await;
        let unknown = common::owned_name("bg57s26unk");
        let (db, key) = (app().db.clone(), unknown.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM audit_placing WHERE name LIKE $1 || '%'")
                .bind(key)
                .execute(&db)
                .await;
        });
        place(&unknown, 500, 1_000, None).await;
        let found: Vec<Option<Uuid>> = cell(
            "SELECT tenant_id FROM audit_log WHERE id = $1::uuid",
            &row.to_string(),
        )
        .await;
        assert_eq!(found, [None]);
    });
}

/// An item stored on `site`, written by its owner.
async fn item_on(site: &Site) -> String {
    let made = site
        .tool(
            site.owner,
            Channel::Form,
            "item_create",
            json!({ "content_type": "page", "title": "placed", "fields": {} }),
        )
        .await
        .expect("an item");
    made["id"].as_str().expect("its id").to_string()
}

/// Each older row gets the site of the item it is about, or else of the
/// account that acted, and stays without one when the two differ or neither
/// says. The job stops and goes on, and a second run changes nothing.
#[test]
fn an_older_row_is_placed_only_when_its_site_is_certain() {
    run_test(async {
        PLACING.hold().await;
        let (a, b) = (seed_site("bg57s26old").await, seed_site("bg57s26two").await);
        let boss = network_admin().await;
        let (on_a, on_b) = (item_on(&a).await, item_on(&b).await);
        let nobody = Uuid::now_v7();
        // The sites and the accounts are older than the rows.
        let ago = 3_600;
        for tenant in [a.tenant, b.tenant] {
            created_ago(tenant, 7_200).await;
        }
        let accounts = accounts_have_a_site_since(10_800).await;
        let reply = comment_on(&a, &on_a).await;
        let main = Some(DEFAULT_TENANT_ID);
        let audit = [
            // The item and the account agree; the item alone; the account alone.
            (("item", on_a.as_str()), Some(a.owner), Some(a.tenant)),
            (("item", on_a.as_str()), None, Some(a.tenant)),
            (("role", "x"), Some(b.owner), Some(b.tenant)),
            (("role", "x"), Some(boss.id), main),
            (("comment", reply.as_str()), Some(a.owner), Some(a.tenant)),
            // They differ, or neither says.
            (("comment", reply.as_str()), Some(b.owner), None),
            (("item", on_a.as_str()), Some(b.owner), None),
            (("item", on_a.as_str()), Some(boss.id), None),
            (("item", nobody_text()), None, None),
            (("role", "x"), None, None),
            // An account that is gone: nobody knows whose it was.
            (("item", on_a.as_str()), Some(nobody), None),
        ];
        let calls = [
            (json!({ "id": on_b }), Some(b.owner), "ok", Some(b.tenant)),
            // It names no account, or no longer: whose words it holds is not known.
            (json!({ "id": on_b }), None, "ok", None),
            (json!({}), Some(a.owner), "ok", Some(a.tenant)),
            (json!({ "id": on_b }), Some(a.owner), "not_found", None),
            (json!({ "id": on_b }), None, "not_found", None),
            (json!({}), None, "ok", None),
        ];
        let mut expected = Vec::new();
        for (entity, user, site) in audit {
            expected.push((older_audit(entity, user, ago).await, site));
        }
        for (input, user, outcome, site) in calls {
            expected.push((older_tool(user, input, outcome, ago).await, site));
        }
        let ids: Vec<Uuid> = expected.iter().map(|(id, _)| *id).collect();
        let sites = || async {
            sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
                "SELECT id, tenant_id FROM audit_log WHERE id = ANY($1) \
                 UNION ALL SELECT id, tenant_id FROM tool_invocation WHERE id = ANY($1)",
            )
            .bind(&ids)
            .fetch_all(&app().db)
            .await
            .unwrap()
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
        };

        // Stopped after a batch or two, and gone on with until nothing is left.
        let name = common::owned_name("bg57s26");
        let (db, key) = (app().db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM audit_placing WHERE name LIKE $1 || '%'")
                .bind(key)
                .execute(&db)
                .await;
        });
        place(&name, 3, 1, accounts).await;
        for _ in 0..3 {
            place(&name, 500, 1_000, accounts).await;
        }
        let placed = sites().await;
        for (n, (id, site)) in expected.iter().enumerate() {
            assert_eq!(placed[id], *site, "row {n}");
        }

        // A second run from the start changes nothing.
        let again = common::owned_name("bg57s26");
        let (db, key) = (app().db.clone(), again.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM audit_placing WHERE name LIKE $1 || '%'")
                .bind(key)
                .execute(&db)
                .await;
        });
        place(&again, 500, 1_000, accounts).await;
        assert_eq!(sites().await, placed);

        // The placed rows are on their site's reports, the others on none.
        let owner = a.sign_in().await;
        assert_eq!(
            owner.count(&format!("{AUDIT}?q={on_a}")).await,
            3,
            "the item's own row and the two placed"
        );
    });
}

/// What a person writes in their own profile is for them and who administers
/// accounts. A call that names the profile, its type or its translation leaves
/// none of it in the trail, whoever reads it and however the call ended.
#[test]
fn a_profiles_words_are_in_nobodys_trail() {
    run_test(async {
        let site = seed_site("bg11p14trail").await;
        let (_, person) = site.person("bg11p14writer", site_roles::AUTHOR).await;
        let boss = network_admin().await;
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(person)
                .fetch_one(&app().db)
                .await
                .expect("the person's profile");
        let secret = format!("secret{}", suffix());
        let save = |id: Uuid, fields: Value| json!({ "id": id, "language": "it", "title": format!("Titolo {secret}"), "fields": fields });
        let call = |name: &'static str, input: Value| site.tool(person, Channel::Form, name, input);
        call("item_translation_save", save(profile, json!({})))
            .await
            .expect("a person translates their own profile");
        let translation: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE host_id = $1")
            .bind(profile)
            .fetch_one(&app().db)
            .await
            .expect("the translation");
        let private = json!({ "quiet_hours_start": secret, "notify_push": true });
        let mut again = save(profile, json!({}));
        again["title"] = json!(format!("Altro {secret}"));
        call("item_translation_save", again)
            .await
            .expect("and does so again");
        // However these end, each leaves a row.
        let _ = call("item_translation_save", save(profile, private.clone())).await;
        let _ = call("item_translation_save", save(translation, private.clone())).await;
        let simple =
            json!({ "id": profile.simple().to_string(), "title": secret, "fields": private });
        let _ = call("item_update", simple).await;
        let made = json!({ "content_type": "profile", "title": secret, "fields": private });
        call("item_create", made)
            .await
            .expect_err("a profile is made with its account");
        // A post keeps what was asked of it, whatever the words name.
        let post = item_on(&site).await;
        let words = format!("Post {}", suffix());
        site.tool(
            site.owner,
            Channel::Form,
            "item_update",
            json!({ "id": post, "title": words, "fields": {}, "log": profile }),
        )
        .await
        .expect("the owner edits a post");
        // A network administrator on the site leaves the ids alone.
        let _ = site
            .tool(
                boss.id,
                Channel::Form,
                "item_translation_save",
                save(profile, json!({ "notify_push": true })),
            )
            .await;

        // Too much to keep: the row says so, as for any item.
        let long = "x".repeat(70_000);
        let _ = site
            .tool(
                site.owner,
                Channel::Form,
                "item_update",
                json!({ "id": post, "title": long, "fields": {} }),
            )
            .await;
        // A version of the translation deleted by an administrator.
        let version: Uuid = sqlx::query_scalar(
            "SELECT r.id FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.id = $1 AND r.id <> i.current_revision_id LIMIT 1",
        )
        .bind(translation)
        .fetch_one(&app().db)
        .await
        .expect("an older version of the translation");
        let boss = trovato_kernel::tap::UserContext::authenticated(
            boss.id,
            vec![
                "administer site".into(),
                "administer users".into(),
                "delete revisions".into(),
            ],
        );
        tenant_scope::scope(
            scope_of(site.tenant),
            app()
                .state
                .items()
                .delete_revision(translation, version, &boss),
        )
        .await
        .expect("an administrator deletes the version");

        let kept: Vec<String> = sqlx::query_scalar(
            "SELECT r.input::text FROM tool_invocation r WHERE r.tenant_id = $1 \
             UNION ALL SELECT a.details::text FROM audit_log a WHERE a.tenant_id = $1 \
             UNION ALL SELECT n.details::text FROM audit_network_actor n WHERE n.tenant_id = $1",
        )
        .bind(site.tenant)
        .fetch_all(&app().db)
        .await
        .expect("read the trail");
        let about: Vec<&String> = kept
            .iter()
            .filter(|row| row.contains(&profile.to_string()) || row.contains("\"language\""))
            .collect();
        assert!(about.len() >= 5, "the calls are recorded: {kept:?}");
        assert!(kept.iter().any(|row| row.contains("\"_truncated\": true")));
        assert!(kept.iter().any(|row| row.contains(&version.to_string())));
        let told = |row: &String| row.contains(&post) && row.contains(&words);
        assert!(kept.iter().any(told), "the post's row: {kept:?}");
        for row in &kept {
            assert!(!row.contains(&secret), "a written word: {row}");
            assert!(!row.contains("notify_push"), "a value: {row}");
        }
        let owner = site.sign_in().await;
        for path in [TOOLS, AUDIT] {
            let page = owner.page(path).await;
            assert!(page.contains(&profile.to_string()), "{path} has the rows");
            assert!(!page.contains(&secret), "{path} on the site");
        }
    });
}

/// A profile goes to another site with its account, so a row about it that is
/// older than the site is not of that site.
#[test]
fn an_older_row_about_a_profile_is_not_given_to_a_younger_site() {
    run_test(async {
        PLACING.hold().await;
        let site = seed_site("bg11p14young").await;
        created_ago(site.tenant, 1_800).await;
        let accounts = accounts_have_a_site_since(10_800).await;
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(site.owner)
                .fetch_one(&app().db)
                .await
                .expect("the owner's profile");
        let about = ("item", &*profile.to_string());
        let rows = [
            (older_audit(about, None, 3_600).await, None),
            (older_audit(about, Some(site.owner), 3_600).await, None),
            (older_audit(about, None, 900).await, Some(site.tenant)),
        ];
        let name = common::owned_name("bg11p14");
        let (db, key) = (app().db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM audit_placing WHERE name LIKE $1 || '%'")
                .bind(key)
                .execute(&db)
                .await;
        });
        place(&name, 500, 1_000, accounts).await;
        for (n, (row, expected)) in rows.into_iter().enumerate() {
            let of: Option<Uuid> =
                sqlx::query_scalar("SELECT tenant_id FROM audit_log WHERE id = $1")
                    .bind(row)
                    .fetch_one(&app().db)
                    .await
                    .expect("the row");
            assert_eq!(of, expected, "row {n}");
        }
    });
}

/// An item id no item has.
fn nobody_text() -> &'static str {
    "0193a5a0-ffff-7000-8000-00000000dead"
}
