#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The menu screens and the item form work on link items (BG15 part 21).
//!
//! A menu link is an item of the type `menu_link`. Its form shows the fields the
//! type has, leads to a page that was picked or to an address that was written,
//! and saves as an item is saved. A menu's page names where each link leads, by
//! the page's title to somebody who may view the page and by its address to
//! anybody else. How many levels a menu has is set on the menu's own form.
//!
//! Everything here runs on a scratch database of its own, dropped when the
//! process ends. Requires Postgres (a user allowed to create a database) and
//! Redis.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_in};
use serde_json::{Value, json};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateUrlAlias, CreateUser, UrlAlias, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg15v-menus.invalid";
const BASE_DOMAIN: &str = "bg15v-menus.invalid";
const PASSWORD: &str = "test-password-123";

const MENUS: &str = "/admin/structure/menus";
const MENU_FORM: &str = "menu_form";
const LINK_FORM: &str = "menu_link_form";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Held by every test while it runs, and by one that counts statements alone: the
/// caches are the process's, and what another test clears a page reads again.
static ALONE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// Run a test beside the others.
fn run_test(test: impl Future<Output = ()>) {
    common::run_test(async {
        let _beside = ALONE.read().await;
        test.await;
    });
}

/// Run a test that counts statements, with no other beside it.
fn run_alone(test: impl Future<Output = ()>) {
    common::run_test(async {
        let _alone = ALONE.write().await;
        test.await;
    });
}

/// A `host` mode app on a scratch database of its own.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg15v").await;
                let url = db.url();
                db.keep_until_exit().await;
                TestApp::with_config(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 8;
                    config.themes_dirs = vec![common::project_root().join("themes")];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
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
    machine: String,
    host: String,
    tenant: Uuid,
    owner: Uuid,
}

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
    app.state
        .tenant_domains()
        .reload_from_db(&app.db)
        .await
        .expect("route the new site");
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        machine,
        host: created.primary_domain.expect("a primary domain"),
        tenant: created.tenant.id,
        owner: created.owner_id,
    }
}

impl Site {
    async fn owner(&self) -> Browser {
        Browser::sign_in(&self.host, "owner").await
    }

    async fn tool(&self, name: &str, input: Value) -> Result<Value, ToolError> {
        call(self.tenant, self.owner, name, input).await
    }

    /// A menu made with the tool.
    async fn menu(&self, name: &str) {
        self.tool("menu_create", json!({ "name": name, "label": name }))
            .await
            .expect("make a menu");
    }

    /// A link made with the tool: its id.
    async fn link(&self, menu: &str, title: &str, path: &str, parent: Option<Uuid>) -> Uuid {
        let made = self
            .tool(
                "menu_link_create",
                json!({ "menu_name": menu, "title": title, "path": path, "parent_id": parent.map(|p| p.to_string()) }),
            )
            .await
            .expect("make a link");
        serde_json::from_value(made["id"].clone()).unwrap()
    }

