#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A menu is a record its owner makes, fills and places (BG100).
//!
//! Every menu has a row in `menu`, keyed by site and name. An owner adds one
//! at `/admin/structure/menus/add` or with the tool `menu_create`, fills it
//! with links that may leave the site, places it with a `menu` tile and offers
//! it on the item form of the types that name it. A menu with links, or one a
//! tile names, is not deleted. A link written to a menu with no record, by
//! anything, gives the menu one.
//!
//! Everything here runs on scratch databases of its own, dropped when the
//! process ends. Requires Postgres (a user allowed to create a database) and
//! Redis.

mod common;

use std::borrow::Cow;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_in, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateMenuLink, CreateUser, MenuLink, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg100-menus.invalid";
const BASE_DOMAIN: &str = "bg100-menus.invalid";
const PASSWORD: &str = "test-password-123";

const MENUS: &str = "/admin/structure/menus";
const TYPES: &str = "/admin/structure/types";
const MENU_FORM: &str = "menu_form";
const MENU_DELETE_FORM: &str = "menu_delete_form";
const LINK_FORM: &str = "menu_link_form";
const TYPE_FORM: &str = "content_type_form";

/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_menu_records.sql";

/// Paths a menu link may have.
const ACCEPTED: [&str; 10] = [
    "/about",
    "/search?q=a#top",
    "https://example.com/",
    "http://example.com/a/b?c=d#e",
    "HTTPS://Example.com",
    "https://example.com/caf%C3%A9",
    "mailto:hello@example.com",
    "tel:+3905512345",
    "tel:(055)12.345-6",
    "TEL:112;ext=9",
];

/// Paths no menu link may have.
const REFUSED: [&str; 24] = [
    "",
    "about",
    "//example.com/",
    "/\\example.com/",
    "\\\\example.com/",
    "/a/../b",
    "/a/%2e%2E/b",
    "/a b",
    "/a\tb",
    "https://example.com/../a",
    "https://example.com/a b",
    "https://",
    "https:///a",
    "https:example.com",
    "https:/example.com",
    "mailto:",
    "javascript:alert(1)",
    "JavaScript://example.com/%0aalert(1)",
    "data:text/html,x",
    "vbscript:x",
    "ftp://example.com/",
    "tel:",
    "tel:+",
    "tel:nobody",
];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A `host` mode app on a scratch database of its own.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg100").await;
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
// Sites, accounts and rows
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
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
        machine,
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

    /// Give the site's owner role `permission`.
    async fn grant_owner(&self, permission: &str) {
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) SELECT id, $2 FROM roles \
             WHERE tenant_id = $1 AND local_name = 'owner' ON CONFLICT DO NOTHING",
        )
        .bind(self.tenant)
        .bind(permission)
        .execute(&app().db)
        .await
        .expect("grant to the owner");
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

/// A network account holding `permissions`: its name and id.
async fn network_person(permissions: &[&str]) -> (String, Uuid) {
    let app = app();
    let name = common::username("bg100net");
    app.create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
        .await;
    let id = common::user_id_of(app, &name).await;
    common::grant_via_role(app, id, permissions).await;
    (name, id)
}

/// The names of the menus `tenant` has a record of, in order, besides the
/// standard ones a new site has a tile for from the start.
async fn records(db: &PgPool, tenant: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name FROM menu WHERE tenant_id = $1 \
         AND name NOT IN ('footer', 'social', 'legal', 'utility', 'account') \
         ORDER BY name COLLATE \"C\"",
    )
    .bind(tenant)
    .fetch_all(db)
    .await
    .expect("read the menu records")
}

/// A menu's label and description.
async fn record(tenant: Uuid, name: &str) -> Option<(String, String)> {
    sqlx::query_as("SELECT label, description FROM menu WHERE tenant_id = $1 AND name = $2")
        .bind(tenant)
        .bind(name)
        .fetch_optional(&app().db)
        .await
        .expect("read the menu record")
}

/// The title, path and parent of every link of a menu, in order.
async fn links(tenant: Uuid, menu: &str) -> Vec<(String, String, Option<Uuid>)> {
    sqlx::query_as(common::menu_links::sql(
        "SELECT title, path, parent_id FROM {links} l WHERE tenant_id = $1 AND menu_name = $2 \
         ORDER BY weight, title",
    ))
    .bind(tenant)
    .bind(menu)
    .fetch_all(&app().db)
    .await
    .expect("read the links")
}

/// A link put on `tenant` straight through the model.
async fn put_link(tenant: Uuid, menu: &str, path: &str, stage: Uuid) -> Uuid {
    tenant_scope::scope(
        scope_of(tenant),
        MenuLink::create(
            &app().db,
            CreateMenuLink {
                menu_name: Some(menu.to_string()),
                path: path.to_string(),
                title: format!("Link to {path}"),
                parent_id: None,
                weight: Some(50),
                hidden: None,
                plugin: None,
                stage_id: Some(stage),
            },
        ),
    )
    .await
    .expect("put a link")
    .id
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
    location: String,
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
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .expect("read body");
        Answer {
            status,
            location,
            // Autoescape writes `/` as `&#x2F;`; read it as a browser does.
            body: String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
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

/// The `<a>` tag leading to `path`, up to its closing bracket.
fn anchor<'a>(html: &'a str, path: &str) -> Option<&'a str> {
    let at = html.find(&format!("href=\"{path}\""))?;
    let start = html[..at].rfind('<')?;
    Some(&html[start..at + html[at..].find('>')?])
}

