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

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_in, run_test};
use serde_json::{Value, json};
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
