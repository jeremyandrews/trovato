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
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::User;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::services::tenant_service;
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