// ---------------------------------------------------------------------------
// An owner's own menu
// ---------------------------------------------------------------------------

/// An owner makes a menu on the screen, adds links, places it with a tile
/// that offers it by its label, and visitors see it. On another site the menu
/// is no menu: every page and every tool answers as for one nobody has.
#[test]
fn an_owner_makes_a_menu_places_it_and_only_their_site_has_it() {
    run_test(async {
        let (a, b) = (seed_site("bg100a").await, seed_site("bg100b").await);
        let owner = a.owner().await;
        assert!(
            owner
                .page(MENUS)
                .await
                .contains(&format!("href=\"{MENUS}/add\"")),
            "the list leads to the form"
        );
        let made = owner
            .submit(
                &format!("{MENUS}/add"),
                MENU_FORM,
                &[
                    ("label", "Opening hours"),
                    ("machine_name", "hours"),
                    ("description", "Shown in the sidebar"),
                ],
            )
            .await;
        saved(&made);
        assert_eq!(made.location, format!("{MENUS}/hours"));
        assert_eq!(
            record(a.tenant, "hours").await,
            Some((
                "Opening hours".to_string(),
                "Shown in the sidebar".to_string()
            ))
        );
        for (title, path) in [
            ("Summer", "/summer"),
            ("On the map", "https://maps.example.com/here"),
        ] {
            saved(
                &owner
                    .submit(
                        &format!("{MENUS}/hours/add"),
                        LINK_FORM,
                        &[
                            ("title", title),
                            ("path", path),
                            ("parent_id", ""),
                            ("weight", "0"),
                        ],
                    )
                    .await,
            );
        }
        let index = owner.page(MENUS).await;
        assert!(index.contains("Opening hours"), "{index}");

        let tile_form = owner.page("/admin/structure/tiles/add").await;
        assert!(
            tile_form.contains("value=\"hours\"") && tile_form.contains("Opening hours"),
            "the tile form offers the menu by its label"
        );
        a.tool(
            "tile_create",
            json!({
                "machine_name": "hours", "label": "Hours", "region": "sidebar",
                "tile_type": "menu", "menu_name": "hours",
            }),
        )
        .await
        .expect("place the menu");
        let page = Browser::anonymous(&a.host).page("/").await;
        for path in ["/summer", "https://maps.example.com/here"] {
            assert_eq!(
                page.matches(&format!("href=\"{path}\"")).count(),
                1,
                "{path}: {page}"
            );
        }

        // The label and description change; the name does not.
        saved(
            &owner
                .submit(
                    &format!("{MENUS}/hours/edit"),
                    MENU_FORM,
                    &[
                        ("label", "Hours"),
                        ("machine_name", "renamed"),
                        ("description", ""),
                    ],
                )
                .await,
        );
        assert_eq!(
            record(a.tenant, "hours").await,
            Some(("Hours".to_string(), String::new()))
        );
        assert_eq!(record(a.tenant, "renamed").await, None);

        // B has no such menu, on any page or in any tool.
        let other = b.owner().await;
        for path in ["", "/add", "/edit", "/delete"] {
            for menu in ["hours", "nobody_has_this"] {
                let path = format!("{MENUS}/{menu}{path}");
                assert_eq!(
                    other.get(&path).await.status,
                    StatusCode::NOT_FOUND,
                    "{path}"
                );
            }
        }
        for (tool, input) in [
            ("menu_get", json!({ "name": "hours" })),
            ("menu_update", json!({ "name": "hours", "label": "Taken" })),
            ("menu_delete", json!({ "name": "hours" })),
            (
                "menu_link_create",
                json!({ "menu_name": "hours", "title": "Taken", "path": "/taken" }),
            ),
        ] {
            let refused = b.tool(tool, input).await.expect_err(tool);
            assert!(
                matches!(refused, ToolError::NotFound { .. }),
                "{tool}: {refused:?}"
            );
        }
        let listed = b.tool("menu_list", json!({})).await.expect("list");
        assert!(!listed.to_string().contains("hours"), "{listed}");
        assert_eq!(links(a.tenant, "hours").await.len(), 2);
        // The name is free on B, and theirs stays theirs.
        b.tool("menu_create", json!({ "name": "hours", "label": "Ours" }))
            .await
            .expect("the same name on another site");
        assert_eq!(record(a.tenant, "hours").await.unwrap().0, "Hours");
    });
}

/// A name in use, one that is no machine name and an empty label are refused
/// at their fields, and nothing is stored.
#[test]
fn a_menu_that_cannot_be_is_refused_at_its_field() {
    run_test(async {
        let a = seed_site("bg100bad").await;
        let owner = a.owner().await;
        let before = records(&app().db, a.tenant).await;
        for (label, name) in [
            ("Main again", "main"),
            ("Footer again", "footer"),
            ("Shouting", "HOURS"),
            ("Spaced", "my hours"),
            ("The form's own address", "add"),
            ("No name", ""),
            ("", "unlabelled"),
        ] {
            let answer = owner
                .submit(
                    &format!("{MENUS}/add"),
                    MENU_FORM,
                    &[
                        ("label", label),
                        ("machine_name", name),
                        ("description", ""),
                    ],
                )
                .await;
            assert_ne!(answer.status, StatusCode::SEE_OTHER, "{label:?} {name:?}");
            let refused = a
                .tool("menu_create", json!({ "name": name, "label": label }))
                .await
                .expect_err(name);
            assert!(
                matches!(refused, ToolError::InvalidInput { .. }),
                "{name:?}: {refused:?}"
            );
        }
        assert_eq!(records(&app().db, a.tenant).await, before);
    });
}