    /// A chain of `levels` links, each under the one before: their ids.
    async fn chain(&self, menu: &str, levels: usize) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = Vec::new();
        for level in 1..=levels {
            let id = self
                .link(
                    menu,
                    &format!("Level {level}"),
                    &format!("/level-{level}"),
                    ids.last().copied(),
                )
                .await;
            ids.push(id);
        }
        ids
    }

    /// A page of the site at `address`, published when `status` is 1.
    async fn page(&self, title: &str, address: &str, status: i16) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language, item_group_id, tenant_id) \
             VALUES ($1, 'page', $2, $3, $4, 1, 1, '{}', $5, 'en', $1, $6)",
        )
        .bind(id)
        .bind(title)
        .bind(self.owner)
        .bind(status)
        .bind(LIVE_STAGE_ID)
        .bind(self.tenant)
        .execute(&app().db)
        .await
        .expect("store a page");
        tenant_scope::scope(
            scope_of(self.tenant),
            UrlAlias::create(
                &app().db,
                CreateUrlAlias {
                    source: format!("/item/{id}"),
                    alias: address.to_string(),
                    language: None,
                    stage_id: None,
                },
            ),
        )
        .await
        .expect("give the page an address");
        id
    }

    /// Somebody of the site whose one role holds `permissions`, signed in.
    async fn member(&self, name: &str, permissions: &[&str]) -> (Uuid, Browser) {
        let db = &app().db;
        let made = tenant_scope::scope(
            scope_of(self.tenant),
            User::create(
                db,
                CreateUser {
                    name: name.to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("{name}-{}@{BASE_DOMAIN}", self.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("make an account");
        let role = site_roles::add_role(
            db,
            &self.machine,
            &format!("{name}_role"),
            &["access content"],
        )
        .await
        .expect("make a role");
        // Past the service: some of these no site may give, and none may help.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) SELECT $1, unnest($2::text[]) \
             ON CONFLICT DO NOTHING",
        )
        .bind(role)
        .bind(permissions)
        .execute(db)
        .await
        .expect("grant the permissions");
        site_roles::add_member(db, &self.machine, name, &[format!("{name}_role").as_str()])
            .await
            .expect("give the role");
        (made.id, Browser::sign_in(&self.host, name).await)
    }

    /// An administrator of the network, by name.
    async fn network_admin(&self) -> String {
        let name = format!("admin-{}", suffix());
        app()
            .create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        name
    }

    /// Put a link on a stage, as a stage's own link is.
    async fn to_stage(&self, id: Uuid, stage: Uuid) {
        sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
            .bind(id)
            .bind(stage)
            .execute(&app().db)
            .await
            .expect("put the link on the stage");
        app().state.items().invalidate(id);
    }

    /// A field the site gives its links.
    async fn link_field(&self, name: &str, label: &str, kind: &str, required: bool) {
        let types = app().state.content_types();
        tenant_scope::scope(scope_of(self.tenant), async {
            types
                .add_field("menu_link", name, label, kind)
                .await
                .expect("add a field to links");
            types
                .update_field("menu_link", name, label, required, 1)
                .await
                .expect("say whether it is required");
        })
        .await;
    }

    /// `links` links in `menu`, the top ones ten and the rest under them, each to a
    /// page of its own.
    async fn many_links(&self, menu: &str, links: i32) {
        let mut tx = app().db.begin().await.unwrap();
        for insert in [
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language, item_group_id, tenant_id) \
             SELECT md5($1 || 'p' || n)::uuid, 'page', 'Page ' || n, $3, 1, 1, 1, '{}', $4, 'en', \
                    md5($1 || 'p' || n)::uuid, $5 FROM generate_series(1, $2) n",
            "INSERT INTO item (id, type, kind, menu_name, title, author_id, status, created, changed, \
                               fields, stage_id, language, item_group_id, tenant_id) \
             SELECT md5($1 || n)::uuid, 'menu_link', 7, $1, 'Link ' || n, $3, 1, 1, 1, \
                    jsonb_build_object('link', jsonb_build_object('target_item', md5($1 || 'p' || n)::uuid), \
                                       'weight', n) \
                    || CASE WHEN n > 10 THEN jsonb_build_object('parent', md5($1 || (n % 10 + 1))::uuid) \
                            ELSE '{}' END, \
                    $4, 'en', md5($1 || n)::uuid, $5 FROM generate_series(1, $2) n",
        ] {
            sqlx::query(insert)
                .bind(menu)
                .bind(links)
                .bind(self.owner)
                .bind(LIVE_STAGE_ID)
                .bind(self.tenant)
                .execute(&mut *tx)
                .await
                .expect("store many links");
        }
        tx.commit().await.unwrap();
        sqlx::query("ANALYZE item")
            .execute(&app().db)
            .await
            .unwrap();
    }

    /// Let the field `name` of the site's links hold any number of values.
    async fn many_values(&self, name: &str) {
        tenant_scope::scope(
            scope_of(self.tenant),
            app()
                .state
                .content_types()
                .update_field("menu_link", name, name, false, -1),
        )
        .await
        .expect("let the field hold several values");
    }

    /// Limit who may change the fields `names` of the site's links.
    async fn limit_link_fields(&self, names: &[&str]) {
        let limits: Vec<(String, FieldLimits)> = names
            .iter()
            .map(|name| {
                (
                    (*name).to_string(),
                    FieldLimits {
                        view: true,
                        edit: true,
                    },
                )
            })
            .collect();
        tenant_scope::scope(
            scope_of(self.tenant),
            app()
                .state
                .content_types()
                .set_field_limits("menu_link", &limits),
        )
        .await
        .expect("limit the fields");
    }
}

async fn call(tenant: Uuid, user: Uuid, name: &str, input: Value) -> Result<Value, ToolError> {
    tenant_scope::scope(
        scope_of(tenant),
        tools::invoke(
            &app().state,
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

/// `run`'s own result, and the number of statements it sent.
async fn statements_of<T>(run: impl Future<Output = T>) -> (T, usize) {
    struct Statements(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "sqlx::query" {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    common::scoped_subscribers_see_every_callsite();
    let seen = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Statements(seen.clone()));
    let result = run.with_subscriber(subscriber).await;
    (result, seen.load(Ordering::Relaxed))
}

/// The page at `path` for `browser`, and the fewest statements of a few reads of it.
/// The first reads fill the caches, and another process may clear them, so that is what
/// the page itself costs. Only of a test that runs alone ([`run_alone`]).
async fn fewest(browser: &Browser, path: &str) -> (String, usize) {
    let (mut page, mut fewest) = (String::new(), usize::MAX);
    for _ in 0..12 {
        let (answer, statements) = statements_of(browser.get(path)).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        page = answer.body;
        fewest = fewest.min(statements);
    }
    (page, fewest)
}

/// The number of levels a menu's record allows.
async fn max_depth(tenant: Uuid, menu: &str) -> i32 {
    sqlx::query_scalar("SELECT max_depth FROM menu WHERE tenant_id = $1 AND name = $2")
        .bind(tenant)
        .bind(menu)
        .fetch_one(&app().db)
        .await
        .expect("read the menu record")
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host.
struct Browser {
    host: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,
    body: String,
}

impl Browser {
    fn anonymous(host: &str) -> Self {
        Self {
            host: host.to_string(),
            cookies: String::new(),
        }
    }

    async fn sign_in(host: &str, name: &str) -> Self {
        let response = app()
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
        Self {
            host: host.to_string(),
            cookies: extract_cookies(&response),
        }
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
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
        Answer {
            status,
            // Autoescape writes `/` as `&#x2F;`; read it as a browser does.
            body: String::from_utf8_lossy(&bytes)
                .replace("&#x2F;", "/")
                .replace("&#x27;", "'"),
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

    async fn post(&self, path: &str, fields: &[(String, String)]) -> Answer {
        let body = fields
            .iter()
            .map(|(name, value)| {
                format!(
                    "{}={}",
                    urlencoding::encode(name),
                    urlencoding::encode(value)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }

    /// Open the form at `path` and send it with these values.
    async fn submit(&self, path: &str, form: &str, values: &[(&str, &str)]) -> Answer {
        let html = self.page(path).await;
        let mut fields = hidden(&html, form);
        for (name, value) in values {
            fields.push(((*name).to_string(), (*value).to_string()));
        }
        self.post(path, &fields).await
    }
}

/// The token and build id a form's page carries.
fn hidden(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    vec![
        (
            "_token".to_string(),
            common::input_value_in(form, "_token").expect("a CSRF token"),
        ),
        (
            "_form_build_id".to_string(),
            common::form_build_id(html, form_id),
        ),
    ]
}

/// The revision an open form is about, as it sends it back.
fn revision_of(html: &str) -> Option<(String, String)> {
    let form = form_in(html, LINK_FORM)?;
    Some((
        "revision".to_string(),
        common::input_value_in(form, "revision")?,
    ))
}

fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

/// The error a form shows at the control `field`, tied to it by its id.
fn error_at<'a>(html: &'a str, field: &str) -> Option<&'a str> {
    let at = html.find(&format!("id=\"{field}-error\""))?;
    assert!(
        html.contains(&format!(" {field}-error\""))
            || html.contains(&format!("=\"{field}-error\"")),
        "the control {field} names its error"
    );
    let text = &html[at..];
    Some(&text[..text.find("</p>")?])
}

// ---------------------------------------------------------------------------
// A telephone number
// ---------------------------------------------------------------------------

/// A link may lead to a telephone number. It is drawn as it was written.
#[test]
fn a_link_to_a_telephone_number_is_drawn_as_written() {
    run_test(async {
        let a = seed_site("bg15vtel").await;
        let owner = a.owner().await;
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/main/add"),
                    LINK_FORM,
                    &[("title", "Call us"), ("path", "tel:+39-055-12345")],
                )
                .await,
        );
        a.link("main", "Reception", "tel:+3905599999;ext=12", None)
            .await;
        let page = Browser::anonymous(&a.host).page("/").await;
        for address in ["tel:+39-055-12345", "tel:+3905599999;ext=12"] {
            assert!(
                page.contains(&format!("href=\"{address}\"")),
                "{address} is drawn as written: {page}"
            );
        }
    });
}

/// What is no address a link may have is refused at the path, on the form.
#[test]
fn an_address_no_link_may_have_is_refused_at_the_path() {
    run_test(async {
        let a = seed_site("bg15vbad").await;
        a.menu("out").await;
        let owner = a.owner().await;
        for path in [
            "javascript:alert(1)",
            "data:text/html,x",
            "ftp://example.com/",
            "tel:",
            "tel:+",
            "tel:call-us",
            "tel:12\"onclick=x",
        ] {
            let answer = owner
                .submit(
                    &format!("{MENUS}/out/add"),
                    LINK_FORM,
                    &[("title", "Bad"), ("path", path)],
                )
                .await;
            assert_ne!(answer.status, StatusCode::SEE_OTHER, "{path}");
            let said = error_at(&answer.body, "path").unwrap_or_else(|| panic!("{path}: no error"));
            assert!(said.contains("tel:"), "{path}: {said}");
        }
    });
}

// ---------------------------------------------------------------------------
// How many levels a menu has
// ---------------------------------------------------------------------------

/// The form of a menu sets how many levels it has, from 1 to 16, and says 9 for
/// a new one. Changing the label alone keeps it.
#[test]
fn the_menus_form_sets_its_levels() {
    run_test(async {
        let a = seed_site("bg15vlev").await;
        let owner = a.owner().await;
        let html = owner.page(&format!("{MENUS}/add")).await;
        assert_eq!(
            common::input_value_in(form_in(&html, MENU_FORM).unwrap(), "max_depth").as_deref(),
            Some("9")
        );
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/add"),
                    MENU_FORM,
                    &[
                        ("label", "Deep"),
                        ("machine_name", "deep"),
                        ("max_depth", "12"),
                    ],
                )
                .await,
        );
        assert_eq!(max_depth(a.tenant, "deep").await, 12);
        let edit = format!("{MENUS}/deep/edit");
        for bad in ["0", "17", "-1", "x", "3.5", "99999999999"] {
            let answer = owner
                .submit(&edit, MENU_FORM, &[("label", "Deep"), ("max_depth", bad)])
                .await;
            assert_ne!(answer.status, StatusCode::SEE_OTHER, "{bad}");
            let said = error_at(&answer.body, "max_depth")
                .unwrap_or_else(|| panic!("{bad}: {}", answer.body));
            assert!(said.contains("from 1 to 16"), "{bad}: {said}");
            // What was typed is still there.
            assert!(answer.body.contains(&format!("value=\"{bad}\"")), "{bad}");
        }
        assert_eq!(max_depth(a.tenant, "deep").await, 12);
        saved(
            &owner
                .submit(&edit, MENU_FORM, &[("label", "Deep"), ("max_depth", "16")])
                .await,
        );
        assert_eq!(max_depth(a.tenant, "deep").await, 16);
        // A form without the field, as every one was, and a tool without it.
        saved(&owner.submit(&edit, MENU_FORM, &[("label", "Deeper")]).await);
        a.tool("menu_update", json!({ "name": "deep", "label": "Deepest" }))
            .await
            .expect("relabel");
        assert_eq!(max_depth(a.tenant, "deep").await, 16);
    });
}

/// The tools set and say it, by the same rule.
#[test]
fn the_menu_tools_set_its_levels() {
    run_test(async {
        let a = seed_site("bg15vlevt").await;
        let made = a
            .tool(
                "menu_create",
                json!({ "name": "deep", "label": "Deep", "max_depth": 2 }),
            )
            .await
            .expect("make it");
        assert_eq!(made["max_depth"], json!(2));
        for bad in [0, 17, -3] {
            let refused = a
                .tool("menu_update", json!({ "name": "deep", "max_depth": bad }))
                .await
                .expect_err("out of range");
            assert!(refused.to_string().contains("from 1 to 16"), "{refused}");
            a.tool(
                "menu_create",
                json!({ "name": "other", "label": "Other", "max_depth": bad }),
            )
            .await
            .expect_err("out of range");
        }
        a.tool("menu_update", json!({ "name": "deep", "max_depth": 3 }))
            .await
            .expect("raise it");
        let read = a
            .tool("menu_get", json!({ "name": "deep" }))
            .await
            .expect("read it");
        assert_eq!(read["max_depth"], json!(3));
        // A menu every site has and nobody has written yet.
        a.tool("menu_update", json!({ "name": "utility", "max_depth": 4 }))
            .await
            .expect("a standard menu");
        assert_eq!(max_depth(a.tenant, "utility").await, 4);
    });
}

/// Fewer levels than the links have is refused at the field, saying how many
/// they have.
#[test]
fn a_menu_keeps_the_levels_its_links_need() {
    run_test(async {
        let a = seed_site("bg15vneed").await;
        a.menu("deep").await;
        a.chain("deep", 5).await;
        let owner = a.owner().await;
        let edit = format!("{MENUS}/deep/edit");
        let answer = owner
            .submit(&edit, MENU_FORM, &[("label", "New"), ("max_depth", "4")])
            .await;
        assert_ne!(answer.status, StatusCode::SEE_OTHER);
        let said = error_at(&answer.body, "max_depth").expect("an error at the field");
        assert!(said.contains("5 levels deep"), "{said}");
        assert!(
            answer.body.contains("value=\"New\""),
            "the label typed is kept"
        );
        assert_eq!(max_depth(a.tenant, "deep").await, 9);
        a.tool("menu_update", json!({ "name": "deep", "max_depth": 4 }))
            .await
            .expect_err("the tool too");
        saved(
            &owner
                .submit(&edit, MENU_FORM, &[("label", "New"), ("max_depth", "5")])
                .await,
        );
        assert_eq!(max_depth(a.tenant, "deep").await, 5);
    });
}

/// A link going one level deeper and a menu being given fewer levels, at the same
/// time: whichever is second is refused, and no link is deeper than its menu allows.
#[test]
fn a_menu_is_not_made_shallower_than_a_link_being_added() {
    run_test(async {
        let a = seed_site("bg15vrace").await;
        for round in 0..6 {
            let menu = format!("deep{round}");
            a.menu(&menu).await;
            let ids = a.chain(&menu, 2).await;
            let (added, lowered) = tokio::join!(
                a.tool(
                    "menu_link_create",
                    json!({ "menu_name": menu, "title": "Third", "path": "/third", "parent_id": ids[1].to_string() }),
                ),
                a.tool("menu_update", json!({ "name": menu, "max_depth": 2 })),
            );
            assert_ne!(
                added.is_ok(),
                lowered.is_ok(),
                "one of the two: {added:?} {lowered:?}"
            );
        }
    });
}

/// The refusal of a link that would be too deep says where the levels are set,
/// and with more of them the same link is saved.
#[test]
fn the_refusal_of_a_deep_link_leads_to_the_menus_levels() {
    run_test(async {
        let a = seed_site("bg15vway").await;
        a.menu("deep").await;
        let ids = a.chain("deep", 2).await;
        a.tool("menu_update", json!({ "name": "deep", "max_depth": 2 }))
            .await
            .expect("two levels");
        let owner = a.owner().await;
        let add = format!("{MENUS}/deep/add");
        let parent = ids[1].to_string();
        let values = [
            ("title", "Third"),
            ("path", "/third"),
            ("parent_id", parent.as_str()),
            ("weight", "7"),
        ];
        let answer = owner.submit(&add, LINK_FORM, &values).await;
        assert_ne!(answer.status, StatusCode::SEE_OTHER);
        let said = error_at(&answer.body, "parent_id").expect("an error at the parent");
        assert!(said.contains("the 2 levels this menu has"), "{said}");
        assert!(said.contains("Most levels"), "it names the setting: {said}");
        let form = form_in(&answer.body, LINK_FORM).unwrap();
        assert!(
            form.contains(&format!("href=\"{MENUS}/deep/edit\"")),
            "the form leads to the menu's settings"
        );
        for (field, typed) in [("title", "Third"), ("path", "/third"), ("weight", "7")] {
            assert_eq!(
                common::input_value_in(form, field).as_deref(),
                Some(typed),
                "{field} is kept"
            );
        }
        assert!(
            form.contains(&format!("<option value=\"{parent}\" selected")),
            "the parent is kept"
        );
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/deep/edit"),
                    MENU_FORM,
                    &[("label", "Deep"), ("max_depth", "3")],
                )
                .await,
        );
        saved(&owner.submit(&add, LINK_FORM, &values).await);
    });
}

// ---------------------------------------------------------------------------
// A link is saved as an item is
// ---------------------------------------------------------------------------

/// The item a link is: its author, its fields, its current revision, that
/// revision's author, and its stage.
#[derive(Debug, sqlx::FromRow)]
struct Stored {
    title: String,
    author_id: Uuid,
    fields: Value,
    current_revision_id: Uuid,
    revised_by: Uuid,
    stage_id: Uuid,
}

async fn stored(id: Uuid) -> Stored {
    sqlx::query_as(
        "SELECT i.title, i.author_id, i.fields, i.current_revision_id, r.author_id AS revised_by, \
                i.stage_id \
         FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
         WHERE i.id = $1 AND i.kind = 7",
    )
    .bind(id)
    .fetch_one(&app().db)
    .await
    .expect("the link's item")
}

async fn link_titled(site: &Site, title: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM item WHERE tenant_id = $1 AND kind = 7 AND title = $2")
        .bind(site.tenant)
        .bind(title)
        .fetch_one(&app().db)
        .await
        .unwrap_or_else(|e| panic!("the link {title}: {e}"))
}

/// A link made and changed on its form is an item its editor wrote, with a
/// revision of theirs for each save.
#[test]
fn a_link_is_saved_as_an_item_of_its_editor() {
    run_test(async {
        let a = seed_site("bg15vsave").await;
        let page = a.page("About us", "/about", 1).await;
        let owner = a.owner().await;
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/main/add"),
                    LINK_FORM,
                    &[("title", "About"), ("path", "/about"), ("weight", "4")],
                )
                .await,
        );
        let id = link_titled(&a, "About").await;
        let made = stored(id).await;
        assert_eq!((made.author_id, made.revised_by), (a.owner, a.owner));
        assert_eq!(made.fields["link"], json!({ "target_item": page }));
        assert_eq!(made.fields["_path"], json!("/about"));
        assert_eq!(made.fields["weight"], json!(4));

        let edit = format!("{MENUS}/main/{id}/edit");
        saved(
            &owner
                .submit(
                    &edit,
                    LINK_FORM,
                    &[("title", "Who we are"), ("path", "/about")],
                )
                .await,
        );
        let changed = stored(id).await;
        assert_eq!(changed.title, "Who we are");
        assert_eq!(changed.revised_by, a.owner);
        assert_ne!(changed.current_revision_id, made.current_revision_id);
        assert_eq!(
            changed.fields, made.fields,
            "what nobody changed is as it was"
        );
    });
}

/// Who may change a link is who may change the site's menus, and nobody else:
/// no permission about items lets a person in, and none is asked of them.
#[test]
fn the_menus_permission_alone_changes_a_link() {
    run_test(async {
        let a = seed_site("bg15vwho").await;
        let stage = common::create_test_stage(app(), "bg15vwho").await;
        let live = a.link("main", "On Live", "/on-live", None).await;
        let staged = a.link("main", "On a stage", "/on-stage", None).await;
        a.to_stage(staged, stage).await;

        // Every grant about items, and none about menus.
        let (editor, their) = a
            .member(
                "editor",
                &[
                    "access content",
                    "edit any content",
                    "delete any content",
                    "edit any menu_link",
                    "delete any menu_link",
                    "create menu_link content",
                    "publish content",
                    "administer content",
                ],
            )
            .await;
        for path in [
            MENUS.to_string(),
            format!("{MENUS}/main"),
            format!("{MENUS}/main/add"),
            format!("{MENUS}/main/{live}/edit"),
            format!("{MENUS}/main/{staged}/edit"),
            format!("{MENUS}/main/{live}/delete"),
            format!("{MENUS}/main/edit"),
        ] {
            assert_eq!(
                their.get(&path).await.status,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        for (tool, input) in [
            (
                "menu_link_create",
                json!({ "menu_name": "main", "title": "X", "path": "/x" }),
            ),
            ("menu_link_update", json!({ "id": live, "title": "X" })),
            ("menu_link_update", json!({ "id": staged, "title": "X" })),
            ("menu_link_delete", json!({ "id": live })),
        ] {
            let refused = call(a.tenant, editor, tool, input.clone()).await;
            assert!(
                matches!(refused, Err(ToolError::Forbidden { .. })),
                "{tool} {input}: {refused:?}"
            );
        }

        // The menus' permission, and nothing about items.
        let (keeper, _) = a.member("keeper", &["administer site menus"]).await;
        let made = call(
            a.tenant,
            keeper,
            "menu_link_create",
            json!({ "menu_name": "main", "title": "Kept", "path": "/kept" }),
        )
        .await
        .expect("the menus' keeper adds a link");
        let made: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        for id in [made, live, staged] {
            call(
                a.tenant,
                keeper,
                "menu_link_update",
                json!({ "id": id, "title": "Renamed", "hidden": true, "path": format!("/r-{id}") }),
            )
            .await
            .expect("the menus' keeper changes a link");
        }
        assert_eq!(
            stored(staged).await.stage_id,
            stage,
            "it stays on its stage"
        );
        for id in [made, live, staged] {
            call(a.tenant, keeper, "menu_link_delete", json!({ "id": id }))
                .await
                .expect("the menus' keeper deletes a link");
        }

        // The network's administrator, on the network.
        let admin = common::user_id_of(app(), &a.network_admin().await).await;
        let made = call(
            DEFAULT_TENANT_ID,
            admin,
            "menu_link_create",
            json!({ "menu_name": "main", "title": "Network", "path": format!("/n-{}", suffix()) }),
        )
        .await
        .expect("the network's administrator adds a link");
        call(
            DEFAULT_TENANT_ID,
            admin,
            "menu_link_delete",
            json!({ "id": made["id"] }),
        )
        .await
        .expect("and deletes it");
    });
}

/// A limit on who may see or change a field of an item keeps nobody who may
/// change the menus from the fields every link has.
#[test]
fn a_field_limit_keeps_nobody_from_what_every_link_has() {
    run_test(async {
        let a = seed_site("bg15vlimit").await;
        let id = a.link("main", "Before", "/before", None).await;
        a.limit_link_fields(&["link", "weight", "parent"]).await;
        let owner = a.owner().await;
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/main/{id}/edit"),
                    LINK_FORM,
                    &[("title", "After"), ("path", "/after"), ("weight", "9")],
                )
                .await,
        );
        let changed = stored(id).await;
        assert_eq!(changed.fields["link"], json!({ "uri": "/after" }));
        assert_eq!(changed.fields["weight"], json!(9));
    });
}

/// A form opened before somebody else saved the link is refused, and says so.
#[test]
fn an_older_form_does_not_undo_a_newer_save() {
    run_test(async {
        let a = seed_site("bg15vstale").await;
        let id = a.link("main", "First", "/first", None).await;
        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{id}/edit");
        let old = owner.page(&edit).await;
        saved(
            &owner
                .submit(
                    &edit,
                    LINK_FORM,
                    &[("title", "Second"), ("path", "/second")],
                )
                .await,
        );
        let mut fields = hidden(&old, LINK_FORM);
        fields.extend(revision_of(&old));
        for (name, value) in [("title", "Third"), ("path", "/first")] {
            fields.push((name.to_string(), value.to_string()));
        }
        let refused = owner.post(&edit, &fields).await;
        assert_eq!(refused.status, StatusCode::OK, "{}", refused.body);
        assert!(
            refused.body.contains("Somebody else saved this link"),
            "{}",
            refused.body
        );
        assert!(
            refused.body.contains("value=\"Third\""),
            "what was typed is kept"
        );
        assert_eq!(stored(id).await.title, "Second");

        // A tool that names no revision writes over what is there, and one that
        // names an older one is refused.
        let old = stored(id).await.current_revision_id;
        a.tool("menu_link_update", json!({ "id": id, "title": "Fourth" }))
            .await
            .expect("a change that names no revision");
        let refused = a
            .tool(
                "menu_link_update",
                json!({ "id": id, "title": "Fifth", "revision": old }),
            )
            .await;
        assert!(
            matches!(refused, Err(ToolError::Conflict { .. })),
            "{refused:?}"
        );
        assert_eq!(stored(id).await.title, "Fourth");
    });
}

/// Saving a link changes what was changed and leaves the rest as it is stored,
/// the kernel's own keys too.
#[test]
fn a_save_leaves_what_it_does_not_change_as_it_is() {
    run_test(async {
        let a = seed_site("bg15vkeep").await;
        a.page("Kept", "/kept", 1).await;
        let id = a.link("main", "Kept", "/kept", None).await;
        let other = a.link("footer", "Other", "/other", None).await;
        // Under a link of another menu, as links from before they were items can be.
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('_under', $2::text) WHERE id = $1",
        )
        .bind(id)
        .bind(other.to_string())
        .execute(&app().db)
        .await
        .unwrap();
        app().state.items().invalidate(id);
        let before = stored(id).await.fields;

        let change = |change: Value| {
            let mut input = change;
            input["id"] = json!(id);
            a.tool("menu_link_update", input)
        };
        change(json!({ "title": "New text" }))
            .await
            .expect("rename it");
        assert_eq!(stored(id).await.fields, before);
        change(json!({ "path": "/kept" }))
            .await
            .expect("give it its own path");
        assert_eq!(stored(id).await.fields, before);
        change(json!({ "weight": 3 })).await.expect("weigh it");
        let mut wanted = before.clone();
        wanted["weight"] = json!(3);
        assert_eq!(stored(id).await.fields, wanted);
        change(json!({ "parent_id": "" }))
            .await
            .expect("put it at the top");
        assert_eq!(stored(id).await.fields.get("_under"), None);
        change(json!({ "path": "/away" }))
            .await
            .expect("lead it away");
        assert_eq!(
            stored(id).await.fields,
            json!({ "link": { "uri": "/away" }, "weight": 3 })
        );
    });
}

