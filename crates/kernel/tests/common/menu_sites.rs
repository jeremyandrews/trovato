//! Hosted sites with menus, and somebody at a browser on each: what the tests of the menu
//! screens share. Included with `#[path]` by `menu_admin_items_test`,
//! `menu_admin_statements_test`, `menu_override_sites_test`, and `menu_override_test` and
//! `menu_override_servers_test` (beside `menu_entries.rs`). The last three start [`APP`]
//! themselves, with plugins.
//!
//! Everything runs on a scratch database of the test process, dropped when it ends.

#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateUrlAlias, CreateUser, UrlAlias, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use trovato_kernel_test_common::{self as common, TestApp, extract_cookies, form_in};
use uuid::Uuid;

pub const NETWORK_HOST: &str = "network.bg15v-menus.invalid";
pub const BASE_DOMAIN: &str = "bg15v-menus.invalid";
pub const PASSWORD: &str = "test-password-123";
pub const MENUS: &str = "/admin/structure/menus";
pub const LINK_FORM: &str = "menu_link_form";

pub static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A `host` mode app on a scratch database of its own.
pub fn app() -> &'static TestApp {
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

pub fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

pub fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

// ---------------------------------------------------------------------------
// Sites and accounts
// ---------------------------------------------------------------------------

pub struct Site {
    pub machine: String,
    pub host: String,
    pub tenant: Uuid,
    pub owner: Uuid,
}

pub async fn seed_site(label: &str) -> Site {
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
    pub async fn owner(&self) -> Browser {
        Browser::sign_in(&self.host, "owner").await
    }

    pub async fn tool(&self, name: &str, input: Value) -> Result<Value, ToolError> {
        call(self.tenant, self.owner, name, input).await
    }

    /// A menu made with the tool.
    pub async fn menu(&self, name: &str) {
        self.tool("menu_create", json!({ "name": name, "label": name }))
            .await
            .expect("make a menu");
    }

    /// A link made with the tool: its id.
    pub async fn link(&self, menu: &str, title: &str, path: &str, parent: Option<Uuid>) -> Uuid {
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
    pub async fn chain(&self, menu: &str, levels: usize) -> Vec<Uuid> {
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
    pub async fn page(&self, title: &str, address: &str, status: i16) -> Uuid {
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
    pub async fn member(&self, name: &str, permissions: &[&str]) -> (Uuid, Browser) {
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
    pub async fn network_admin(&self) -> String {
        let name = format!("admin-{}", suffix());
        app()
            .create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        name
    }

    /// A stage of the site's own.
    pub async fn stage(&self, prefix: &str) -> Uuid {
        tenant_scope::scope(
            scope_of(self.tenant),
            common::create_test_stage(app(), prefix),
        )
        .await
    }

    /// Put a link on a stage, as a stage's own link is.
    pub async fn to_stage(&self, id: Uuid, stage: Uuid) {
        sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
            .bind(id)
            .bind(stage)
            .execute(&app().db)
            .await
            .expect("put the link on the stage");
        app().state.items().invalidate(id);
    }

    /// A field the site gives its links.
    pub async fn link_field(&self, name: &str, label: &str, kind: &str, required: bool) {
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
    pub async fn many_links(&self, menu: &str, links: i32) {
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
    pub async fn many_values(&self, name: &str) {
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
    pub async fn limit_link_fields(&self, names: &[&str]) {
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

pub async fn call(tenant: Uuid, user: Uuid, name: &str, input: Value) -> Result<Value, ToolError> {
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
pub async fn statements_of<T>(run: impl Future<Output = T>) -> (T, usize) {
    pub struct Statements(Arc<AtomicUsize>);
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
/// the page itself costs. Only in a test that runs with no other beside it, as each of
/// `menu_admin_statements_test` does.
pub async fn fewest(browser: &Browser, path: &str) -> (String, usize) {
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
pub async fn max_depth(tenant: Uuid, menu: &str) -> i32 {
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
pub struct Browser {
    pub host: String,
    pub cookies: String,
    /// The server asked.
    pub on: &'static TestApp,
}

pub struct Answer {
    pub status: StatusCode,
    pub body: String,
}

impl Browser {
    pub fn anonymous(host: &str) -> Self {
        Self {
            host: host.to_string(),
            cookies: String::new(),
            on: app(),
        }
    }

    pub async fn sign_in(host: &str, name: &str) -> Self {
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
            on: app(),
        }
    }

    pub async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        let response = self
            .on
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

    pub async fn get(&self, path: &str) -> Answer {
        self.send(Request::get(path), String::new()).await
    }

    pub async fn page(&self, path: &str) -> String {
        let answer = self.get(path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        answer.body
    }

    pub async fn post(&self, path: &str, fields: &[(String, String)]) -> Answer {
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
    pub async fn submit(&self, path: &str, form: &str, values: &[(&str, &str)]) -> Answer {
        let html = self.page(path).await;
        let mut fields = hidden(&html, form);
        for (name, value) in values {
            fields.push(((*name).to_string(), (*value).to_string()));
        }
        self.post(path, &fields).await
    }
}

/// The token and build id a form's page carries.
pub fn hidden(html: &str, form_id: &str) -> Vec<(String, String)> {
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
pub fn revision_of(html: &str) -> Option<(String, String)> {
    let form = form_in(html, LINK_FORM)?;
    Some((
        "revision".to_string(),
        common::input_value_in(form, "revision")?,
    ))
}

pub fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

/// The error a form shows at the control `field`, tied to it by its id.
pub fn error_at<'a>(html: &'a str, field: &str) -> Option<&'a str> {
    let at = html.find(&format!("id=\"{field}-error\""))?;
    assert!(
        html.contains(&format!(" {field}-error\""))
            || html.contains(&format!("=\"{field}-error\"")),
        "the control {field} names its error"
    );
    let text = &html[at..];
    Some(&text[..text.find("</p>")?])
}

/// The item a link is: its author, its fields, its current revision, that
/// revision's author, and its stage.
#[derive(Debug, sqlx::FromRow)]
pub struct Stored {
    pub title: String,
    pub author_id: Uuid,
    pub fields: Value,
    pub current_revision_id: Uuid,
    pub revised_by: Uuid,
    pub stage_id: Uuid,
}

pub async fn stored(id: Uuid) -> Stored {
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

pub async fn link_titled(site: &Site, title: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM item WHERE tenant_id = $1 AND kind = 7 AND title = $2")
        .bind(site.tenant)
        .bind(title)
        .fetch_one(&app().db)
        .await
        .unwrap_or_else(|e| panic!("the link {title}: {e}"))
}