/// A menu with a link on any stage, or one a tile names, is not deleted, and
/// the refusal says which it is; with neither it goes.
#[test]
fn a_menu_in_use_is_not_deleted() {
    run_test(async {
        let a = seed_site("bg100del").await;
        let owner = a.owner().await;
        a.tool("menu_create", json!({ "name": "hours", "label": "Hours" }))
            .await
            .expect("make a menu");
        let stage = tenant_scope::scope(
            scope_of(a.tenant),
            common::create_test_stage(app(), "bg100del"),
        )
        .await;
        let address = format!("{MENUS}/hours/delete");
        // Opened while the menu was empty and sent after it was not.
        let opened = hidden(&owner.page(&address).await, MENU_DELETE_FORM);
        let staged = put_link(a.tenant, "hours", "/staged", stage).await;
        // The page says why, with nothing to press.
        let delete = || async {
            let page = owner.page(&address).await;
            assert!(form_in(&page, MENU_DELETE_FORM).is_none(), "{page}");
            (
                page,
                a.tool("menu_delete", json!({ "name": "hours" })).await,
            )
        };

        let late = owner.post(&address, &opened).await;
        assert_ne!(late.status, StatusCode::SEE_OTHER);
        assert!(late.body.contains("1 link"), "{}", late.body);
        let (page, tool) = delete().await;
        assert!(page.contains("1 link"), "{page}");
        // Which stage it is on, since the menu's own page shows Live alone.
        let label: String = sqlx::query_scalar("SELECT label FROM category_tag_rows WHERE id = $1")
            .bind(stage)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert!(page.contains(&label), "{page}");
        let refused = format!("{:?}", tool.expect_err("it has a link"));
        assert!(refused.contains("1 link"), "{refused}");

        a.tool(
            "tile_create",
            json!({
                "machine_name": "hours", "label": "The hours tile", "region": "sidebar",
                "tile_type": "menu", "menu_name": "hours",
            }),
        )
        .await
        .expect("place the menu");
        sqlx::query("DELETE FROM item WHERE kind = 7 AND id = $1")
            .bind(staged)
            .execute(&app().db)
            .await
            .unwrap();
        // A tile that is not shown, as one of a stage is not, counts as well.
        common::tiles::change(&app().db, a.tenant, "hours", |tile| tile.stage_id = stage).await;
        let (page, tool) = delete().await;
        assert!(page.contains("The hours tile"), "{page}");
        let refused = format!("{:?}", tool.expect_err("a tile names it"));
        assert!(refused.contains("The hours tile"), "{refused}");
        assert!(record(a.tenant, "hours").await.is_some());

        common::tiles::remove(&app().db, a.tenant, "hours").await;
        saved(
            &owner
                .submit(&format!("{MENUS}/hours/delete"), MENU_DELETE_FORM, &[])
                .await,
        );
        assert_eq!(record(a.tenant, "hours").await, None);
    });
}

// ---------------------------------------------------------------------------
// Every menu has a record
// ---------------------------------------------------------------------------

/// Whatever writes a link, its menu has a record afterwards: a new site's own
/// menu, the link model, a move to another menu. The database refuses a statement
/// that names a menu the site has not.
#[test]
fn a_link_gives_its_menu_a_record() {
    run_test(async {
        let a = seed_site("bg100rec").await;
        let db = &app().db;
        assert_eq!(records(db, a.tenant).await, ["main"], "a new site");
        put_link(a.tenant, "by_model", "/m", LIVE_STAGE_ID).await;
        // A statement past the kernel names a menu the site has, or is refused.
        let by_hand = || {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, \
                 fields, tenant_id, menu_name) \
                 VALUES (gen_random_uuid(), 'menu_link', 'By hand', \
                 '00000000-0000-0000-0000-000000000000', 1, 0, 0, \
                 '{\"link\": {\"uri\": \"/h\"}}', $1, 'by-hand')",
            )
            .bind(a.tenant)
            .execute(db)
        };
        by_hand().await.expect_err("the site has no such menu");
        assert_eq!(records(db, a.tenant).await, ["by_model", "main"]);
        sqlx::query("SELECT keep_menu($1, 'by-hand')")
            .bind(a.tenant)
            .execute(db)
            .await
            .unwrap();
        by_hand().await.expect("a link of a menu there is");
        assert_eq!(records(db, a.tenant).await, ["by-hand", "by_model", "main"]);
        let by_model: Uuid = sqlx::query_scalar(common::menu_links::sql(
            "SELECT id FROM {links} l WHERE tenant_id = $1 AND path = '/m'",
        ))
        .bind(a.tenant)
        .fetch_one(db)
        .await
        .unwrap();
        tenant_scope::scope(
            scope_of(a.tenant),
            MenuLink::move_to_menu(db, &[by_model], "moved_to"),
        )
        .await
        .unwrap();
        assert_eq!(
            records(db, a.tenant).await,
            ["by-hand", "by_model", "main", "moved_to"]
        );
        assert_eq!(
            record(a.tenant, "by_model").await.unwrap().0,
            "By model",
            "a label made of the name"
        );
        // A tile that shows a menu gives it a record too.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
             tenant_id) VALUES (gen_random_uuid(), 'menu', 'Raw', \
             '00000000-0000-0000-0000-000000000000', 1, 0, 0, '{\"menu\": \"shown\"}', $1)",
        )
        .bind(a.tenant)
        .execute(db)
        .await
        .unwrap();
        assert_eq!(record(a.tenant, "shown").await.unwrap().0, "Shown");
        // The owner finds the menu a plugin's name was given to.
        assert!(a.owner().await.page(MENUS).await.contains("By hand"));
    });
}