/// A link may be written to anything it could be written to before: a page
/// nobody sees yet, a file, a mail address, a path with nothing at it.
#[test]
fn a_link_may_be_written_to_what_it_always_could() {
    run_test(async {
        let a = seed_site("bg15vany").await;
        let hidden = a.page("Not yet", "/not-yet", 0).await;
        let stranger = a.member("stranger", &["access content"]).await.0;
        let file = format!("/files/{}/secret.pdf", a.tenant.simple());
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
                                       created, changed, tenant_id) \
             VALUES ($1, $2, 'secret.pdf', $3, 'application/pdf', 1, 0, 0, 0, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(stranger)
        .bind(format!("local://{}/secret.pdf", a.tenant.simple()))
        .bind(a.tenant)
        .execute(&app().db)
        .await
        .expect("store a file");
        for (path, leads) in [
            ("/not-yet", json!({ "target_item": hidden })),
            (
                "mailto:hello@example.org",
                json!({ "uri": "mailto:hello@example.org" }),
            ),
            (
                "/nothing/here?a=b#c",
                json!({ "uri": "/nothing/here?a=b#c" }),
            ),
            (file.as_str(), json!({ "uri": file })),
        ] {
            let made = a.link("main", path, path, None).await;
            assert_eq!(stored(made).await.fields["link"], leads, "{path}");
            let other = a.link("footer", path, "/x", None).await;
            a.tool("menu_link_update", json!({ "id": other, "path": path }))
                .await
                .unwrap_or_else(|e| panic!("{path}: {e:?}"));
            assert_eq!(stored(other).await.fields["link"], leads, "{path}");
        }
        // Naming the file does not attach it: it is no more public than it was.
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_reference r JOIN item i ON i.id = r.source_id \
             WHERE i.tenant_id = $1 AND i.kind = 7 AND r.field = 'link' \
               AND r.target_id IN (SELECT media_id FROM file_managed WHERE tenant_id = $1)",
        )
        .bind(a.tenant)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(held, 0);
        let status: i16 =
            sqlx::query_scalar("SELECT status FROM file_managed WHERE tenant_id = $1")
                .bind(a.tenant)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(status, 0, "the file is still nobody's");
    });
}

/// Two people give two links one address at once: one of them is refused.
#[test]
fn one_address_given_to_two_links_at_once_is_kept_by_one() {
    run_test(async {
        let a = seed_site("bg15vrace").await;
        a.page("Raced", "/raced", 1).await;
        let (one, two) = (
            a.link("main", "One", "/one", None).await,
            a.link("main", "Two", "/two", None).await,
        );
        for path in ["/raced", "/nowhere"] {
            let (first, second) = tokio::join!(
                a.tool("menu_link_update", json!({ "id": one, "path": path })),
                a.tool("menu_link_update", json!({ "id": two, "path": path }))
            );
            assert!(
                first.is_ok() != second.is_ok(),
                "{path}: {first:?} {second:?}"
            );
            let refused = first.err().or(second.err()).unwrap();
            assert!(
                matches!(&refused, ToolError::InvalidInput { pointer, .. } if pointer == "/path"),
                "{refused:?}"
            );
            let (first, second) = tokio::join!(
                a.tool(
                    "menu_link_create",
                    json!({ "menu_name": "footer", "title": "A", "path": path })
                ),
                a.tool(
                    "menu_link_create",
                    json!({ "menu_name": "footer", "title": "B", "path": path })
                )
            );
            assert!(
                first.is_ok() != second.is_ok(),
                "{path}: {first:?} {second:?}"
            );
        }
    });
}

// ---------------------------------------------------------------------------
// The form of a link
// ---------------------------------------------------------------------------

/// The keys of a link only the kernel reads.
const OWN_KEYS: [&str; 3] = ["_path", "_under", "_plugin"];

/// A field a site gave its links is on their form and in the tools, is checked as
/// a field is, and is kept by every other way a link is written.
#[test]
fn a_field_the_site_added_is_on_the_form_of_a_link() {
    run_test(async {
        let a = seed_site("bg15vfield").await;
        a.link_field("badge", "Badge", "text", false).await;
        a.link_field("rank", "Rank", "integer", true).await;
        let page = a.page("About us", "/about", 1).await;
        let owner = a.owner().await;
        let add = format!("{MENUS}/main/add");
        let html = owner.page(&add).await;
        let form = form_in(&html, LINK_FORM).unwrap();
        for name in ["badge", "rank"] {
            assert!(form.contains(&format!("name=\"{name}\"")), "{name}: {form}");
        }
        for name in ["expanded", "description"] {
            assert!(
                !form.contains(&format!("name=\"{name}\"")),
                "nothing draws {name}, so no form asks for it"
            );
        }

        // Each refusal is at its field, and what was typed is kept.
        let at = format!("/item/{page}");
        let answer = owner
            .submit(
                &add,
                LINK_FORM,
                &[
                    ("title", "About"),
                    ("path", &at),
                    ("badge", "New"),
                    ("rank", "first"),
                ],
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK);
        assert!(error_at(&answer.body, "rank").is_some(), "{}", answer.body);
        let form = form_in(&answer.body, LINK_FORM).unwrap();
        for (name, typed) in [("title", "About"), ("path", &at), ("badge", "New")] {
            assert_eq!(
                common::input_value_in(form, name).as_deref(),
                Some(typed),
                "{name} is kept"
            );
        }
        let answer = owner
            .submit(&add, LINK_FORM, &[("title", "About"), ("path", &at)])
            .await;
        assert!(
            error_at(&answer.body, "rank").is_some(),
            "a field that has to be filled in is asked for: {}",
            answer.body
        );
        saved(
            &owner
                .submit(
                    &add,
                    LINK_FORM,
                    &[
                        ("title", "About"),
                        ("path", &at),
                        ("badge", "New"),
                        ("rank", "1"),
                    ],
                )
                .await,
        );
        let id = link_titled(&a, "About").await;
        let made = stored(id).await.fields;
        assert_eq!((&made["badge"], &made["rank"]), (&json!("New"), &json!(1)));

        // The form shows them again, and changes one without the other.
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = owner.page(&edit).await;
        let form = form_in(&html, LINK_FORM).unwrap();
        assert_eq!(
            common::input_value_in(form, "badge").as_deref(),
            Some("New")
        );
        saved(
            &owner
                .submit(
                    &edit,
                    LINK_FORM,
                    &[
                        ("title", "About"),
                        ("path", &at),
                        ("badge", ""),
                        ("rank", "2"),
                    ],
                )
                .await,
        );
        let changed = stored(id).await.fields;
        // An emptied text is stored empty, as an item's is.
        assert_eq!(
            (&changed["badge"], &changed["rank"]),
            (&json!(""), &json!(2))
        );

        // A post that only says what the form of before said leaves them alone.
        a.tool("menu_link_update", json!({ "id": id, "title": "Us" }))
            .await
            .expect("rename it");
        assert_eq!(stored(id).await.fields, changed);

        // The form of the page changes its link and keeps them.
        let item_form = format!("/admin/content/{page}/edit");
        let html = owner.page(&item_form).await;
        let mut fields = hidden(&html, "item_edit_page");
        for (name, value) in [
            ("title", "About us"),
            ("_menu_rendered", "1"),
            ("_menu_link", &id.to_string()),
            ("menu_enabled", "1"),
            ("menu_title", "All about us"),
            ("menu_parent", "main:"),
            ("menu_weight", "5"),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        saved(&owner.post(&item_form, &fields).await);
        let after = stored(id).await;
        assert_eq!(after.title, "All about us");
        assert_eq!(after.fields["rank"], json!(2));
        assert_eq!(after.fields["weight"], json!(5));
    });
}

/// The tools take the fields a site added by name, and only those.
#[test]
fn the_link_tools_take_the_fields_the_site_added() {
    run_test(async {
        let a = seed_site("bg15vtoolfield").await;
        a.link_field("badge", "Badge", "text", false).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "One", "path": "/one", "fields": { "badge": "New" } }),
            )
            .await
            .expect("add a link with a value for the field");
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        assert_eq!(stored(id).await.fields["badge"], json!("New"));
        for fields in [
            json!({ "link": { "uri": "/two" } }),
            json!({ "_path": "/two" }),
            json!({ "_plugin": "blog" }),
            json!({ "nothing": 1 }),
        ] {
            let refused = a
                .tool("menu_link_update", json!({ "id": id, "fields": fields }))
                .await;
            assert!(
                matches!(refused, Err(ToolError::InvalidInput { .. })),
                "{fields}: {refused:?}"
            );
        }
        a.tool(
            "menu_link_update",
            json!({ "id": id, "fields": { "badge": null } }),
        )
        .await
        .expect("take the value away");
        assert_eq!(
            stored(id).await.fields,
            json!({ "link": { "uri": "/one" }, "weight": 0 })
        );
    });
}

/// A field the editor may not see is not on the form, and a save keeps it.
#[test]
fn a_field_the_editor_may_not_see_is_absent_and_kept() {
    run_test(async {
        let a = seed_site("bg15vsecret").await;
        a.link_field("note_inside", "Note inside", "text", false)
            .await;
        let id = a.link("main", "Said", "/said", None).await;
        a.tool(
            "menu_link_update",
            json!({ "id": id, "fields": { "note_inside": "between ourselves" } }),
        )
        .await
        .expect("fill in the field");
        a.limit_link_fields(&["note_inside"]).await;
        let (_, keeper) = a.member("keeper", &["administer site menus"]).await;
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = keeper.page(&edit).await;
        assert!(!html.contains("note_inside"), "{html}");
        assert!(!html.contains("between ourselves"));
        let mut fields = hidden(&html, LINK_FORM);
        fields.extend(revision_of(&html));
        for (name, value) in [
            ("title", "Said again"),
            ("path", "/said"),
            ("note_inside", "mine"),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        saved(&keeper.post(&edit, &fields).await);
        let after = stored(id).await;
        assert_eq!(after.title, "Said again");
        assert_eq!(after.fields["note_inside"], json!("between ourselves"));
    });
}

/// No screen shows a key only the kernel reads, nor what it holds.
#[test]
fn no_screen_shows_the_kernels_own_keys_of_a_link() {
    run_test(async {
        let a = seed_site("bg15vprivate").await;
        a.page("Kept", "/kept", 1).await;
        let id = a.link("main", "Kept", "/kept", None).await;
        let other = a.link("footer", "Other", "/other", None).await;
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('_under', $2::text) WHERE id = $1",
        )
        .bind(id)
        .bind(other.to_string())
        .execute(&app().db)
        .await
        .unwrap();
        app().state.items().invalidate(id);
        let owner = a.owner().await;
        for path in [
            format!("{MENUS}/main"),
            format!("{MENUS}/main/{id}/edit"),
            format!("{MENUS}/main/{id}/delete"),
        ] {
            let html = owner.page(&path).await;
            for key in OWN_KEYS {
                assert!(!html.contains(&format!("\"{key}\"")), "{key} at {path}");
            }
            assert!(!html.contains(&other.to_string()), "{path}");
        }
    });
}

/// Loops are refused at the parent, with what was typed kept, and the form says
/// what hiding a link does.
#[test]
fn a_loop_is_refused_at_the_parent() {
    run_test(async {
        let a = seed_site("bg15vloop").await;
        let chain = a.chain("main", 3).await;
        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{}/edit", chain[0]);
        let below = chain[2].to_string();
        let html = owner.page(&edit).await;
        let form = form_in(&html, LINK_FORM).unwrap();
        assert!(!form.contains(&below), "a link under it is not offered");
        assert!(
            form.contains("A hidden link is not shown, and neither are the links under it."),
            "{form}"
        );
        let answer = owner
            .submit(
                &edit,
                LINK_FORM,
                &[
                    ("title", "Top"),
                    ("path", "/top"),
                    ("parent_id", &below),
                    ("weight", "6"),
                ],
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK);
        let said = error_at(&answer.body, "parent_id").expect("an error at the parent");
        assert!(said.contains("its own ancestor"), "{said}");
        let form = form_in(&answer.body, LINK_FORM).unwrap();
        for (name, typed) in [("title", "Top"), ("path", "/top"), ("weight", "6")] {
            assert_eq!(common::input_value_in(form, name).as_deref(), Some(typed));
        }
    });
}

/// "Add another" on a field with several values answers whoever may change the
/// menus, and nobody else with a form of theirs.
#[test]
fn a_field_with_several_values_takes_another_on_the_form() {
    run_test(async {
        let a = seed_site("bg15vmany").await;
        a.link_field("tone", "Tones", "text", false).await;
        a.many_values("tone").await;
        let id = a.link("main", "Many", "/many", None).await;
        let owner = a.owner().await;
        for path in [
            format!("{MENUS}/main/add"),
            format!("{MENUS}/main/{id}/edit"),
        ] {
            let html = owner.page(&path).await;
            let form = form_in(&html, LINK_FORM).unwrap();
            assert!(form.contains("name=\"tone[0]\""), "{form}");
            let token =
                common::input_value_in(form, "_ajax_token").expect("a token for the script");
            let answer = owner
                .send(
                    Request::post("/system/ajax")
                        .header("content-type", "application/json")
                        .header("X-CSRF-Token", token),
                    json!({
                        "form_build_id": common::form_build_id(&html, LINK_FORM),
                        "trigger": "add_tone",
                        "values": {},
                    })
                    .to_string(),
                )
                .await;
            assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
            assert!(answer.body.contains("tone[1]"), "{path}: {}", answer.body);
        }
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/main/{id}/edit"),
                    LINK_FORM,
                    &[
                        ("title", "Many"),
                        ("path", "/many"),
                        ("tone[0]", "low"),
                        ("tone[1]", "high"),
                    ],
                )
                .await,
        );
        assert_eq!(stored(id).await.fields["tone"], json!(["low", "high"]));
    });
}

/// A field of a link cannot take the name of a control its form has already.
#[test]
fn a_links_field_does_not_take_the_name_of_a_control_of_its_form() {
    run_test(async {
        let a = seed_site("bg15vnames").await;
        for name in ["path", "parent_id", "hidden", "page", "revision", "link"] {
            let refused = tenant_scope::scope(
                scope_of(a.tenant),
                app()
                    .state
                    .content_types()
                    .add_field("menu_link", name, "Mine", "text"),
            )
            .await;
            assert!(refused.is_err(), "{name}");
        }
    });
}

/// The menus' list leads to the fields of links, for whoever may open them.
#[test]
fn the_menus_lead_to_the_fields_of_links() {
    run_test(async {
        let a = seed_site("bg15vfieldlink").await;
        let to = "href=\"/admin/structure/types/menu_link/fields\"";
        let owner = a.owner().await;
        let opens = owner
            .get("/admin/structure/types/menu_link/fields")
            .await
            .status
            == StatusCode::OK;
        assert_eq!(owner.page(MENUS).await.contains(to), opens);
        let (_, keeper) = a.member("keeper", &["administer site menus"]).await;
        assert!(!keeper.page(MENUS).await.contains(to));
        let admin = Browser::sign_in(NETWORK_HOST, &a.network_admin().await).await;
        assert!(admin.page(MENUS).await.contains(to));
    });
}

// ---------------------------------------------------------------------------
// A page chosen by its title
// ---------------------------------------------------------------------------

/// Give a page another address, as its form does.
async fn move_page(a: &Site, page: Uuid, address: &str) {
    tenant_scope::scope(scope_of(a.tenant), async {
        let db = &app().db;
        for old in UrlAlias::find_all_by_source(db, &format!("/item/{page}"))
            .await
            .unwrap()
        {
            let change =
                serde_json::from_value(json!({ "alias": address })).expect("an address change");
            app()
                .state
                .aliases()
                .update(old.id, change)
                .await
                .expect("give the page another address");
        }
    })
    .await;
}

/// The links of the menu `menu` as drawn, without the front page: their addresses.
async fn drawn(a: &Site, menu: &str) -> Vec<String> {
    tenant_scope::scope(
        scope_of(a.tenant),
        trovato_kernel::models::MenuLink::find_by_menu_and_stage(&app().db, menu, LIVE_STAGE_ID),
    )
    .await
    .unwrap()
    .into_iter()
    .map(|link| link.path)
    .filter(|path| path != "/")
    .collect()
}