fn migration_ending(end: &str) -> std::path::PathBuf {
    std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(end))
        .unwrap_or_else(|| panic!("no migration named *{end}"))
}

/// The migrations, up to and without `limit` when one is given.
async fn migrate(pool: &PgPool, limit: Option<i64>) {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
    if let Some(limit) = limit {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|m| m.version < limit)
                .cloned()
                .collect(),
        );
    }
    migrator.run(pool).await.expect("migrate");
}

/// The upgrade makes one record per site and distinct menu name, whatever the
/// name and on whatever stage its links are, and changes no link. The roles of
/// the network that hold `administer site` are given `administer menus`, and
/// no site's role is.
#[test]
fn the_upgrade_gives_every_menu_a_record_and_loses_no_link() {
    run_test(async {
        let migration = migration_ending(MIGRATION);
        let name = migration
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let version: i64 = name.split_once('_').unwrap().0.parse().unwrap();
        let db = trovato_test_utils::ScratchDb::create("bg100_mig").await;
        let pool = db.pool();
        migrate(pool, Some(version)).await;

        let sites = [Uuid::now_v7(), Uuid::now_v7()];
        for (at, site) in sites.iter().enumerate() {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(site)
                .bind(format!("s{at}"))
                .execute(pool)
                .await
                .unwrap();
        }
        let stage: Uuid = sqlx::query_scalar(
            "INSERT INTO category_tag (id, category_id, label, created, changed) \
             VALUES (gen_random_uuid(), 'stages', 'Draft of BG100', 0, 0) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        for (tenant, menu, path, stage) in [
            (DEFAULT_TENANT_ID, "main", "/a", LIVE_STAGE_ID),
            (DEFAULT_TENANT_ID, "main", "/b", LIVE_STAGE_ID),
            (DEFAULT_TENANT_ID, "docs", "/c", LIVE_STAGE_ID),
            (sites[0], "main", "/a", LIVE_STAGE_ID),
            (sites[0], "Old Name", "/a", LIVE_STAGE_ID),
            (sites[0], "only_staged", "/a", stage),
            (sites[1], "docs", "javascript:void(0)", LIVE_STAGE_ID),
        ] {
            sqlx::query(
                "INSERT INTO menu_link (id, menu_name, path, title, stage_id, created, changed, \
                 tenant_id) VALUES (gen_random_uuid(), $2, $3, 'A link', $4, 0, 0, $1)",
            )
            .bind(tenant)
            .bind(menu)
            .bind(path)
            .bind(stage)
            .execute(pool)
            .await
            .unwrap();
        }
        let role = |tenant: Uuid, name: &'static str, permission: &'static str| async move {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO roles (id, name, tenant_id, local_name) \
                 VALUES (gen_random_uuid(), $1, $2, $1) RETURNING id",
            )
            .bind(name)
            .bind(tenant)
            .fetch_one(pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                .bind(id)
                .bind(permission)
                .execute(pool)
                .await
                .unwrap();
            id
        };
        let runs_it = role(DEFAULT_TENANT_ID, "bg100_runs_it", "administer site").await;
        role(DEFAULT_TENANT_ID, "bg100_reads_it", "access content").await;
        role(sites[0], "bg100_of_a_site", "administer site").await;

        let all_links = "SELECT to_jsonb(m) FROM menu_link m ORDER BY id";
        let before: Vec<Value> = sqlx::query_scalar(all_links).fetch_all(pool).await.unwrap();
        // That migration and none after it.
        migrate(pool, Some(version + 1)).await;
        let after: Vec<Value> = sqlx::query_scalar(all_links).fetch_all(pool).await.unwrap();
        assert_eq!(before, after);

        // One record per site and name.
        assert_eq!(records(pool, DEFAULT_TENANT_ID).await, ["docs", "main"]);
        assert_eq!(
            records(pool, sites[0]).await,
            ["Old Name", "main", "only_staged"]
        );
        assert_eq!(records(pool, sites[1]).await, ["docs"]);
        let defaults: Vec<(i32, Value)> =
            sqlx::query_as("SELECT DISTINCT max_depth::int4, settings FROM menu")
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].0, 9);

        let holders: Vec<Uuid> = sqlx::query_scalar(
            "SELECT role_id FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
             WHERE permission = 'administer menus' AND r.name LIKE 'bg100%'",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(holders, [runs_it]);
        // Run again, it changes nothing.
        let sql = std::fs::read_to_string(&migration).unwrap();
        let menus = "SELECT to_jsonb(m) FROM menu m ORDER BY tenant_id, name";
        let once: Vec<Value> = sqlx::query_scalar(menus).fetch_all(pool).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(pool)
            .await
            .expect("run it again");
        let twice: Vec<Value> = sqlx::query_scalar(menus).fetch_all(pool).await.unwrap();
        assert_eq!(once, twice);
    });
}

// ---------------------------------------------------------------------------
// Links that leave the site
// ---------------------------------------------------------------------------