/// Without a script a page is found with a button, chosen from what was found, and
/// saved. The link then leads to the page at whatever address it has.
#[test]
fn a_page_is_found_chosen_and_followed() {
    run_test(async {
        let a = seed_site("bg15vpick").await;
        let page = a.page("Opening hours", "/hours", 1).await;
        a.page("Opening night", "/night", 1).await;
        a.page("Contact", "/contact", 1).await;
        let owner = a.owner().await;
        let add = format!("{MENUS}/main/add");
        let revisions = "SELECT count(*) FROM item WHERE tenant_id = $1 AND kind = 7";
        let count = || async {
            sqlx::query_scalar::<_, i64>(revisions)
                .bind(a.tenant)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        let before = count().await;

        let html = owner.page(&add).await;
        let form = form_in(&html, LINK_FORM).unwrap();
        let first = form.find("type=\"submit\"").expect("a button");
        assert!(
            form[first..].starts_with("type=\"submit\" name=\"op\""),
            "Enter saves, and does not search"
        );
        let mut fields = hidden(&html, LINK_FORM);
        for (name, value) in [
            ("title", "When we are open"),
            ("leads", "page"),
            ("page", ""),
            ("page_autocomplete", "opening"),
            ("path", "/kept-too"),
            ("weight", "3"),
            ("find_pages", "1"),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        let answer = owner.post(&add, &fields).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(count().await, before, "a search stores nothing");
        let form = form_in(&answer.body, LINK_FORM).unwrap();
        assert!(!form.contains("There is a problem"), "{form}");
        for (name, typed) in [
            ("title", "When we are open"),
            ("page_autocomplete", "opening"),
            ("path", "/kept-too"),
            ("weight", "3"),
        ] {
            assert_eq!(
                common::input_value_in(form, name).as_deref(),
                Some(typed),
                "{name} is kept"
            );
        }
        assert!(
            form.contains("Opening hours (") && form.contains("/hours)"),
            "{form}"
        );
        assert!(form.contains("Opening night ("));
        assert!(!form.contains("Contact ("));
        let choice = format!("name=\"found\" value=\"{page}\"");
        assert!(form.contains(&choice), "{form}");

        let mut fields = hidden(&answer.body, LINK_FORM);
        let page_id = page.to_string();
        for (name, value) in [
            ("title", "When we are open"),
            ("leads", "page"),
            ("page", ""),
            ("page_autocomplete", "opening"),
            ("found", &page_id),
            ("path", "/kept-too"),
            ("weight", "3"),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        saved(&owner.post(&add, &fields).await);
        let id = link_titled(&a, "When we are open").await;
        assert_eq!(
            stored(id).await.fields,
            json!({ "link": { "target_item": page }, "weight": 3 })
        );
        assert_eq!(drawn(&a, "main").await, ["/hours"]);
        move_page(&a, page, "/opening-times").await;
        assert_eq!(
            drawn(&a, "main").await,
            ["/opening-times"],
            "it follows the page"
        );

        // Its form opens on the page, and a save of its text leaves where it leads.
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = owner.page(&edit).await;
        let form = form_in(&html, LINK_FORM).unwrap();
        assert_eq!(
            common::input_value_in(form, "page").as_deref(),
            Some(page_id.as_str())
        );
        assert_eq!(
            common::input_value_in(form, "page_autocomplete").as_deref(),
            Some("Opening hours")
        );
        let mut fields = hidden(&html, LINK_FORM);
        fields.extend(revision_of(&html));
        for (name, value) in [
            ("title", "Open"),
            ("leads", "page"),
            ("page", page_id.as_str()),
            ("page_autocomplete", "Opening hours"),
            ("weight", "3"),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        saved(&owner.post(&edit, &fields).await);
        assert_eq!(
            stored(id).await.fields,
            json!({ "link": { "target_item": page }, "weight": 3 })
        );
    });
}

/// The choice decides which of the two is stored, and a link written by an address
/// follows its page once its editor picks the page.
#[test]
fn the_choice_decides_where_a_link_leads() {
    run_test(async {
        let a = seed_site("bg15vchoice").await;
        let page = a.page("About us", "/about", 1).await;
        let page_id = page.to_string();
        let id = a.link("main", "About", "/about", None).await;
        assert_eq!(stored(id).await.fields["_path"], json!("/about"));
        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = owner.page(&edit).await;
        assert_eq!(
            common::input_value_in(form_in(&html, LINK_FORM).unwrap(), "path").as_deref(),
            Some("/about"),
            "it opens on the path as written"
        );
        let both = |leads: &'static str| {
            let (owner, edit, page_id) = (&owner, &edit, &page_id);
            async move {
                owner
                    .submit(
                        edit,
                        LINK_FORM,
                        &[
                            ("title", "About"),
                            ("leads", leads),
                            ("page", page_id),
                            ("page_autocomplete", "About us"),
                            ("path", "/elsewhere"),
                        ],
                    )
                    .await
            }
        };
        saved(&both("page").await);
        assert_eq!(
            stored(id).await.fields,
            json!({ "link": { "target_item": page }, "weight": 0 })
        );
        saved(&both("path").await);
        assert_eq!(
            stored(id).await.fields["link"],
            json!({ "uri": "/elsewhere" })
        );

        // One link to a page in a menu, however it is written.
        let other = a.link("main", "Again", "/about", None).await;
        let refused = both("page").await;
        assert_eq!(refused.status, StatusCode::OK);
        assert!(
            refused
                .body
                .contains("A link with this path is already in this menu."),
            "{}",
            refused.body
        );
        a.tool("menu_link_delete", json!({ "id": other }))
            .await
            .unwrap();

        // The tools take the one or the other.
        a.tool("menu_link_update", json!({ "id": id, "page": page }))
            .await
            .unwrap();
        assert_eq!(
            stored(id).await.fields["link"],
            json!({ "target_item": page })
        );
        let refused = a
            .tool(
                "menu_link_update",
                json!({ "id": id, "page": page, "path": "/x" }),
            )
            .await;
        assert!(
            matches!(refused, Err(ToolError::InvalidInput { .. })),
            "{refused:?}"
        );
    });
}

/// A page the editor may not view is not found, and its id is refused as the id of no
/// page is. A link that follows one already keeps it.
#[test]
fn a_page_the_editor_may_not_view_is_neither_found_nor_taken() {
    run_test(async {
        let a = seed_site("bg15vunseen").await;
        let secret = a.page("Merger plans", "/merger", 0).await;
        let b = seed_site("bg15vunseenb").await;
        let theirs = b.page("Merger elsewhere", "/theirs", 1).await;
        let (keeper_id, keeper) = a.member("keeper", &["administer site menus"]).await;
        let add = format!("{MENUS}/main/add");
        let found = keeper
            .submit(
                &add,
                LINK_FORM,
                &[
                    ("title", "X"),
                    ("leads", "page"),
                    ("page_autocomplete", "merger"),
                    ("find_pages", "1"),
                ],
            )
            .await;
        assert_eq!(found.status, StatusCode::OK);
        assert!(!found.body.contains("Merger plans"));
        assert!(!found.body.contains("Merger elsewhere"));
        // The same words whether pages were left out or there are none.
        let none = keeper
            .submit(
                &add,
                LINK_FORM,
                &[
                    ("title", "X"),
                    ("leads", "page"),
                    ("page_autocomplete", "nothing"),
                    ("find_pages", "1"),
                ],
            )
            .await;
        for (answer, typed) in [(&found, "merger"), (&none, "nothing")] {
            assert!(
                answer.body.contains(&format!(
                    "Pages found for “{typed}”: 0. Type more of the title if the page you want \
                     is not here."
                )),
                "{}",
                answer.body
            );
        }
        let listed = keeper
            .page(&format!("{MENUS}/main/pages?type=&q=merger&limit=10"))
            .await;
        assert_eq!(listed, "[]");

        let mut answers = Vec::new();
        for id in [secret, theirs, Uuid::now_v7()] {
            let refused = keeper
                .submit(
                    &add,
                    LINK_FORM,
                    &[("title", "X"), ("leads", "page"), ("page", &id.to_string())],
                )
                .await;
            assert_eq!(refused.status, StatusCode::OK);
            assert!(!refused.body.contains("Merger"), "{}", refused.body);
            let at = refused
                .body
                .find("id=\"error-page\"")
                .expect("an error at the page");
            answers.push(refused.body[at..at + 160].to_string());
            let tool = call(
                a.tenant,
                keeper_id,
                "menu_link_create",
                json!({ "menu_name": "main", "title": "X", "page": id }),
            )
            .await;
            assert!(
                matches!(tool, Err(ToolError::InvalidInput { .. })),
                "{tool:?}"
            );
        }
        assert!(
            answers[0].contains("Choose a page from the list."),
            "{}",
            answers[0]
        );
        assert!(
            answers.iter().all(|answer| *answer == answers[0]),
            "{answers:?}"
        );

        // Led there by its address, which anybody may write, it does not follow the
        // page: that would say which page has the address.
        let id = a.link("main", "Soon", "/merger", None).await;
        let choose = json!({ "id": id, "page": secret });
        let refused = call(a.tenant, keeper_id, "menu_link_update", choose.clone()).await;
        assert!(
            matches!(refused, Err(ToolError::InvalidInput { .. })),
            "{refused:?}"
        );
        // Once somebody who may view the page has led it there, it stays.
        a.tool("menu_link_update", choose.clone()).await.unwrap();
        call(a.tenant, keeper_id, "menu_link_update", choose)
            .await
            .expect("the page the link follows already");
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = keeper.page(&edit).await;
        assert!(!html.contains("Merger"), "{html}");
        assert!(
            html.contains("a page you may not see, at /merger"),
            "{html}"
        );
        let mut fields = hidden(&html, LINK_FORM);
        for (name, value) in [
            ("title", "Later"),
            ("leads", "page"),
            ("page", &secret.to_string()),
            ("page_autocomplete", ""),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        saved(&keeper.post(&edit, &fields).await);
        let after = stored(id).await;
        assert_eq!(after.title, "Later");
        assert_eq!(after.fields["link"], json!({ "target_item": secret }));
    });
}

/// Words typed over the title of the page chosen are a search, though nobody pressed
/// the button: the link is not saved to the page of before.
#[test]
fn words_typed_over_a_chosen_page_are_a_search() {
    run_test(async {
        let a = seed_site("bg15vretype").await;
        let page = a.page("About us", "/about", 1).await;
        let next = a.page("Archive", "/archive", 1).await;
        let owner = a.owner().await;
        let add = format!("{MENUS}/main/add");
        let answer = owner
            .submit(
                &add,
                LINK_FORM,
                &[
                    ("title", "X"),
                    ("leads", "page"),
                    ("page", &page.to_string()),
                    ("page_autocomplete", "arch"),
                ],
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK);
        assert!(
            answer.body.contains("Choose a page from the list."),
            "{}",
            answer.body
        );
        assert!(
            answer
                .body
                .contains(&format!("name=\"found\" value=\"{next}\""))
        );
        assert!(!answer.body.contains(&page.to_string()), "{}", answer.body);
    });
}

/// A search offers the first twenty and says how to find another, not how many it left
/// out. The search reads the title index, whatever the size of the site.
#[test]
fn a_search_offers_twenty_and_says_how_to_find_more() {
    run_test(async {
        let a = seed_site("bg15vmanyp").await;
        for n in 1..=23 {
            a.page(&format!("Room {n}"), &format!("/room-{n}"), 1).await;
        }
        let owner = a.owner().await;
        let list = |typed: &'static str| {
            let owner = &owner;
            async move {
                let body = owner
                    .page(&format!(
                        "{MENUS}/main/pages?type=&q={}",
                        urlencoding::encode(typed)
                    ))
                    .await;
                let found: Vec<Value> = serde_json::from_str(&body).expect("a list");
                found
                    .iter()
                    .map(|page| page["title"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            }
        };
        let rooms = list("room").await;
        assert_eq!(rooms.len(), 20);
        assert_eq!(
            rooms[..3],
            ["Room 1", "Room 2", "Room 3"],
            "as people count"
        );
        assert_eq!(
            list("ROOM 2").await,
            ["Room 2", "Room 20", "Room 21", "Room 22", "Room 23"]
        );
        assert_eq!(list("room %").await, Vec::<String>::new());
        assert_eq!(list("room 7").await, ["Room 7"]);
        let answer = owner
            .submit(
                &format!("{MENUS}/main/add"),
                LINK_FORM,
                &[
                    ("leads", "page"),
                    ("page_autocomplete", "room"),
                    ("find_pages", "1"),
                ],
            )
            .await;
        assert_eq!(answer.body.matches("name=\"found\"").count(), 20);
        assert!(
            answer.body.contains(
                "Pages found for “room”: 20. Type more of the title if the page you want is not here."
            ),
            "{}",
            answer.body
        );
        let empty = owner
            .submit(
                &format!("{MENUS}/main/add"),
                LINK_FORM,
                &[("leads", "page"), ("find_pages", "1")],
            )
            .await;
        assert!(empty.body.contains("title first."), "{}", empty.body);
    });
}

/// The list of pages is for those who may change the menus.
#[test]
fn only_who_may_change_the_menus_searches_for_a_links_page() {
    run_test(async {
        let a = seed_site("bg15vsearchers").await;
        let path = format!("{MENUS}/main/pages?type=&q=home");
        let (_, editor) = a.member("editor", &["edit any content"]).await;
        assert_eq!(editor.get(&path).await.status, StatusCode::FORBIDDEN);
        assert_ne!(
            Browser::anonymous(&a.host).get(&path).await.status,
            StatusCode::OK
        );
        let (_, keeper) = a.member("keeper", &["administer site menus"]).await;
        assert_eq!(keeper.get(&path).await.status, StatusCode::OK);
    });
}

// ---------------------------------------------------------------------------
// The page of a menu
// ---------------------------------------------------------------------------

/// The row of the link `id` on its menu's page.
fn row_of(html: &str, id: Uuid) -> &str {
    let at = html
        .find(&format!("id=\"row-{id}\""))
        .unwrap_or_else(|| panic!("no row for {id}: {html}"));
    let start = html[..at].rfind("<tr").expect("a row");
    &html[start..start + html[start..].find("</tr>").expect("the row's end")]
}

/// The page of a menu says where each link leads: by the page's title to who may view
/// the page, and else by the address the menu prints, on Live and on a stage.
#[test]
fn the_page_of_a_menu_says_where_each_link_leads() {
    run_test(async {
        let a = seed_site("bg15vtree").await;
        let shown = a.page("About the museum", "/about", 1).await;
        let draft = a.page("Merger plans", "/merger", 0).await;
        let staged = a.page("Next season", "/next", 1).await;
        let stage = common::create_test_stage(app(), "bg15vtree").await;
        a.to_stage(staged, stage).await;
        let about = a.link("main", "About", "/about", None).await;
        let merger = a.link("main", "Soon", "/merger", Some(about)).await;
        let next = a.link("main", "Later", "/next", None).await;
        let away = a
            .link("main", "Friends", "https://example.org/", None)
            .await;
        a.tool("menu_link_update", json!({ "id": away, "hidden": true }))
            .await
            .unwrap();
        for id in [shown, draft, staged] {
            app().state.items().invalidate(id);
        }

        let (_, keeper) = a.member("keeper", &["administer site menus"]).await;
        let html = keeper.page(&format!("{MENUS}/main")).await;
        let row = row_of(&html, about);
        assert!(
            row.contains("About the museum") && row.contains("/about"),
            "{row}"
        );
        assert!(!row.contains("may not see"), "{row}");
        for (id, title, address) in [
            (merger, "Merger plans", "/merger"),
            (next, "Next season", "/next"),
        ] {
            // Whoever wrote the address knows no more than the address.
            let row = row_of(&html, id);
            assert!(row.contains(address), "{row}");
            assert!(!row.contains("A page you may not see"), "{row}");
            assert!(!html.contains(title), "{title}");
        }
        assert!(
            row_of(&html, merger).contains(">About<"),
            "its parent is named"
        );
        let row = row_of(&html, away);
        assert!(
            row.contains("https://example.org/") && row.contains("Hidden"),
            "{row}"
        );
        assert!(!row.contains("may not see"), "{row}");
        let delete = keeper.page(&format!("{MENUS}/main/{merger}/delete")).await;
        assert!(delete.contains("/merger") && !delete.contains("A page you may not see"));
        assert!(!delete.contains("Merger plans"));

        // A link that follows such a page says that it does, and nothing of the page.
        for (id, title, address) in [
            (merger, "Merger plans", "/merger"),
            (next, "Next season", "/next"),
        ] {
            sqlx::query("UPDATE item SET fields = fields - '_path' WHERE id = $1")
                .bind(id)
                .execute(&app().db)
                .await
                .unwrap();
            app().state.items().invalidate(id);
            for path in [format!("{MENUS}/main"), format!("{MENUS}/main/{id}/delete")] {
                let html = keeper.page(&path).await;
                let said = match path.ends_with("delete") {
                    true => html.as_str(),
                    false => row_of(&html, id),
                };
                assert!(said.contains(address), "{said}");
                assert!(said.contains("A page you may not see"), "{said}");
                assert!(!html.contains(title), "{title}");
            }
        }

        // Its owner may view every page of the site.
        let owner = a.owner().await;
        let html = owner.page(&format!("{MENUS}/main")).await;
        assert!(row_of(&html, merger).contains("Merger plans"), "{html}");
        let delete = owner.page(&format!("{MENUS}/main/{about}/delete")).await;
        assert!(delete.contains("About the museum"), "{delete}");
    });
}

/// A menu's page sends as many statements for a thousand links as for ten, and reads
/// the links by their menu.
#[test]
fn a_menu_of_a_thousand_links_reads_no_more_than_one_of_ten() {
    run_alone(async {
        let a = seed_site("bg15vsize").await;
        a.menu("small").await;
        a.menu("large").await;
        // Three more of a thousand, so that a menu is a part of what its site has: the
        // links of a site that has them all in one are read as well by the site.
        let mut menus = vec![("small", 10), ("large", 1000)];
        for menu in ["second", "third", "fourth"] {
            a.menu(menu).await;
            menus.push((menu, 1000));
        }
        for (menu, links) in menus {
            a.many_links(menu, links).await;
        }
        let owner = a.owner().await;
        let read = async |path: String| fewest(&owner, &path).await.1;
        let link_in = |menu: &'static str, n: i32| async move {
            sqlx::query_scalar::<_, Uuid>("SELECT md5($1 || $2::int)::uuid")
                .bind(menu)
                .bind(n)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        let first = link_in("large", 7).await;
        let small = link_in("small", 7).await;
        for (of_ten, of_a_thousand) in [
            (format!("{MENUS}/small"), format!("{MENUS}/large")),
            (format!("{MENUS}/small/add"), format!("{MENUS}/large/add")),
            (
                format!("{MENUS}/small/{small}/edit"),
                format!("{MENUS}/large/{first}/edit"),
            ),
            (
                format!("{MENUS}/small/{small}/delete"),
                format!("{MENUS}/large/{first}/delete"),
            ),
        ] {
            let (ten, thousand) = (read(of_ten).await, read(of_a_thousand.clone()).await);
            assert!(ten > 0, "statements are counted");
            println!("{of_a_thousand}: {thousand} statements");
            assert_eq!(ten, thousand, "{of_a_thousand}");
        }
        let html = owner.page(&format!("{MENUS}/large")).await;
        assert!(html.contains("Page 1 <code>"), "a page's title: {html}");

        sqlx::query("ANALYZE item")
            .execute(&app().db)
            .await
            .unwrap();
        let mut tx = app().db.begin().await.unwrap();
        sqlx::query("SET LOCAL enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN SELECT id, menu_name, path, title, parent_id, weight, hidden, plugin, \
                    stage_id, created, changed, target_id \
             FROM {} menu_link WHERE menu_name = 'large' AND stage_id = '{LIVE_STAGE_ID}' \
               AND tenant_id = '{}' ORDER BY weight ASC, title ASC, id ASC",
            trovato_kernel::models::menu_link_store::LINK_ROWS,
            a.tenant
        )))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains("idx_item_menu_links"), "{plan}");
    });
}

/// Nobody reads, changes or guesses the links of another site's menu.
#[test]
fn a_links_screens_answer_nothing_about_another_site() {
    run_test(async {
        let a = seed_site("bg15visoa").await;
        let b = seed_site("bg15visob").await;
        b.page("Their page", "/their-page", 1).await;
        let theirs = b.link("main", "Their link", "/their-page", None).await;
        let owner = a.owner().await;
        let html = owner.page(&format!("{MENUS}/main")).await;
        assert!(!html.contains("Their link"));
        for path in [
            format!("{MENUS}/main/{theirs}/edit"),
            format!("{MENUS}/main/{theirs}/delete"),
        ] {
            assert_eq!(
                owner.get(&path).await.status,
                StatusCode::NOT_FOUND,
                "{path}"
            );
            let said = owner.get(&path).await.body;
            assert!(
                !said.contains("Their") && !said.contains("their-page"),
                "{said}"
            );
        }
        for (tool, input) in [
            ("menu_link_update", json!({ "id": theirs, "title": "Mine" })),
            ("menu_link_delete", json!({ "id": theirs })),
            (
                "menu_link_create",
                json!({ "menu_name": "main", "title": "Under", "path": "/x", "parent_id": theirs.to_string() }),
            ),
        ] {
            assert!(a.tool(tool, input).await.is_err(), "{tool}");
        }
        assert_eq!(stored(theirs).await.title, "Their link");
    });
}

// ---------------------------------------------------------------------------
// The menu settings of a page's own form
// ---------------------------------------------------------------------------

/// The fields that ask for a link in `menu` on the form of a page.
fn menu_settings(menu: &str, shown: Option<Uuid>) -> Vec<(String, String)> {
    [
        ("_menu_rendered", "1".to_string()),
        (
            "_menu_link",
            shown.map(|id| id.to_string()).unwrap_or_default(),
        ),
        ("menu_enabled", "1".to_string()),
        ("menu_title", String::new()),
        ("menu_parent", format!("{menu}:")),
        ("menu_weight", "0".to_string()),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect()
}

/// A link made on a page's form leads to the page, at the address it has and at the
/// next one. One written with the page's id before stays as it was written.
#[test]
fn a_link_made_on_a_pages_form_follows_the_page() {
    run_test(async {
        let a = seed_site("bg15vitem").await;
        let page = a.page("About us", "/about", 1).await;
        let owner = a.owner().await;
        let form = format!("/admin/content/{page}/edit");
        let save = async |shown: Option<Uuid>, title: &str| {
            let html = owner.page(&form).await;
            let mut fields = hidden(&html, "item_edit_page");
            fields.push(("title".to_string(), title.to_string()));
            fields.extend(menu_settings("main", shown));
            saved(&owner.post(&form, &fields).await);
        };
        save(None, "About us").await;
        let id = link_titled(&a, "About us").await;
        assert_eq!(
            stored(id).await.fields,
            json!({ "link": { "target_item": page }, "weight": 0 })
        );
        assert_eq!(drawn(&a, "main").await, ["/about"]);
        move_page(&a, page, "/who-we-are").await;
        assert_eq!(drawn(&a, "main").await, ["/who-we-are"]);

        // As the form wrote one before.
        let old = json!({ "link": { "target_item": page }, "_path": format!("/item/{page}"), "weight": 0 });
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(id)
            .bind(&old)
            .execute(&app().db)
            .await
            .unwrap();
        app().state.items().invalidate(id);
        save(Some(id), "Who we are").await;
        let after = stored(id).await;
        assert_eq!(after.title, "Who we are");
        assert_eq!(after.fields, old);
    });
}

/// The form of a page names the links written with its address, which are not its own,
/// and reads them with the links it reads anyway.
#[test]
fn the_form_of_a_page_names_the_links_written_with_its_address() {
    run_alone(async {
        let a = seed_site("bg15vnote").await;
        let page = a.page("About us", "/about", 1).await;
        let other = a.page("Contact", "/contact", 1).await;
        let owner = a.owner().await;
        let form = format!("/admin/content/{page}/edit");
        let read = async || fewest(&owner, &form).await;
        a.link("main", "Other", "/contact", None).await;
        let (html, before) = read().await;
        assert!(!html.contains("This page is also in"), "{html}");
        let id = a.link("main", "About", "/about", None).await;
        let (html, after) = read().await;
        assert!(
            html.contains("This page is also in Main") && html.contains("as a link to /about."),
            "{html}"
        );
        assert!(
            html.contains(&format!("href=\"{MENUS}/main/{id}/edit\"")),
            "{html}"
        );
        let form_html = form_in(&html, "item_edit_page").unwrap();
        assert_eq!(
            common::input_value_in(form_html, "_menu_link")
                .as_deref()
                .unwrap_or_default(),
            "",
            "it is not the form's own"
        );
        assert!(before > 0);
        println!("the form of a page: {before} statements, with the note {after}");
        // The links are read with the others: what is one more is the language its editor
        // reads.
        assert!(
            after <= before + 1,
            "{before} statements, with the note {after}"
        );

        // A save of the page leaves it alone.
        let mut fields = hidden(&html, "item_edit_page");
        fields.push(("title".to_string(), "About us".to_string()));
        fields.push(("_menu_rendered".to_string(), "1".to_string()));
        fields.push(("_menu_link".to_string(), String::new()));
        let kept = stored(id).await;
        saved(&owner.post(&form, &fields).await);
        assert_eq!(stored(id).await.fields, kept.fields);

        // Nobody who may not change the menus reads of it.
        let (_, editor) = a
            .member("editor", &["edit any page content", "edit any content"])
            .await;
        let answer = editor.get(&form).await;
        assert!(!answer.body.contains("This page is also in"));
        let _ = other;
    });
}

// ---------------------------------------------------------------------------
// A form sent back as it was shown
// ---------------------------------------------------------------------------

/// The value of the attribute `name` of the `tag`, as a browser reads it.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag
        .find(&format!(" {name}=\""))
        .or_else(|| tag.find(&format!("\n{name}=\"")))?;
    let value = &tag[at + name.len() + 3..];
    Some(
        value[..value.find('"')?]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&"),
    )
}

/// What a browser sends of the form `form_id` when nobody touches it and its button is
/// pressed: every control as it is drawn.
fn as_drawn(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    let form = form.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut sent = Vec::new();
    let mut rest = form.as_str();
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let end = rest.find('>').expect("a tag ends") + 1;
        let (tag, after) = rest.split_at(end);
        rest = after;
        let Some(name) = attribute(tag, "name").filter(|_| !tag.contains(" disabled")) else {
            continue;
        };
        if tag.starts_with("<input") {
            let kind = attribute(tag, "type").unwrap_or_default();
            let ticked =
                !["checkbox", "radio"].contains(&kind.as_str()) || tag.contains(" checked");
            if ticked && kind != "submit" && kind != "file" {
                sent.push((name, attribute(tag, "value").unwrap_or_default()));
            }
        } else if tag.starts_with("<select") {
            let options = &rest[..rest.find("</select>").expect("the select ends")];
            let chosen = options
                .split("<option")
                .skip(1)
                .find(|option| option[..option.find('>').unwrap()].contains(" selected"))
                .or_else(|| options.split("<option").nth(1));
            if let Some(option) = chosen {
                sent.push((name, attribute(option, "value").unwrap_or_default()));
            }
        } else if tag.starts_with("<textarea") {
            let text = &rest[..rest.find("</textarea>").expect("the box ends")];
            sent.push((name, text.trim().to_string()));
        }
    }
    sent
}

/// What the form sends for `name`.
fn sends<'a>(fields: &'a [(String, String)], name: &str) -> &'a str {
    fields
        .iter()
        .find(|(field, _)| field == name)
        .map_or("", |(_, value)| value)
}

/// `fields` with other values for these controls.
fn with(mut fields: Vec<(String, String)>, values: &[(&str, &str)]) -> Vec<(String, String)> {
    for (name, value) in values {
        fields.retain(|(field, _)| field != name);
        fields.push(((*name).to_string(), (*value).to_string()));
    }
    fields
}

/// `fields` without the control `name`, as an unticked box or an older form sends them.
fn without(mut fields: Vec<(String, String)>, name: &str) -> Vec<(String, String)> {
    fields.retain(|(field, _)| field != name);
    fields
}

/// Put keys in the stored fields of a link, as the upgrade of a link left them.
async fn put_keys(id: Uuid, keys: Value) {
    sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
        .bind(id)
        .bind(keys)
        .execute(&app().db)
        .await
        .expect("give the link its keys");
    app().state.items().invalidate(id);
    trovato_kernel::menu::invalidate_config_menus();
}

// ---------------------------------------------------------------------------
// A parent the form does not offer
// ---------------------------------------------------------------------------

/// What both forms say of a parent they do not offer.
const AS_IT_IS: &str = "As it is now, under a link that is not in this menu";

/// A link in `menu` that nobody is shown, and that it is under another menu's.
async fn under_a_hidden_link(a: &Site, id: Uuid) -> Uuid {
    let above = a.link("elsewhere", "Not for all", "/closed", None).await;
    a.tool("menu_link_update", json!({ "id": above, "hidden": true }))
        .await
        .expect("hide the link above");
    put_keys(id, json!({ "_under": above })).await;
    above
}

/// A link under a hidden link of another menu is hidden with it. A save of its text on
/// its own form leaves it there, and tells nobody the id of the link above.
#[test]
fn a_link_stays_under_a_link_of_another_menu_when_its_text_is_saved() {
    run_test(async {
        let a = seed_site("bg15vunder").await;
        a.menu("elsewhere").await;
        a.link("main", "For everybody", "/open", None).await;
        let id = a.link("main", "Kept back", "/kept-back", None).await;
        let above = under_a_hidden_link(&a, id).await;
        let visitor = Browser::anonymous(&a.host);
        let front = visitor.page("/").await;
        assert!(front.contains("For everybody"), "{front}");
        assert!(!front.contains("Kept back"));

        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = owner.page(&edit).await;
        assert!(html.contains(AS_IT_IS), "{html}");
        assert!(!html.contains(&above.to_string()), "{html}");
        let before = stored(id).await;
        let shown = as_drawn(&html, LINK_FORM);

        // A refused save shows the choice as it was made.
        let refused = owner
            .post(&edit, &with(shown.clone(), &[("title", "")]))
            .await;
        assert_eq!(refused.status, StatusCode::OK);
        assert!(!refused.body.contains(&above.to_string()));
        assert_eq!(
            sends(&as_drawn(&refused.body, LINK_FORM), "parent_id"),
            sends(&shown, "parent_id")
        );

        let again = as_drawn(&refused.body, LINK_FORM);
        let renamed = with(again, &[("title", "Kept back still")]);
        saved(&owner.post(&edit, &renamed).await);
        let after = stored(id).await;
        assert_eq!(after.title, "Kept back still");
        assert_eq!(after.fields, before.fields);
        let front = visitor.page("/").await;
        assert!(!front.contains("Kept back"), "{front}");

        // The empty choice is the top of the menu, for an older form too.
        saved(
            &owner
                .submit(
                    &edit,
                    LINK_FORM,
                    &[
                        ("title", "Kept back no more"),
                        ("path", "/kept-back"),
                        ("parent_id", ""),
                    ],
                )
                .await,
        );
        assert_eq!(stored(id).await.fields.get("_under"), None);
        assert!(visitor.page("/").await.contains("Kept back no more"));
        assert!(!owner.page(&edit).await.contains(AS_IT_IS));
    });
}

/// The form of a page keeps its link under a link of another menu too, when the title
/// of the link is all that changes.
#[test]
fn a_pages_form_keeps_its_link_under_a_link_of_another_menu() {
    run_test(async {
        let a = seed_site("bg15vunderi").await;
        a.menu("elsewhere").await;
        a.link("main", "For everybody", "/open", None).await;
        let page = a.page("Accounts", "/accounts", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "Kept back", "page": page }),
            )
            .await
            .expect("make the page's link");
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        let above = under_a_hidden_link(&a, id).await;
        let visitor = Browser::anonymous(&a.host);
        assert!(!visitor.page("/").await.contains("Kept back"));

        let owner = a.owner().await;
        let form = format!("/admin/content/{page}/edit");
        let html = owner.page(&form).await;
        assert!(html.contains(AS_IT_IS), "{html}");
        assert!(!html.contains(&above.to_string()), "{html}");
        let before = stored(id).await;
        let shown = as_drawn(&html, "item_edit_page");
        saved(
            &owner
                .post(&form, &with(shown, &[("menu_title", "Kept back still")]))
                .await,
        );
        let after = stored(id).await;
        assert_eq!(after.title, "Kept back still");
        assert_eq!(after.fields, before.fields);
        let front = visitor.page("/").await;
        assert!(front.contains("For everybody"));
        assert!(!front.contains("Kept back"), "{front}");

        // An empty parent is the top of the menu, for an older form too.
        let html = owner.page(&form).await;
        let mut fields = hidden(&html, "item_edit_page");
        fields.push(("title".to_string(), "Accounts".to_string()));
        fields.extend(menu_settings("main", Some(id)));
        saved(&owner.post(&form, &fields).await);
        assert_eq!(stored(id).await.fields.get("_under"), None);
        assert!(!owner.page(&form).await.contains(AS_IT_IS));
    });
}

/// The form of a link on a stage offers the links of that stage and of Live to hang it
/// under, and selects the one it is under.
#[test]
fn a_staged_links_form_offers_the_parents_of_its_stage_and_of_live() {
    run_test(async {
        let a = seed_site("bg15vsparent").await;
        let stage = common::create_test_stage(app(), "bg15vsparent").await;
        let other = common::create_test_stage(app(), "bg15vsother").await;
        let live = a.link("main", "On Live", "/on-live", None).await;
        let above = a.link("main", "Above on stage", "/above", None).await;
        let id = a
            .link("main", "Below on stage", "/below", Some(above))
            .await;
        let apart = a.link("main", "On another stage", "/apart", None).await;
        for (id, stage) in [(id, stage), (above, stage), (apart, other)] {
            a.to_stage(id, stage).await;
        }
        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{id}/edit");
        let html = owner.page(&edit).await;
        for offered in [live, above] {
            assert!(html.contains(&format!("value=\"{offered}\"")), "{html}");
        }
        assert!(!html.contains(&apart.to_string()), "{html}");
        assert!(!html.contains(AS_IT_IS));
        let shown = as_drawn(&html, LINK_FORM);
        assert_eq!(sends(&shown, "parent_id"), above.to_string());
        saved(
            &owner
                .post(&edit, &with(shown, &[("title", "Renamed")]))
                .await,
        );
        assert_eq!(stored(id).await.fields["parent"], json!(above));
        // A link on Live is offered none of a stage.
        let html = owner.page(&format!("{MENUS}/main/{live}/edit")).await;
        assert!(!html.contains(&above.to_string()));
    });
}

// ---------------------------------------------------------------------------
// An address nobody changed, and one that was asked for
// ---------------------------------------------------------------------------

/// A form left open while the page of its link gets another address leaves the link
/// where it leads, and so does a tool that says the address it knew.
#[test]
fn an_address_that_went_meanwhile_is_no_new_address() {
    run_test(async {
        let a = seed_site("bg15vmoved").await;
        let page = a.page("About us", "/about", 1).await;
        let id = a.link("main", "About", "/about", None).await;
        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{id}/edit");
        let leads = json!({ "target_item": page });

        // Drawn as it was written, which the stored link still says.
        let open = as_drawn(&owner.page(&edit).await, LINK_FORM);
        assert_eq!(sends(&open, "path"), "/about");
        move_page(&a, page, "/who-we-are").await;
        saved(&owner.post(&edit, &with(open, &[("title", "Who")])).await);
        let after = stored(id).await;
        assert_eq!(
            (after.title.as_str(), &after.fields["link"]),
            ("Who", &leads)
        );
        assert_eq!(after.fields["_path"], json!("/about"));
        assert_eq!(drawn(&a, "main").await, ["/who-we-are"]);

        // Drawn with the page's next address, which is stored nowhere.
        let open = as_drawn(&owner.page(&edit).await, LINK_FORM);
        assert_eq!(sends(&open, "path"), "/who-we-are");
        move_page(&a, page, "/people").await;
        saved(&owner.post(&edit, &with(open, &[("title", "People")])).await);
        let after = stored(id).await;
        assert_eq!(
            (after.title.as_str(), &after.fields["link"]),
            ("People", &leads)
        );
        assert_eq!(drawn(&a, "main").await, ["/people"]);

        // The tool, with the address it was written with and with the one it has.
        for path in ["/about", "/people"] {
            a.tool("menu_link_update", json!({ "id": id, "path": path }))
                .await
                .expect("say what is so");
            assert_eq!(stored(id).await.fields["link"], leads, "{path}");
            assert_eq!(drawn(&a, "main").await, ["/people"]);
        }

        // An address somebody typed is one, though it leads nowhere.
        let open = as_drawn(&owner.page(&edit).await, LINK_FORM);
        saved(
            &owner
                .post(&edit, &with(open, &[("path", "/nowhere")]))
                .await,
        );
        assert_eq!(
            stored(id).await.fields["link"],
            json!({ "uri": "/nowhere" })
        );
    });
}