/// Every way to write a link accepts and refuses the same addresses: the
/// form, the tools and the import. A plugin's own statement never stores a
/// scheme that runs a script.
#[test]
fn every_write_takes_the_same_addresses() {
    run_test(async {
        let a = seed_site("bg100url").await;
        let owner = a.owner().await;
        a.tool("menu_create", json!({ "name": "out", "label": "Out" }))
            .await
            .expect("make a menu");
        let kept = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "out", "title": "Kept", "path": "/kept" }),
            )
            .await
            .expect("a link");
        let kept: Uuid = serde_json::from_value(kept["id"].clone()).unwrap();
        let clear = || async {
            sqlx::query(
                "DELETE FROM item WHERE kind = 7 AND tenant_id = $1 AND menu_name = 'out' AND id <> $2",
            )
            .bind(a.tenant)
            .bind(kept)
            .execute(&app().db)
            .await
            .unwrap();
        };
        let paths = ACCEPTED
            .iter()
            .map(|path| (*path, true))
            .chain(REFUSED.iter().map(|path| (*path, false)));
        for (path, accepted) in paths {
            // The form.
            let answer = owner
                .submit(
                    &format!("{MENUS}/out/add"),
                    LINK_FORM,
                    &[
                        ("title", "By form"),
                        ("path", path),
                        ("parent_id", ""),
                        ("weight", "1"),
                    ],
                )
                .await;
            assert_eq!(
                answer.status == StatusCode::SEE_OTHER,
                accepted,
                "the form, {path:?}: {}",
                answer.body
            );
            clear().await;
            // The tools.
            let created = a
                .tool(
                    "menu_link_create",
                    json!({ "menu_name": "out", "title": "By tool", "path": path }),
                )
                .await;
            assert_eq!(created.is_ok(), accepted, "create, {path:?}: {created:?}");
            clear().await;
            let updated = a
                .tool("menu_link_update", json!({ "id": kept, "path": path }))
                .await;
            assert_eq!(updated.is_ok(), accepted, "update, {path:?}: {updated:?}");
            a.tool("menu_link_update", json!({ "id": kept, "path": "/kept" }))
                .await
                .expect("put it back");
            // The import.
            let dir = tempfile::tempdir().unwrap();
            write_link(dir.path(), "out", path);
            let imported = import_into(&a.machine, dir.path()).await;
            assert_eq!(imported.is_ok(), accepted, "import, {path:?}: {imported:?}");
            let stored = links(a.tenant, "out").await.len();
            assert_eq!(stored, 1 + usize::from(accepted), "import, {path:?}");
            clear().await;
        }
        for path in [
            "javascript:alert(1)",
            " JavaScript:alert(1)",
            "data:text/html,x",
            "java\tscript:alert(1)",
            "java\nscript:alert(1)",
        ] {
            let raw = common::menu_links::try_put(
                &app().db,
                &[common::menu_links::Link::new(a.tenant, "out", path, "Raw")],
            )
            .await;
            assert!(raw.is_err(), "{path:?}");
        }
    });
}

/// A link that leaves the site is drawn as it was written on every page, in
/// every language, and is never the current page.
#[test]
fn a_link_that_leaves_the_site_is_drawn_as_written() {
    run_test(async {
        let a = seed_site("bg100ext").await;
        for path in [
            "https://example.com/",
            "https://example.com/blog",
            "mailto:hello@example.com",
        ] {
            a.tool(
                "menu_link_create",
                json!({ "menu_name": "main", "title": path, "path": path }),
            )
            .await
            .expect("a link");
        }
        let page = Browser::anonymous(&a.host).page("/").await;
        // Past the site's name in the header, which links to `/` as well.
        let page = page
            .split("main-nav__list")
            .nth(1)
            .expect("the menu's tile");
        for path in [
            "https://example.com/",
            "https://example.com/blog",
            "mailto:hello@example.com",
        ] {
            let tag = anchor(page, path).unwrap_or_else(|| panic!("no link to {path}: {page}"));
            assert!(
                !tag.contains("aria-current") && !tag.contains("active"),
                "{tag}"
            );
        }
        assert!(
            anchor(page, "/").is_some_and(|tag| tag.contains("aria-current=\"page\"")),
            "the page's own link is still marked"
        );
    });
}

// ---------------------------------------------------------------------------
// Who
// ---------------------------------------------------------------------------

/// One call of each menu tool, on the menu `main`.
fn every_tool() -> Vec<(&'static str, Value)> {
    let id = Uuid::now_v7();
    vec![
        ("menu_list", json!({})),
        ("menu_get", json!({ "name": "main" })),
        ("menu_create", json!({ "name": "mine", "label": "Mine" })),
        ("menu_update", json!({ "name": "main", "label": "Mine" })),
        ("menu_delete", json!({ "name": "main" })),
        (
            "menu_link_create",
            json!({ "menu_name": "main", "title": "Mine", "path": "/mine" }),
        ),
        ("menu_link_update", json!({ "id": id, "title": "Mine" })),
        ("menu_link_delete", json!({ "id": id })),
    ]
}