/// "A path or web address" with the address the page has now is stored as written, when
/// the form says so. An address that is only said again changes nothing.
#[test]
fn the_choice_of_an_address_is_stored_though_the_link_has_it() {
    run_test(async {
        let a = seed_site("bg15vaswritten").await;
        let page = a.page("About us", "/about", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "About", "page": page }),
            )
            .await
            .expect("a link that follows its page");
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        let follows = json!({ "link": { "target_item": page }, "weight": 0 });
        let owner = a.owner().await;
        let edit = format!("{MENUS}/main/{id}/edit");

        // An older form, and a tool that echoes what it read.
        saved(
            &owner
                .submit(&edit, LINK_FORM, &[("title", "About"), ("path", "/about")])
                .await,
        );
        assert_eq!(stored(id).await.fields, follows);
        a.tool("menu_link_update", json!({ "id": id, "path": "/about" }))
            .await
            .unwrap();
        assert_eq!(stored(id).await.fields, follows);

        let open = as_drawn(&owner.page(&edit).await, LINK_FORM);
        saved(
            &owner
                .post(&edit, &with(open, &[("leads", "path"), ("path", "/about")]))
                .await,
        );
        assert_eq!(stored(id).await.fields["_path"], json!("/about"));
        let next = a.page("About them", "/about-them", 1).await;
        move_page(&a, page, "/gone-elsewhere").await;
        move_page(&a, next, "/about").await;
        assert_eq!(
            stored(id).await.fields["link"],
            json!({ "target_item": next }),
            "it leads where the address does"
        );

        // The tool, when it says so.
        a.tool("menu_link_update", json!({ "id": id, "page": next }))
            .await
            .unwrap();
        assert_eq!(stored(id).await.fields.get("_path"), None);
        a.tool(
            "menu_link_update",
            json!({ "id": id, "path": "/about", "as_written": true }),
        )
        .await
        .unwrap();
        assert_eq!(stored(id).await.fields["_path"], json!("/about"));

        // Nobody else in the menu may have it.
        a.link("main", "Taken", "/taken", None).await;
        let refused = a
            .tool(
                "menu_link_update",
                json!({ "id": id, "path": "/taken", "as_written": true }),
            )
            .await;
        assert!(
            matches!(refused, Err(ToolError::InvalidInput { .. })),
            "{refused:?}"
        );
    });
}

// ---------------------------------------------------------------------------
// A link changed while the form of its page was open
// ---------------------------------------------------------------------------

/// The number of links of the site, without the front page's.
async fn links_of(a: &Site) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM item WHERE tenant_id = $1 AND kind = 7 \
         AND fields->'link'->>'uri' IS DISTINCT FROM '/'",
    )
    .bind(a.tenant)
    .fetch_one(&app().db)
    .await
    .unwrap()
}

/// The form of a page leaves a link that somebody else changed as it is now. When its
/// editor changed the menu settings too, nothing of them is written and the form says so,
/// and no save makes a second link.
#[test]
fn a_pages_form_does_not_undo_a_newer_change_of_its_link() {
    const NOTICE: &str = "it was changed elsewhere while the form was open";
    run_test(async {
        let a = seed_site("bg15vnewer").await;
        a.menu("side").await;
        let page = a.page("About us", "/about", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "About", "page": page }),
            )
            .await
            .unwrap();
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        let owner = a.owner().await;
        let form = format!("/admin/content/{page}/edit");
        // A form is good for one save, so each is opened by itself.
        let open = async || as_drawn(&owner.page(&form).await, "item_edit_page");
        let send = async |fields: Vec<(String, String)>| {
            saved(&owner.post(&form, &fields).await);
            owner.page(&form).await.contains(NOTICE)
        };
        let rename = async |title: &str| {
            a.tool("menu_link_update", json!({ "id": id, "title": title }))
                .await
                .expect("somebody else changes the link");
        };

        // Nobody touched the menu settings.
        let shown = open().await;
        rename("About the house").await;
        assert!(!send(with(shown, &[("title", "About us all")])).await);
        assert_eq!(stored(id).await.title, "About the house");

        // Somebody did, or took the link away.
        let (shown, unticked) = (open().await, open().await);
        rename("About the garden").await;
        let now = stored(id).await;
        assert!(send(with(shown, &[("menu_weight", "7")])).await);
        assert!(send(without(unticked, "menu_enabled")).await);
        let after = stored(id).await;
        assert_eq!(after.title, "About the garden");
        assert_eq!(after.current_revision_id, now.current_revision_id);

        // A refused form keeps what it was opened on.
        let shown = with(open().await, &[("menu_weight", "8")]);
        rename("About the pond").await;
        let refused = owner.post(&form, &with(shown, &[("title", "")])).await;
        assert_eq!(refused.status, StatusCode::OK);
        let again = with(
            as_drawn(&refused.body, "item_edit_page"),
            &[("title", "About us")],
        );
        assert_eq!(sends(&again, "menu_weight"), "8");
        assert!(send(again).await);
        assert_eq!(stored(id).await.fields["weight"], json!(0));

        // The link went to another menu, which is no revision of it.
        let (untouched, shown) = (open().await, open().await);
        tenant_scope::scope(
            scope_of(a.tenant),
            app().state.menu_links().move_to_menu(&[id], "side"),
        )
        .await
        .expect("move the link");
        assert!(!send(untouched).await);
        assert!(send(with(shown, &[("menu_weight", "7")])).await);
        let menu = |id: Uuid| async move {
            sqlx::query_scalar::<_, String>("SELECT menu_name FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        assert_eq!(menu(id).await, "side");
        assert_eq!(stored(id).await.fields["weight"], json!(0));

        // The link leads elsewhere by now.
        let (untouched, shown) = (open().await, open().await);
        a.tool(
            "menu_link_update",
            json!({ "id": id, "path": "/elsewhere" }),
        )
        .await
        .unwrap();
        assert!(!send(untouched).await);
        assert!(send(with(shown, &[("menu_weight", "7")])).await);
        assert_eq!(links_of(&a).await, 1, "and there is no second one");
        a.tool("menu_link_update", json!({ "id": id, "page": page }))
            .await
            .unwrap();

        // The link is gone.
        let (untouched, shown, older) = (open().await, open().await, open().await);
        a.tool("menu_link_delete", json!({ "id": id }))
            .await
            .unwrap();
        assert!(!send(untouched).await);
        assert!(send(with(shown, &[("menu_weight", "7")])).await);
        assert_eq!(links_of(&a).await, 0);
        // An older form, which says only which link it showed.
        let older = without(older, "_menu_was");
        assert!(send(older).await);
        assert_eq!(links_of(&a).await, 0);

        // A link was made while the form showed none.
        let (untouched, shown) = (open().await, open().await);
        assert_eq!(sends(&shown, "menu_enabled"), "");
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "Made meanwhile", "page": page }),
            )
            .await
            .unwrap();
        let made: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        assert!(!send(untouched).await);
        assert!(
            send(with(
                shown,
                &[("menu_enabled", "1"), ("menu_title", "Mine")]
            ))
            .await
        );
        assert_eq!(links_of(&a).await, 1);
        assert_eq!(stored(made).await.title, "Made meanwhile");

        // Nor does the form take a link for changed that was written with the page's id
        // before the page was there, and names no page.
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(made)
            .bind(json!({ "link": { "uri": format!("/item/{page}") }, "weight": 0 }))
            .execute(&app().db)
            .await
            .expect("a link from before its page");
        let shown = open().await;
        assert!(!send(with(shown, &[("menu_weight", "6")])).await);
        assert_eq!(stored(made).await.fields["weight"], json!(6));

        // With nothing in between, the form changes the link.
        let shown = open().await;
        assert!(!send(with(shown, &[("menu_weight", "7")])).await);
        assert_eq!(stored(made).await.fields["weight"], json!(7));
        let shown = open().await;
        assert!(!send(without(shown, "menu_enabled")).await);
        assert_eq!(links_of(&a).await, 0);
    });
}

/// Nor one made between the form's last look at the link and its write: that is judged
/// once the menu is held.
#[test]
fn a_pages_form_does_not_undo_a_change_made_while_it_waits_for_the_menu() {
    const NOTICE: &str = "it was changed elsewhere while the form was open";
    run_test(async {
        let a = seed_site("bg15vwaits").await;
        a.menu("aside").await;
        let page = a.page("About us", "/about", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "About", "page": page }),
            )
            .await
            .unwrap();
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        let first = stored(id).await.current_revision_id;
        // One under it in a third menu, the first by name: a move holds all three in the
        // order of their names, and so none while it waits for this one.
        let far = a.link("aside", "Far", "/far", None).await;
        sqlx::query("UPDATE item SET fields = fields || jsonb_build_object('_under', $2::text) WHERE id = $1")
            .bind(far)
            .bind(id.to_string())
            .execute(&app().db)
            .await
            .expect("hang it under a link of another menu");
        let owner = a.owner().await;
        let form = format!("/admin/content/{page}/edit");
        for touched in ["weight", "menu", "gone"] {
            a.tool(
                "menu_link_update",
                json!({ "id": id, "title": format!("Before {touched}") }),
            )
            .await
            .unwrap();
            let shown = as_drawn(&owner.page(&form).await, "item_edit_page");
            let sent = match touched {
                "weight" => with(shown, &[("menu_weight", "7")]),
                "menu" => with(shown, &[("menu_parent", "footer:")]),
                _ => without(shown, "menu_enabled"),
            };

            let held = if touched == "menu" { "aside" } else { "main" };
            let mut other = app().db.begin().await.unwrap();
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *other)
                .await
                .unwrap();
            sqlx::query("SELECT 1 FROM menu WHERE name = $2 AND tenant_id = $1 FOR UPDATE")
                .bind(a.tenant)
                .bind(held)
                .fetch_one(&mut *other)
                .await
                .expect("hold the menu");
            let change = async {
                let mut waits = false;
                for _ in 0..500 {
                    waits = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                         WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
                    )
                    .bind(pid)
                    .fetch_one(&app().db)
                    .await
                    .unwrap();
                    if waits {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                if touched == "menu" {
                    sqlx::query(
                        "SELECT 1 FROM menu WHERE name = 'main' AND tenant_id = $1 \
                         FOR UPDATE NOWAIT",
                    )
                    .bind(a.tenant)
                    .fetch_one(&app().db)
                    .await
                    .expect("the save holds no menu while it waits for one before it");
                }
                sqlx::query(
                    "UPDATE item SET title = 'Theirs', current_revision_id = $2 WHERE id = $1",
                )
                .bind(id)
                .bind(first)
                .execute(&mut *other)
                .await
                .expect("somebody else changes the link");
                other.commit().await.unwrap();
                waits
            };
            let (answer, waits) = tokio::join!(owner.post(&form, &sent), change);
            assert!(waits, "{touched}: the save waits for the menu");
            saved(&answer);
            assert!(owner.page(&form).await.contains(NOTICE), "{touched}");
            let after = stored(id).await;
            assert_eq!(after.title, "Theirs", "{touched}");
            assert_eq!(after.fields["weight"], json!(0), "{touched}");
            let menu: String = sqlx::query_scalar("SELECT menu_name FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app().db)
                .await
                .unwrap();
            assert_eq!(menu, "main", "{touched}");
        }
    });
}

// ---------------------------------------------------------------------------
// Fields nobody is asked for
// ---------------------------------------------------------------------------

/// Give the field `from` of the site's links the name `to`, which only a field from
/// before the forms were made may have.
async fn rename_field(a: &Site, from: &str, to: &str) {
    let changed = sqlx::query(
        "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields}', \
             (SELECT jsonb_agg(CASE WHEN f->>'field_name' = $2 \
                 THEN jsonb_set(f, '{field_name}', to_jsonb($3::text)) ELSE f END) \
              FROM jsonb_array_elements(settings->'fields') f)) \
         WHERE type = 'menu_link' AND tenant_id = $1",
    )
    .bind(a.tenant)
    .bind(from)
    .bind(to)
    .execute(&app().db)
    .await
    .expect("rename the field")
    .rows_affected();
    assert_eq!(changed, 1, "the site has a type of its own");
    app()
        .state
        .content_types()
        .reload_site(a.tenant)
        .await
        .expect("read the types again");
}

/// A field that has the name of a control of the form, from before there was one, is on
/// no form. The tools set it, and no save of a link asks for it, though it is required.
/// The same for a field the writer may not change.
#[test]
fn a_required_field_nobody_is_shown_is_not_asked_for() {
    run_test(async {
        let a = seed_site("bg15vreserved").await;
        a.link_field("mark", "Mark", "text", true).await;
        rename_field(&a, "mark", "found").await;
        a.link_field("name", "Long title", "text", true).await;
        rename_field(&a, "name", "title").await;
        let owner = a.owner().await;
        let add = format!("{MENUS}/main/add");
        saved(
            &owner
                .submit(&add, LINK_FORM, &[("title", "One"), ("path", "/one")])
                .await,
        );
        let id = link_titled(&a, "One").await;
        assert_eq!(stored(id).await.fields.get("found"), None);
        assert_eq!(stored(id).await.fields.get("title"), None);
        a.tool(
            "menu_link_update",
            json!({ "id": id, "fields": { "found": "by a tool" } }),
        )
        .await
        .expect("the tools reach every field of the site");
        assert_eq!(stored(id).await.fields["found"], json!("by a tool"));
        for kernels in [
            "link",
            "weight",
            "parent",
            "expanded",
            "description",
            "_path",
        ] {
            let refused = a
                .tool(
                    "menu_link_update",
                    json!({ "id": id, "fields": { kernels: "x" } }),
                )
                .await;
            assert!(
                matches!(refused, Err(ToolError::InvalidInput { .. })),
                "{kernels}: {refused:?}"
            );
        }

        a.link_field("rank", "Rank", "integer", true).await;
        let refused = owner
            .submit(&add, LINK_FORM, &[("title", "Two"), ("path", "/two")])
            .await;
        assert!(
            error_at(&refused.body, "rank").is_some(),
            "a field that is shown is asked for: {}",
            refused.body
        );
        assert!(!refused.body.contains("Mark is required"));

        a.limit_link_fields(&["rank"]).await;
        let (keeper_id, keeper) = a.member("keeper", &["administer site menus"]).await;
        assert!(!keeper.page(&add).await.contains("name=\"rank\""));
        saved(
            &keeper
                .submit(&add, LINK_FORM, &[("title", "Two"), ("path", "/two")])
                .await,
        );
        call(
            a.tenant,
            keeper_id,
            "menu_link_create",
            json!({ "menu_name": "main", "title": "Three", "path": "/three" }),
        )
        .await
        .expect("nor by the tool");
    });
}

// ---------------------------------------------------------------------------
// Links in config files
// ---------------------------------------------------------------------------

type Files = std::collections::BTreeMap<String, String>;

/// The files of the site's export whose name begins with one of `kinds`.
async fn exported(a: &Site, kinds: &[&str]) -> Files {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    tenant_scope::scope(
        scope_of(a.tenant),
        config_yaml::export_config(&storage, &app().db, dir.path(), false),
    )
    .await
    .expect("export the site");
    std::fs::read_dir(dir.path())
        .expect("read the set")
        .map(|entry| entry.expect("a file").path())
        .filter(|path| path.is_file())
        .map(|path| {
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&path).expect("a file"),
            )
        })
        .filter(|(name, _)| kinds.iter().any(|kind| name.starts_with(kind)))
        .collect()
}

/// Import `files` into the site, all or none.
async fn import(a: &Site, files: &Files) -> config_yaml::ConfigOpResult {
    try_import(a, files)
        .await
        .unwrap_or_else(|e| panic!("import {files:?}: {e:#}"))
}

/// [`import`], or why the files are refused.
async fn try_import(a: &Site, files: &Files) -> anyhow::Result<config_yaml::ConfigOpResult> {
    let storage = DirectConfigStorage::new(app().db.clone());
    let dir = tempfile::tempdir().expect("a directory");
    for (name, content) in files {
        std::fs::write(dir.path().join(name), content).expect("write a file");
    }
    tenant_scope::scope(
        scope_of(a.tenant),
        config_yaml::import_config(&storage, &app().db, dir.path(), false),
    )
    .await
}

/// A link that follows its page is written to its file so. The file of a set taken
/// before the page got another address leads the link nowhere else, and is no change.
#[test]
fn an_export_says_that_a_link_follows_its_page() {
    run_test(async {
        let a = seed_site("bg15vexport").await;
        let page = a.page("About us", "/about", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "About", "page": page }),
            )
            .await
            .unwrap();
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        let other = a.page("Contact", "/contact", 1).await;
        let written = a.link("main", "Contact", "/contact", None).await;
        let by_id = a
            .link("footer", "By id", &format!("/item/{other}"), None)
            .await;
        let away = a.link("main", "Away", "https://example.org/", None).await;

        let files = exported(&a, &["menu_link."]).await;
        let file = |id: Uuid| files[&format!("menu_link.{id}.yml")].clone();
        assert!(
            file(id).contains(&format!("path: /item/{page}\n")),
            "{}",
            file(id)
        );
        assert!(file(id).contains("follows_page: true\n"), "{}", file(id));
        for (id, path) in [
            (written, "/contact".to_string()),
            (by_id, format!("/item/{other}")),
            (away, "https://example.org/".to_string()),
        ] {
            assert!(
                file(id).contains(&format!("path: {path}\n")),
                "{}",
                file(id)
            );
            assert!(!file(id).contains("follows_page"), "{}", file(id));
        }

        // What the release before reads: the names it knew, and no other.
        #[derive(serde::Deserialize)]
        struct Before {
            path: String,
            title: String,
        }
        let before: Before = serde_yml::from_str(&file(id)).expect("the older release reads it");
        assert_eq!(
            (before.path, before.title.as_str()),
            (format!("/item/{page}"), "About")
        );

        let was = stored(id).await;
        let revisions = async || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_revision WHERE item_id = $1")
                .bind(id)
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        let counted = revisions().await;
        move_page(&a, page, "/who-we-are").await;
        import(&a, &files).await;
        let after = stored(id).await;
        assert_eq!(after.fields, was.fields);
        assert_eq!(after.current_revision_id, was.current_revision_id);
        assert_eq!(revisions().await, counted, "it is no change");
        assert!(drawn(&a, "main").await.contains(&"/who-we-are".to_string()));

        // A link led elsewhere follows its page again.
        a.tool("menu_link_update", json!({ "id": id, "path": "/moved" }))
            .await
            .unwrap();
        import(&a, &files).await;
        assert_eq!(
            stored(id).await.fields,
            was.fields,
            "the file is what is so"
        );

        // Another link of the menu has the address by now.
        a.tool("menu_link_update", json!({ "id": id, "path": "/moved" }))
            .await
            .unwrap();
        a.link("main", "In the way", "/who-we-are", None).await;
        let was = stored(id).await;
        let refused = try_import(&a, &files)
            .await
            .expect_err("its address is taken");
        let refused = format!("{refused:#}");
        assert!(refused.contains("already in this menu"), "{refused}");
        assert_eq!(stored(id).await.fields, was.fields);
    });
}

/// A set taken to another site brings the link and its page, and the link follows the
/// page there. A set without the page, and one from before, are read as they were.
#[test]
fn a_link_that_follows_its_page_does_so_on_another_site() {
    run_test(async {
        let a = seed_site("bg15vexfrom").await;
        let b = seed_site("bg15vexto").await;
        let page = a.page("About us", "/about", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "footer", "title": "Of a page", "page": page }),
            )
            .await
            .unwrap();
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        let name = format!("menu_link.{id}.yml");
        let mut files = exported(&a, &["item.", "url_alias.", "menu_link."]).await;
        files.retain(|file, _| {
            file == &name || file.starts_with("url_alias.") || file == &format!("item.{page}.yml")
        });
        assert_eq!(files.len(), 3, "{:?}", files.keys());
        import(&b, &files).await;
        let copy = link_titled(&b, "Of a page").await;
        let theirs: Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE tenant_id = $1 AND kind = 0 AND title = 'About us'",
        )
        .bind(b.tenant)
        .fetch_one(&app().db)
        .await
        .expect("the page came along");
        assert_ne!(theirs, page);
        assert_eq!(
            stored(copy).await.fields,
            json!({ "link": { "target_item": theirs }, "weight": 0 })
        );
        assert_eq!(drawn(&b, "footer").await, ["/about"]);
        move_page(&b, theirs, "/ours").await;
        assert_eq!(drawn(&b, "footer").await, ["/ours"]);

        // The file alone, of a page that is nowhere, with the key and without it.
        let nobody = Uuid::now_v7();
        let mut said = Vec::new();
        for with_key in [true, false] {
            let id = Uuid::now_v7();
            let mut file = files[&name]
                .replace(&made["id"].as_str().unwrap().to_string(), &id.to_string())
                .replace(&page.to_string(), &nobody.to_string());
            if !with_key {
                file = file.replace("follows_page: true\n", "");
                // One of a menu has the address.
                file = file.replace("menu_name: footer", "menu_name: legal");
            }
            import(&b, &Files::from([(format!("menu_link.{id}.yml"), file)])).await;
            said.push(stored(id).await.fields);
        }
        assert_eq!(said[0], said[1]);
        assert_eq!(said[0]["link"], json!({ "uri": format!("/item/{nobody}") }));

        // A file from before, of a page that is there.
        let id = Uuid::now_v7();
        let old = files[&name]
            .replace(made["id"].as_str().unwrap(), &id.to_string())
            .replace(&page.to_string(), &theirs.to_string())
            .replace("follows_page: true\n", "")
            .replace("menu_name: footer", "menu_name: utility");
        import(&b, &Files::from([(format!("menu_link.{id}.yml"), old)])).await;
        let fields = stored(id).await.fields;
        assert_eq!(fields["link"], json!({ "target_item": theirs }));
        assert_eq!(fields["_path"], json!(format!("/item/{theirs}")));
    });
}

// ---------------------------------------------------------------------------
// Who deletes a link, and what becomes of the links under it
// ---------------------------------------------------------------------------

/// Make `stage` the stage the browser works in, as the stage switcher does.
async fn work_in(browser: &Browser, stage: Uuid) {
    let html = browser.page(MENUS).await;
    let meta = &html[html.find("name=\"csrf-token\"").expect("a token")..];
    let token = meta.split('"').nth(3).unwrap().to_string();
    let answer = browser
        .send(
            Request::post("/admin/stage/switch")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", token),
            json!({ "stage_id": stage.to_string() }).to_string(),
        )
        .await;
    assert!(
        answer.status.is_success(),
        "{}: {}",
        answer.status,
        answer.body
    );
}

/// Whoever may change the menus deletes a link, from its screen and with the tool, on
/// Live and on a stage, on a site and on the network, and nobody else does. The links
/// under it go under the one it was under, not to the top.
#[test]
fn a_link_is_deleted_by_who_may_change_the_menus_and_its_links_move_up() {
    const FORM: &str = "menu_link_delete_form";
    run_test(async {
        let a = seed_site("bg15vdelete").await;
        let stage = common::create_test_stage(app(), "bg15vdelete").await;
        let (keeper, at_keepers) = a.member("keeper", &["administer site menus"]).await;
        let (editor, at_editors) = a
            .member("editor", &["delete any content", "delete any menu_link"])
            .await;
        let admin = a.network_admin().await;
        let at_admins = Browser::sign_in(NETWORK_HOST, &admin).await;
        let in_a_stage = Browser::sign_in(NETWORK_HOST, &admin).await;
        work_in(&in_a_stage, stage).await;
        let admin = common::user_id_of(app(), &admin).await;
        let at_owners = a.owner().await;
        let network = DEFAULT_TENANT_ID;
        // Who deletes it, and at which browser; with the tool when at none.
        let ways = [
            ("the owner", a.tenant, a.owner, Some(&at_owners)),
            ("the owner's tool", a.tenant, a.owner, None),
            ("the menus' keeper", a.tenant, keeper, Some(&at_keepers)),
            ("the keeper's tool", a.tenant, keeper, None),
            ("an administrator", network, admin, Some(&at_admins)),
            ("one working in a stage", network, admin, Some(&in_a_stage)),
            ("an administrator's tool", network, admin, None),
        ];
        for (who, tenant, user, browser) in ways {
            let make = async |title: &str, parent: Option<Uuid>| -> Uuid {
                let made = call(
                    tenant,
                    user,
                    "menu_link_create",
                    json!({
                        "menu_name": "main",
                        "title": title,
                        "path": format!("/{}-{}", title.to_lowercase(), Uuid::now_v7()),
                        "parent_id": parent.map(|id| id.to_string()),
                    }),
                )
                .await
                .expect("make a link");
                serde_json::from_value(made["id"].clone()).unwrap()
            };
            let top = make("Top", None).await;
            // The stage of the link, and that of the one under it.
            for (on, below_on) in [
                (LIVE_STAGE_ID, LIVE_STAGE_ID),
                (LIVE_STAGE_ID, stage),
                (stage, stage),
            ] {
                let case = format!("{who}, {on}, {below_on}");
                let id = make("Middle", Some(top)).await;
                let below = make("Below", Some(id)).await;
                for (link, on) in [(below, below_on), (id, on)] {
                    if on != LIVE_STAGE_ID {
                        a.to_stage(link, on).await;
                    }
                }
                let path = format!("{MENUS}/main/{id}/delete");
                let input = json!({ "id": id });
                if tenant == a.tenant {
                    assert_eq!(at_editors.get(&path).await.status, StatusCode::FORBIDDEN);
                    let refused = call(tenant, editor, "menu_link_delete", input.clone()).await;
                    assert!(
                        matches!(refused, Err(ToolError::Forbidden { .. })),
                        "{case}: {refused:?}"
                    );
                }
                match browser {
                    Some(browser) => saved(&browser.submit(&path, FORM, &[]).await),
                    None => drop(
                        call(tenant, user, "menu_link_delete", input)
                            .await
                            .unwrap_or_else(|e| panic!("{case}: {e:?}")),
                    ),
                }
                let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = $1")
                    .bind(id)
                    .fetch_one(&app().db)
                    .await
                    .unwrap();
                assert_eq!(left, 0, "{case}");
                let lifted = stored(below).await;
                assert_eq!(lifted.fields["parent"], json!(top), "{case}");
                assert_eq!(lifted.stage_id, below_on, "{case}");
            }
        }
    });
}

/// The copy of an account's own data has the links it made, without what only the
/// kernel reads of them.
#[test]
fn an_accounts_copy_of_its_data_has_no_key_of_the_kernels() {
    run_test(async {
        let a = seed_site("bg15vowndata").await;
        a.page("About us", "/about", 1).await;
        let made = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": "About", "path": "/about" }),
            )
            .await
            .expect("make a link");
        let id: Uuid = serde_json::from_value(made["id"].clone()).unwrap();
        assert_eq!(stored(id).await.fields["_path"], json!("/about"));
        let text = a.owner().await.page("/user/data-export.json").await;
        assert!(text.contains(&id.to_string()), "{text}");
        assert!(text.contains("target_item"), "{text}");
        assert!(!text.contains("_path\""), "{text}");
    });
}