/// On the network host `administer menus` opens the menus and nothing beside
/// them, and `administer site` alone no longer does. On a site's own host the
/// menus are `administer site menus`' as before, and no site's role may be
/// given the network's permission.
#[test]
fn each_permission_opens_its_own_screens() {
    run_test(async {
        let screens = [
            MENUS.to_string(),
            format!("{MENUS}/add"),
            format!("{MENUS}/main"),
            format!("{MENUS}/main/add"),
            format!("{MENUS}/main/edit"),
        ];
        let access = "access administration pages";
        for (permission, opens) in [
            ("administer menus", true),
            ("administer site menus", false),
            ("administer site", false),
        ] {
            let (name, id) = network_person(&[permission, access]).await;
            let browser = Browser::sign_in(NETWORK_HOST, &name).await;
            for path in &screens {
                let expected = if opens {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                };
                assert_eq!(
                    browser.get(path).await.status,
                    expected,
                    "{permission}: {path}"
                );
            }
            let listed = browser.page("/admin").await;
            assert_eq!(
                listed.contains(&format!("href=\"{MENUS}\"")),
                opens,
                "{permission}: the admin's own menu"
            );
            for (tool, input) in every_tool() {
                let answer = call(DEFAULT_TENANT_ID, id, tool, input).await;
                let refused = matches!(answer, Err(ToolError::Forbidden { .. }));
                assert_eq!(!refused, opens, "{permission}: {tool}: {answer:?}");
            }
        }
        let (name, id) = network_person(&["administer menus", access]).await;
        let browser = Browser::sign_in(NETWORK_HOST, &name).await;
        for path in ["/admin/structure/tiles", TYPES, "/admin/config/site"] {
            assert_eq!(
                browser.get(path).await.status,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        let tiles = call(DEFAULT_TENANT_ID, id, "tile_list", json!({})).await;
        assert!(matches!(tiles, Err(ToolError::Forbidden { .. })));

        let a = seed_site("bg100who").await;
        let owner = a.owner().await;
        for path in &screens {
            assert_eq!(owner.get(path).await.status, StatusCode::OK, "{path}");
        }
        assert!(!trovato_kernel::models::role::site_role_may_hold(
            a.tenant,
            "administer menus"
        ));
        assert!(
            trovato_kernel::models::role::KERNEL_PERMISSIONS.contains(&"administer menus"),
            "the grid offers it"
        );
        // An author of the site opens none.
        tenant_scope::scope(
            scope_of(a.tenant),
            User::create(
                &app().db,
                CreateUser {
                    name: "author".to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("author-{}@{BASE_DOMAIN}", a.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create the account");
        site_roles::add_member(&app().db, &a.machine, "author", &[site_roles::AUTHOR])
            .await
            .expect("give the role");
        let author = Browser::sign_in(&a.host, "author").await;
        for path in &screens {
            assert_ne!(author.get(path).await.status, StatusCode::OK, "{path}");
        }
    });
}

// ---------------------------------------------------------------------------
// The item form
// ---------------------------------------------------------------------------

/// The menus an item form offers a place in, by the values of its parent
/// select.
fn offered(html: &str) -> Vec<String> {
    let at = html.find("name=\"menu_parent\"").expect("menu settings");
    let select = &html[at..at + html[at..].find("</select>").unwrap()];
    select
        .split("value=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next()?.strip_suffix(':'))
        .map(str::to_string)
        .collect()
}

/// A type starts with `main` and `footer`. One whose settings name another
/// menu offers that one, a save adds the link to it, and a menu that already
/// holds the item's link stays offered when the type stops naming it.
#[test]
fn a_type_offers_the_menus_it_names_on_the_item_form() {
    run_test(async {
        let a = seed_site("bg100item").await;
        a.tool(
            "menu_create",
            json!({ "name": "hours", "label": "Opening hours" }),
        )
        .await
        .expect("make a menu");
        let owner = a.owner().await;
        let kind = format!("note{}", &suffix()[..8]);
        saved(
            &owner
                .submit(
                    &format!("{TYPES}/add"),
                    TYPE_FORM,
                    &[
                        ("label", "Note"),
                        ("machine_name", &kind),
                        ("title_label", "Title"),
                        ("has_page", "1"),
                        ("published_default", "1"),
                    ],
                )
                .await,
        );
        a.grant_owner(&format!("create {kind} content")).await;
        a.grant_owner("edit any content").await;
        app().state.permissions().invalidate_user(a.owner);
        let owner = a.owner().await;
        let add = format!("/item/add/{kind}");
        assert_eq!(
            offered(&owner.page(&add).await),
            ["main", "footer"],
            "a new type"
        );

        // The type's page offers the site's menus by label, both on at first.
        let edit = format!("{TYPES}/{kind}/edit");
        let page = owner.page(&edit).await;
        assert!(page.contains("Opening hours"), "{page}");
        let choose = |menus: &'static [&'static str]| {
            let (owner, edit, kind) = (&owner, &edit, &kind);
            async move {
                let mut values = vec![
                    ("label", "Note"),
                    ("machine_name", kind.as_str()),
                    ("title_label", "Title"),
                    ("has_page", "1"),
                    ("published_default", "1"),
                    ("_menus_shown", "1"),
                ];
                values.extend(menus.iter().map(|menu| ("menus[]", *menu)));
                saved(&owner.submit(edit, TYPE_FORM, &values).await);
            }
        };
        choose(&["hours"]).await;
        let html = owner.page(&add).await;
        assert_eq!(offered(&html), ["hours"]);
        assert!(html.contains("Opening hours"));

        let form = form_in(&html, &format!("item_add_{kind}")).expect("the item form");
        let mut fields = Vec::new();
        for name in ["_token", "_form_build_id", "_menu_rendered"] {
            fields.push((
                name.to_string(),
                common::input_value_in(form, name).unwrap_or_else(|| panic!("no {name}")),
            ));
        }
        for (name, value) in [
            ("title", "Closed in August"),
            ("status", "1"),
            ("menu_enabled", "1"),
            ("menu_title", "August"),
            ("menu_parent", "hours:"),
            ("menu_weight", "3"),
            ("_menu_link", ""),
        ] {
            fields.push((name.to_string(), value.to_string()));
        }
        saved(&owner.post(&add, &fields).await);
        let made = links(a.tenant, "hours").await;
        assert_eq!(made.len(), 1, "{made:?}");
        assert_eq!(made[0].0, "August");
        let item = made[0].1.clone();

        // The type stops naming it: the item's own menu is still shown.
        choose(&["main"]).await;
        assert_eq!(offered(&owner.page(&add).await), ["main"]);
        assert_eq!(
            offered(&owner.page(&format!("{item}/edit")).await),
            ["main", "hours"]
        );
        // None chosen: no menu settings at all for an item without a link.
        choose(&[]).await;
        assert!(!owner.page(&add).await.contains("name=\"menu_parent\""));
    });
}

// ---------------------------------------------------------------------------
// Export and import
// ---------------------------------------------------------------------------

/// `trovato config import <dir> --site <machine_name>`.
async fn import_into(machine: &str, dir: &std::path::Path) -> anyhow::Result<usize> {
    let app = app();
    let scope = tenant_scope::of_site(&app.db, machine)
        .await
        .expect("the site's scope");
    let storage = DirectConfigStorage::new(app.db.clone());
    tenant_scope::scope(
        scope,
        config_yaml::import_config(&storage, &app.db, dir, false),
    )
    .await
    .map(|result| result.total())
}

/// Two links to one page, each written with an address the page has given up, are
/// both drawn with the address it has: a set exported so goes into another site
/// whole, and the import says which links are drawn alike. One drawn as a link the
/// site has already is refused, as it was.
#[test]
fn two_links_of_one_menu_that_lead_to_one_page_are_both_imported() {
    run_test(async {
        let a = seed_site("bg15ub2out").await;
        let page = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
             stage_id, language, item_group_id, tenant_id) \
             VALUES ($1, 'page', 'Shared', $2, 1, 0, 0, '{}', $3, 'en', $1, $4)",
        )
        .bind(page)
        .bind(a.owner)
        .bind(LIVE_STAGE_ID)
        .bind(a.tenant)
        .execute(&app().db)
        .await
        .expect("store a page");
        let alias = async |alias: &str| {
            sqlx::query(
                "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, \
                 tenant_id) VALUES (gen_random_uuid(), '/item/' || $1::uuid, $2, 'en', $3, 0, 0, $4)",
            )
            .bind(page)
            .bind(alias)
            .bind(LIVE_STAGE_ID)
            .bind(a.tenant)
            .execute(&app().db)
            .await
            .expect("give the page an address");
        };
        for path in ["/b2-one", "/b2-two"] {
            alias(path).await;
            put_link(a.tenant, "footer", path, LIVE_STAGE_ID).await;
        }
        sqlx::query("DELETE FROM url_alias WHERE tenant_id = $1 AND alias LIKE '/b2-%'")
            .bind(a.tenant)
            .execute(&app().db)
            .await
            .expect("take the addresses away");
        alias("/b2-now").await;
        let drawn = |links: Vec<(String, String, Option<Uuid>)>| -> Vec<(String, String)> {
            links
                .into_iter()
                .map(|(title, path, _)| (title, path))
                .filter(|(title, _)| title.starts_with("Link to /b2-"))
                .collect()
        };
        let both = [
            ("Link to /b2-one".to_string(), "/b2-now".to_string()),
            ("Link to /b2-two".to_string(), "/b2-now".to_string()),
        ];
        assert_eq!(drawn(links(a.tenant, "footer").await), both);

        let dir = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(app().db.clone());
        tenant_scope::scope(
            scope_of(a.tenant),
            config_yaml::export_config(&storage, &app().db, dir.path(), false),
        )
        .await
        .expect("export the site");
        let b = seed_site("bg15ub2in").await;
        let said = tenant_scope::scope(
            scope_of(b.tenant),
            config_yaml::import_config(&storage, &app().db, dir.path(), false),
        )
        .await
        .expect("import the set")
        .warnings;
        assert_eq!(drawn(links(b.tenant, "footer").await), both);
        let alike: Vec<&String> = said.iter().filter(|w| w.contains("/b2-now")).collect();
        assert_eq!(alike.len(), 1, "{said:#?}");
        assert!(alike[0].contains("footer"), "{alike:?}");
        let again = tenant_scope::scope(
            scope_of(b.tenant),
            config_yaml::import_config(&storage, &app().db, dir.path(), false),
        )
        .await
        .expect("import it again");
        // The links only: a page gets times of its own at each import, so its file
        // never says what is stored.
        assert_eq!(again.counts.get("menu_link"), None, "{:?}", again.counts);

        // A link the site has already, which no file of the set is, keeps its path.
        let c = seed_site("bg15ub2held").await;
        put_link(c.tenant, "footer", "/b2-held", LIVE_STAGE_ID).await;
        let dir = tempfile::tempdir().unwrap();
        write_link(dir.path(), "footer", "/b2-held");
        let refused = import_into(&c.machine, dir.path()).await;
        let refused = format!("{:#}", refused.expect_err("the path is taken"));
        assert!(refused.contains("already in this menu"), "{refused}");
        assert_eq!(drawn(links(c.tenant, "footer").await).len(), 1);
    });
}

fn write_link(dir: &std::path::Path, menu: &str, path: &str) {
    let id = Uuid::now_v7();
    let link = json!({
        "id": id, "menu_name": menu, "path": path, "title": "Imported", "parent_id": null,
        "weight": 1, "hidden": false, "plugin": "core", "stage_id": LIVE_STAGE_ID,
        "created": 0, "changed": 0,
    });
    std::fs::write(dir.join(format!("menu_link.{id}.yml")), link.to_string()).unwrap();
}

/// A site's menus, their links and the tiles that draw them come out in files
/// and go into a clean site unchanged; into the site they came from they
/// change nothing.
#[test]
fn menus_and_their_tiles_move_to_a_clean_site_unchanged() {
    run_test(async {
        let a = seed_site("bg100out").await;
        for (name, label) in [("hours", "Opening hours"), ("empty", "Nothing yet")] {
            a.tool(
                "menu_create",
                json!({ "name": name, "label": label, "description": "Of ours" }),
            )
            .await
            .expect("make a menu");
        }
        a.tool(
            "menu_update",
            json!({ "name": "main", "label": "Where to go" }),
        )
        .await
        .expect("relabel the main menu");
        let parent = a
            .tool(
                "menu_link_create",
                json!({ "menu_name": "hours", "title": "Map", "path": "https://example.com/" }),
            )
            .await
            .expect("a link");
        a.tool(
            "menu_link_create",
            json!({
                "menu_name": "hours", "title": "Under it", "path": "/under",
                "parent_id": parent["id"],
            }),
        )
        .await
        .expect("a link under it");
        let tile = format!("hours_{}", suffix());
        a.tool(
            "tile_create",
            json!({
                "machine_name": tile, "label": "Hours", "region": "sidebar",
                "tile_type": "menu", "menu_name": "hours",
            }),
        )
        .await
        .expect("place the menu");

        let dir = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(app().db.clone());
        tenant_scope::scope(
            scope_of(a.tenant),
            config_yaml::export_config(&storage, &app().db, dir.path(), false),
        )
        .await
        .expect("export the site");
        for name in ["main", "hours", "empty"] {
            assert!(
                dir.path().join(format!("menu.{name}.yml")).exists(),
                "{name}"
            );
        }
        assert_eq!(import_into(&a.machine, dir.path()).await.unwrap(), 0);

        // The tile's machine name is only free once A no longer holds it.
        sqlx::query(
            "UPDATE tile_placement SET machine_name = 'elsewhere' \
             WHERE tenant_id = $1 AND machine_name = $2",
        )
        .bind(a.tenant)
        .bind(&tile)
        .execute(&app().db)
        .await
        .unwrap();
        let b = seed_site("bg100in").await;
        import_into(&b.machine, dir.path()).await.expect("import");
        let menus =
            "SELECT to_jsonb(m) - 'tenant_id' FROM menu m WHERE tenant_id = $1 ORDER BY name";
        let mut both = Vec::new();
        for tenant in [a.tenant, b.tenant] {
            let rows: Vec<Value> = sqlx::query_scalar(menus)
                .bind(tenant)
                .fetch_all(&app().db)
                .await
                .unwrap();
            both.push(rows);
        }
        assert_eq!(both[0], both[1]);
        // The six standard menus and the two made here.
        assert_eq!(both[0].len(), 8);
        let shape = |rows: Vec<(String, String, Option<Uuid>)>| -> Vec<(String, String, bool)> {
            rows.into_iter()
                .map(|(title, path, parent)| (title, path, parent.is_some()))
                .collect()
        };
        assert_eq!(
            shape(links(a.tenant, "hours").await),
            shape(links(b.tenant, "hours").await)
        );
        let page = Browser::anonymous(&b.host).page("/").await;
        assert_eq!(page.matches("href=\"/under\"").count(), 1, "{page}");
        assert_eq!(import_into(&b.machine, dir.path()).await.unwrap(), 0);
    });
}

/// An export from before there were records still imports: its links' menus
/// are given theirs.
#[test]
fn an_export_without_menu_records_still_imports() {
    run_test(async {
        let a = seed_site("bg100old").await;
        let dir = tempfile::tempdir().unwrap();
        write_link(dir.path(), "partner_links", "/partners");
        assert_eq!(import_into(&a.machine, dir.path()).await.unwrap(), 1);
        assert_eq!(
            record(a.tenant, "partner_links").await.unwrap().0,
            "Partner links"
        );
        assert_eq!(links(a.tenant, "partner_links").await.len(), 1);
    });
}

/// A menu file the table could not hold is refused before anything of the set
/// is written.
#[test]
fn a_menu_file_that_does_not_fit_stores_nothing() {
    run_test(async {
        let a = seed_site("bg100fit").await;
        let dir = tempfile::tempdir().unwrap();
        write_link(dir.path(), "fits", "/fits");
        std::fs::write(
            dir.path().join("menu.long.yml"),
            format!("name: {}\nlabel: Long\n", "l".repeat(65)),
        )
        .unwrap();
        import_into(&a.machine, dir.path())
            .await
            .expect_err("too long a name");
        assert_eq!(records(&app().db, a.tenant).await, ["main"]);
    });
}
