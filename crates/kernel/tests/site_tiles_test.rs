#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's owner manages the site's own tiles (BG151).
//!
//! On a site's own host `/admin/structure/tiles` is open to holders of
//! `administer site tiles`, which the seeded `owner` role has, and so are the
//! tools `tile_list`, `tile_get`, `tile_create`, `tile_update` and
//! `tile_delete`, which the screens save through. A change shows on the
//! site's next page and reaches no other site; a tile of anywhere else is no
//! tile at all.
//!
//! Requires Postgres + Redis. Each test makes its own two sites and removes
//! them with everything on them.

mod common;

use std::collections::BTreeSet;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_in, run_test};
use serde_json::{Value, json};
use trovato_kernel::auth_scope::TokenGrant;
use trovato_kernel::content::text_format::{self, FilterKind, TextFormat};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::tile::{CreateTile, Tile};
use trovato_kernel::models::{CreateUser, User};
use trovato_kernel::services::{site_roles, tenant_service};
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::theme::choice::{self, Writer};
use trovato_kernel::theme::registry;
use trovato_kernel::tools::{self, Channel, Invoked, Mode, Principal, ToolError};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg151-tiles.invalid";
const BASE_DOMAIN: &str = "bg151-tiles.invalid";
const PASSWORD: &str = "test-password-123";

const PATH: &str = "/admin/structure/tiles";
const ADD: &str = "/admin/structure/tiles/add";
const FORM: &str = "tile_form";
const DELETE_FORM: &str = "tile_delete_form";
const PERMISSION: &str = "administer site tiles";
/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_site_owner_tiles.sql";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// A `host` mode app whose themes are the fixture ones, one of which places
/// tiles.
fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                let app = TestApp::with_config(|config| {
                    config.database_max_connections = 8;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.site_url = format!("https://{NETWORK_HOST}");
                    config.runtime.site_url = format!("https://{NETWORK_HOST}");
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs =
                        vec![root.join("crates/kernel/tests/fixtures/bg46b_themes")];
                })
                .await;
                // One test reads the audit log. Switched on there, it added a link
                // to the menu of the pages another test was comparing.
                app.ensure_plugin_enabled("trovato_audit_log").await;
                app
            })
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
// Sites, accounts and tiles
// ---------------------------------------------------------------------------

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// A site whose account `owner` has [`PASSWORD`], removed when the test ends.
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
            "DELETE FROM tool_invocation WHERE user_id IN \
                 (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM tool_proposal WHERE user_id IN \
                 (SELECT id FROM users WHERE tenant_id = $1)",
            "DELETE FROM security_audit_log WHERE actor_id IN \
                 (SELECT id FROM users WHERE tenant_id = $1)",
            common::tiles::REMOVE_OF_SITE,
            "DELETE FROM site_text_format WHERE tenant_id = $1",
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
    }
}

impl Site {
    /// An account of this site holding `role`, with [`PASSWORD`].
    async fn person(&self, name: &str, role: &str) -> Uuid {
        let user = tenant_scope::scope(
            scope_of(self.tenant),
            User::create(
                &app().db,
                CreateUser {
                    name: name.to_string(),
                    password: PASSWORD.to_string(),
                    mail: format!("{name}-{}@{BASE_DOMAIN}", self.machine),
                    display_name: String::new(),
                },
            ),
        )
        .await
        .expect("create the account");
        site_roles::add_member(&app().db, &self.machine, name, &[role])
            .await
            .expect("give the role");
        user.id
    }

    async fn tool(&self, user: Uuid, name: &str, input: Value) -> Result<Value, ToolError> {
        call(
            self.tenant,
            &Principal::session(user),
            Channel::Form,
            name,
            input,
        )
        .await
        .map(Invoked::into_value)
    }

    /// The site's tile named `name`.
    async fn tile(&self, name: &str) -> Tile {
        row(self.tenant, name).await.expect("the tile is stored")
    }
}

async fn call(
    tenant: Uuid,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
) -> Result<Invoked, ToolError> {
    tenant_scope::scope(
        scope_of(tenant),
        tools::invoke(&app().state, principal, channel, name, input, Mode::Execute),
    )
    .await
}

/// A tile put on `tenant` the way an import or a theme puts one there.
async fn put(tenant: Uuid, name: &str, tile_type: &str, config: Value, visibility: Value) -> Tile {
    let tile = tenant_scope::scope(
        scope_of(tenant),
        Tile::create(
            &app().db,
            CreateTile {
                machine_name: name.to_string(),
                label: format!("Label of {name}"),
                region: Some("sidebar".to_string()),
                tile_type: Some(tile_type.to_string()),
                config: Some(config),
                visibility: Some(visibility),
                weight: Some(3),
                // The network's is off: every test's network page reads it.
                status: Some(i32::from(tenant != DEFAULT_TENANT_ID)),
                plugin: None,
                stage_id: None,
            },
        ),
    )
    .await
    .expect("put a tile");
    let (db, id) = (app().db.clone(), tile.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query(common::tiles::REMOVE)
            .bind(id)
            .execute(&db)
            .await;
    });
    tile
}

async fn row(tenant: Uuid, name: &str) -> Option<Tile> {
    common::tiles::own(&app().db, tenant, name).await
}

/// Everything stored of a tile but which tile it is and when it was saved.
fn stored(tile: &Tile) -> Value {
    let mut value = serde_json::to_value(tile).unwrap();
    for key in ["id", "created", "changed"] {
        value.as_object_mut().unwrap().remove(key);
    }
    value
}

/// [`stored`] with `key` set to `value`.
fn with(tile: &Tile, key: &str, value: Value) -> Value {
    let mut all = stored(tile);
    all[key] = value;
    all
}

/// The tiles made on `tenant` since it was created, besides those that draw the
/// standard menus, which every site starts with.
async fn count(tenant: Uuid) -> usize {
    common::tiles::made_on(&app().db, tenant).await.len()
}

/// A gather saved on `tenant`'s host, removed when the test ends: a site's
/// own, or, for the main site, one of the catalogue's, which every site can run.
async fn gather_on(tenant: Uuid, label: &str) -> String {
    let query_id = format!("bg151_{}", suffix());
    let query = serde_json::from_value(json!({
        "query_id": query_id,
        "label": label,
        "description": null,
        "definition": {
            "base_table": "item",
            "item_type": "page",
            "sorts": [{ "field": "created", "direction": "desc" }],
        },
        "display": { "items_per_page": 10 },
        "plugin": "core",
    }))
    .expect("gather definition");
    let gather = app().state.gather();
    let shipped = tenant == DEFAULT_TENANT_ID;
    if shipped {
        gather.ship_query(query).await.expect("ship the gather");
    } else {
        tenant_scope::scope(scope_of(tenant), gather.register_query(query))
            .await
            .expect("register the gather");
    }
    let (gather, id) = (gather.clone(), query_id.clone());
    defer_cleanup(move || async move {
        if shipped {
            let _ = trovato_kernel::gather::store::unship(&app().db, &id).await;
        } else {
            let _ = tenant_scope::scope(scope_of(tenant), gather.delete_query(&id)).await;
        }
    });
    query_id
}

/// An administrator of the network, signed in on its host.
async fn network_admin() -> Browser<'static> {
    let name = common::username("bg151admin");
    app()
        .create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
        .await;
    let id = common::user_id_of(app(), &name).await;
    let db = app().db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tool_invocation WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
    });
    Browser::sign_in(app(), NETWORK_HOST, &name).await
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Somebody at a browser on one host.
struct Browser<'a> {
    app: &'a TestApp,
    host: String,
    cookies: String,
}

struct Answer {
    status: StatusCode,
    body: String,
}

impl<'a> Browser<'a> {
    fn anonymous(app: &'a TestApp, host: &str) -> Self {
        Self {
            app,
            host: host.to_string(),
            cookies: String::new(),
        }
    }

    async fn sign_in(app: &'a TestApp, host: &str, name: &str) -> Self {
        let mut browser = Self::anonymous(app, host);
        let response = app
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
        browser.cookies = extract_cookies(&response);
        browser
    }

    async fn send(&self, request: axum::http::request::Builder, body: String) -> Answer {
        let response = self
            .app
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

    /// Open the form at `path` and send it as a browser does: every field as
    /// it is shown, with `changes` in place of some of them. A field changed
    /// to `None` is not sent, as an unticked box is not.
    async fn save(&self, path: &str, changes: &[(&str, Option<&str>)]) -> Answer {
        let html = self.page(path).await;
        self.post(path, filled(&html, FORM, changes)).await
    }

    /// Delete the tile `id` from its confirmation page.
    async fn delete(&self, id: Uuid) -> Answer {
        let path = format!("{PATH}/{id}/delete");
        let html = self.page(&path).await;
        self.post(&path, filled(&html, DELETE_FORM, &[])).await
    }
}

/// The form `form_id` on `html` as a browser would post it, with `changes`.
fn filled(html: &str, form_id: &str, changes: &[(&str, Option<&str>)]) -> String {
    let form = form_in(html, form_id).unwrap_or_else(|| panic!("no form {form_id}: {html}"));
    let mut fields = shown_fields(form);
    fields.retain(|(name, _)| !changes.iter().any(|(changed, _)| changed == name));
    for (name, value) in changes {
        if let Some(value) = value {
            fields.push((name.to_string(), value.to_string()));
        }
    }
    fields
        .iter()
        .map(|(name, value)| format!("{}={}", enc(name), enc(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The fields of `form` a browser sends, with the values it shows: no
/// disabled field, no unticked box, no button.
fn shown_fields(form: &str) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    let mut rest = form;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let end = rest.find('>').map_or(rest.len(), |end| end + 1);
        let tag = &rest[..end];
        let inside = &rest[end..];
        rest = inside;
        let Some(name) = attribute(tag, "name") else {
            continue;
        };
        if flag(tag, "disabled") {
            continue;
        }
        if tag.starts_with("<input") {
            let kind = attribute(tag, "type").unwrap_or_default();
            if kind == "submit" || (kind == "checkbox" && !flag(tag, "checked")) {
                continue;
            }
            fields.push((name, attribute(tag, "value").unwrap_or_default()));
        } else if tag.starts_with("<textarea") {
            let text = &inside[..inside.find("</textarea>").expect("a textarea's end")];
            // The parser drops one line break right after the tag.
            let text = text.strip_prefix('\n').unwrap_or(text);
            fields.push((name, unescape(text)));
        } else if tag.starts_with("<select") {
            let list = &inside[..inside.find("</select>").expect("a select's end")];
            let options: Vec<&str> = list
                .match_indices("<option")
                .map(|(at, _)| &list[at..at + list[at..].find('>').unwrap() + 1])
                .collect();
            let chosen = options
                .iter()
                .find(|option| flag(option, "selected"))
                .or(options.first());
            if let Some(option) = chosen {
                fields.push((name, attribute(option, "value").unwrap_or_default()));
            }
        }
    }
    fields
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    Some(unescape(&tag[at..at + tag[at..].find('"')?]))
}

/// Whether `tag` carries the valueless attribute `name`.
fn flag(tag: &str, name: &str) -> bool {
    tag.split('"')
        .step_by(2)
        .any(|outside| outside.split([' ', '>', '\n']).any(|word| word == name))
}

/// The opening tag of the field named `name`.
fn field_tag<'h>(html: &'h str, name: &str) -> &'h str {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no field {name}"));
    let start = html[..at].rfind('<').unwrap();
    &html[start..start + html[start..].find('>').unwrap() + 1]
}

/// The values and labels the select named `name` offers.
fn options_of(html: &str, name: &str) -> Vec<(String, String)> {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no field {name}"));
    let list = &html[at..at + html[at..].find("</select>").unwrap()];
    list.split("<option")
        .skip(1)
        .map(|option| {
            let (tag, label) = option.split_once('>').unwrap();
            (
                attribute(tag, "value").unwrap_or_default(),
                unescape(label.split('<').next().unwrap()),
            )
        })
        .collect()
}

fn unescape(html: &str) -> String {
    html.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&")
}

fn saved(answer: &Answer) {
    assert_eq!(
        answer.status,
        StatusCode::SEE_OTHER,
        "not saved: {}",
        answer.body
    );
}

/// The message beside the field `name`, which must be marked as wrong.
fn error_at<'h>(html: &'h str, name: &str) -> &'h str {
    let at = html
        .find(&format!("id=\"{name}-error\""))
        .unwrap_or_else(|| panic!("no error at {name}: {html}"));
    let rest = &html[at..];
    &rest[..rest.find("</p>").unwrap()]
}

/// The part of `html` that is the region `name`, or nothing when it has none.
fn region<'h>(html: &'h str, name: &str) -> &'h str {
    let Some(at) = html.find(&format!("class=\"region region--{name}")) else {
        return "";
    };
    let rest = &html[at..];
    let end = rest[1..].find("class=\"region region--");
    &rest[..end.map_or(rest.len(), |end| end + 1)]
}

/// Whether `html` shows the tile `name`.
fn shows(html: &str, name: &str) -> bool {
    html.contains(&format!("id=\"tile-{name}\""))
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// The owner of A adds a tile, edits it, moves it, turns it off and on and
/// deletes it, and a signed out visitor's next page of A shows each change. B
/// holds a tile of the same name throughout, the network another, and neither
/// changes.
#[test]
fn an_owner_manages_a_tile_and_only_that_site_shows_it() {
    run_test(async {
        common::ensure_plugin_tables(app(), "trovato_audit_log");
        app().ensure_plugin_enabled("trovato_audit_log").await;
        let (a, b) = (seed_site("bg151a").await, seed_site("bg151b").await);
        let name = format!("notice_{}", suffix());
        let body = |text: &str| json!({ "body": text, "format": "filtered_html" });
        let on_b = put(
            b.tenant,
            &name,
            "custom_html",
            body("<p>Of B</p>"),
            json!({}),
        )
        .await;
        let on_network = put(
            DEFAULT_TENANT_ID,
            &name,
            "custom_html",
            body("<p>Net</p>"),
            json!({}),
        )
        .await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let visitor = Browser::anonymous(app(), &a.host);
        let of_b = Browser::anonymous(app(), &b.host);
        assert!(!shows(&visitor.page("/").await, &name));

        saved(
            &owner
                .save(
                    ADD,
                    &[
                        ("machine_name", Some(&name)),
                        ("label", Some("Notice")),
                        ("body", Some("<p>First words</p>")),
                    ],
                )
                .await,
        );
        let page = visitor.page("/").await;
        assert!(region(&page, "sidebar").contains("First words"), "{page}");
        assert!(owner.page(PATH).await.contains(&name));
        let tile = a.tile(&name).await;
        let edit = format!("{PATH}/{}/edit", tile.id);

        saved(
            &owner
                .save(&edit, &[("body", Some("<p>Second words</p>"))])
                .await,
        );
        let page = visitor.page("/").await;
        assert!(page.contains("Second words") && !page.contains("First words"));

        saved(
            &owner
                .save(&edit, &[("region", Some("content_bottom"))])
                .await,
        );
        let page = visitor.page("/").await;
        assert!(!shows(region(&page, "sidebar"), &name));
        assert!(region(&page, "content_bottom").contains("Second words"));

        saved(&owner.save(&edit, &[("status", None)]).await);
        assert!(!shows(&visitor.page("/").await, &name));
        assert_eq!(a.tile(&name).await.status, 0);
        saved(&owner.save(&edit, &[("status", Some("1"))]).await);
        assert!(shows(&visitor.page("/").await, &name));

        let page = of_b.page("/").await;
        assert!(page.contains("Of B") && !page.contains("Second words"));
        saved(&owner.delete(tile.id).await);
        assert!(!shows(&visitor.page("/").await, &name));
        assert!(row(a.tenant, &name).await.is_none());

        assert_eq!(stored(&b.tile(&name).await), stored(&on_b));
        assert_eq!(
            stored(&row(DEFAULT_TENANT_ID, &name).await.unwrap()),
            stored(&on_network)
        );
        assert!(of_b.page("/").await.contains("Of B"));

        // Each write is in the audit log under the owner's name.
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT action FROM audit_log WHERE entity_id = $1 AND user_id = $2 \
             ORDER BY action",
        )
        .bind(tile.id.to_string())
        .bind(a.owner)
        .fetch_all(&app().db)
        .await
        .expect("read the audit log");
        assert_eq!(actions, ["create", "delete", "update"]);
    });
}

/// An author, a moderator and a signed out visitor of A are refused every tile
/// page and tool, and so is the owner of another site.
#[test]
fn nobody_without_the_permission_reaches_a_tile() {
    run_test(async {
        let (a, b) = (seed_site("bg151deny").await, seed_site("bg151other").await);
        let tile = put(
            a.tenant,
            "kept",
            "custom_html",
            json!({ "body": "Kept", "format": "plain_text" }),
            json!({}),
        )
        .await;
        let author = a.person("author", site_roles::AUTHOR).await;
        let moderator = a.person("moderator", site_roles::MODERATOR).await;
        let pages = [
            PATH.to_string(),
            ADD.to_string(),
            format!("{PATH}/{}/edit", tile.id),
            format!("{PATH}/{}/delete", tile.id),
        ];
        for name in ["author", "moderator"] {
            let person = Browser::sign_in(app(), &a.host, name).await;
            for path in &pages {
                let read = person.get(path).await;
                assert_eq!(read.status, StatusCode::FORBIDDEN, "{name} {path}");
                if path != PATH {
                    let posted = person.post(path, "label=Mine".to_string()).await;
                    assert_eq!(posted.status, StatusCode::FORBIDDEN, "{name} {path}");
                }
            }
            assert!(!person.page("/").await.contains(&format!("href=\"{PATH}\"")));
        }
        let visitor = Browser::anonymous(app(), &a.host);
        for path in &pages {
            let mut answers = vec![visitor.get(path).await];
            if path != PATH {
                answers.push(visitor.post(path, "label=Mine".to_string()).await);
            }
            for answer in answers {
                assert!(
                    answer.status.is_redirection() || answer.status.is_client_error(),
                    "{path}: {}",
                    answer.status
                );
                assert!(!answer.body.contains("Label of kept"), "{path}");
            }
        }
        for (who, principal) in [
            ("author", Principal::session(author)),
            ("moderator", Principal::session(moderator)),
            ("a visitor", Principal::anonymous()),
            ("B's owner", Principal::session(b.owner)),
        ] {
            for (tool, input) in every_tool(tile.id) {
                let answer = call(a.tenant, &principal, Channel::Form, tool, input).await;
                assert!(
                    matches!(
                        answer,
                        Err(ToolError::Forbidden { .. } | ToolError::Unauthenticated)
                    ),
                    "{who} {tool}: {answer:?}"
                );
            }
        }
        assert_eq!(stored(&a.tile("kept").await), stored(&tile));
        assert_eq!(count(a.tenant).await, 1);
    });
}

/// One call of each tile tool, those that name a tile naming `id`.
fn every_tool(id: Uuid) -> Vec<(&'static str, Value)> {
    vec![
        ("tile_list", json!({})),
        (
            "tile_create",
            json!({
                "machine_name": "mine", "label": "Mine", "region": "sidebar",
                "tile_type": "search_form",
            }),
        ),
        ("tile_get", json!({ "id": id })),
        ("tile_update", json!({ "id": id, "label": "Mine" })),
        ("tile_delete", json!({ "id": id })),
    ]
}

/// B's tile, the network's tile and an id nothing has are one answer to the
/// owner of A, on every page and in every tool, and none of them changes.
#[test]
fn a_tile_of_elsewhere_answers_as_one_that_does_not_exist() {
    run_test(async {
        let (a, b) = (seed_site("bg151here").await, seed_site("bg151there").await);
        let name = format!("foreign_{}", suffix());
        let config = json!({ "body": "Foreign", "format": "plain_text" });
        let of_b = put(b.tenant, &name, "custom_html", config.clone(), json!({})).await;
        let of_network = put(DEFAULT_TENANT_ID, &name, "custom_html", config, json!({})).await;
        let own = put(a.tenant, "own", "search_form", json!({}), json!({})).await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let edit_form = owner.page(&format!("{PATH}/{}/edit", own.id)).await;
        let delete_form = owner.page(&format!("{PATH}/{}/delete", own.id)).await;

        let nothing = Uuid::now_v7();
        let mut answers = Vec::new();
        for id in [nothing, of_b.id, of_network.id] {
            let mut seen = Vec::new();
            for (verb, form, form_id) in [
                ("edit", &edit_form, FORM),
                ("delete", &delete_form, DELETE_FORM),
            ] {
                let path = format!("{PATH}/{id}/{verb}");
                let read = owner.get(&path).await;
                let posted = owner.post(&path, filled(form, form_id, &[])).await;
                for answer in [read, posted] {
                    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
                    assert!(!answer.body.contains(&name) && !answer.body.contains("Foreign"));
                    seen.push(plain(&answer.body, id));
                }
            }
            for (tool, input) in every_tool(id).into_iter().skip(2) {
                let refused = a.tool(a.owner, tool, input).await.expect_err(tool);
                assert!(
                    matches!(refused, ToolError::NotFound { .. }),
                    "{tool}: {refused:?}"
                );
                seen.push(plain(&format!("{refused:?}"), id));
            }
            answers.push(seen);
        }
        assert_eq!(answers[0], answers[1], "B's tile");
        assert_eq!(answers[0], answers[2], "the network's tile");

        let listed = a.tool(a.owner, "tile_list", json!({})).await.expect("list");
        let listed: Vec<&str> = listed["tiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tile| tile["machine_name"].as_str().unwrap())
            .filter(|name| !name.ends_with("_menu") || *name == "main_menu")
            .collect();
        assert_eq!(listed, ["main_menu", "own"]);
        assert_eq!(stored(&b.tile(&name).await), stored(&of_b));
        assert_eq!(
            stored(&row(DEFAULT_TENANT_ID, &name).await.unwrap()),
            stored(&of_network)
        );
    });
}

/// An answer without what differs between any two requests: the id asked for
/// and the page's one time values.
fn plain(body: &str, id: Uuid) -> String {
    let mut out = body.replace(&id.to_string(), "ID");
    for marker in [
        "nonce=\"",
        "name=\"csrf-token\" content=\"",
        "name=\"_token\" value=\"",
    ] {
        out = out
            .split(marker)
            .enumerate()
            .map(|(i, part)| match part.split_once('"') {
                Some((_, rest)) if i > 0 => format!("{marker}\"{rest}"),
                _ => part.to_string(),
            })
            .collect();
    }
    out
}

/// A bad value is refused beside its field, on the screen and in the tool,
/// and nothing is stored. A name only another site uses is free here, and a
/// gather only another site has is refused as one that does not exist.
#[test]
fn a_bad_value_is_refused_at_its_field_and_stores_nothing() {
    run_test(async {
        let (a, b) = (seed_site("bg151bad").await, seed_site("bg151free").await);
        put(a.tenant, "taken", "search_form", json!({}), json!({})).await;
        put(b.tenant, "only_on_b", "search_form", json!({}), json!({})).await;
        let of_b = gather_on(b.tenant, "Only B's").await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let base = [("machine_name", Some("fresh")), ("label", Some("Fresh"))];
        let nowhere = format!("nowhere_{}", suffix());

        let mut gather_refusals = Vec::new();
        for (field, changes, input) in [
            (
                "format",
                vec![("format", Some("full_html"))],
                json!({ "body": "x", "format": "full_html" }),
            ),
            (
                "region",
                vec![("region", Some("no_such_region"))],
                json!({ "region": "no_such_region" }),
            ),
            (
                "tile_type",
                vec![("tile_type", Some("no_such_type"))],
                json!({ "tile_type": "no_such_type" }),
            ),
            (
                "query_id",
                vec![
                    ("tile_type", Some("gather_query")),
                    ("query_id", Some(nowhere.as_str())),
                ],
                json!({ "tile_type": "gather_query", "query_id": nowhere }),
            ),
            (
                "query_id",
                vec![
                    ("tile_type", Some("gather_query")),
                    ("query_id", Some(of_b.as_str())),
                ],
                json!({ "tile_type": "gather_query", "query_id": of_b }),
            ),
            (
                "menu_name",
                vec![
                    ("tile_type", Some("menu")),
                    ("menu_name", Some("no_such_menu")),
                ],
                json!({ "tile_type": "menu", "menu_name": "no_such_menu" }),
            ),
            (
                "item_types",
                vec![("item_types[]", Some("no_such_type"))],
                json!({ "item_types": ["no_such_type"] }),
            ),
            (
                "machine_name",
                vec![("machine_name", Some("taken"))],
                json!({ "machine_name": "taken" }),
            ),
        ] {
            let mut sent = base.to_vec();
            sent.retain(|(name, _)| !changes.iter().any(|(changed, _)| changed == name));
            sent.extend(changes);
            let refused = owner.save(ADD, &sent).await;
            assert_ne!(refused.status, StatusCode::SEE_OTHER, "{field}");
            let at_field = error_at(&refused.body, field).to_string();

            let mut all = json!({
                "machine_name": "fresh", "label": "Fresh", "region": "sidebar",
                "tile_type": "custom_html",
            });
            for (key, value) in input.as_object().unwrap() {
                all[key] = value.clone();
            }
            match a.tool(a.owner, "tile_create", all).await {
                Err(ToolError::InvalidInput { pointer, message }) => {
                    assert_eq!(pointer, format!("/{field}"), "{message}");
                    if field == "query_id" {
                        gather_refusals.push((at_field, message));
                    }
                }
                other => panic!("{field}: {other:?}"),
            }
            assert_eq!(count(a.tenant).await, 1, "{field}");
        }
        assert_eq!(gather_refusals[0], gather_refusals[1]);

        // Every problem at once, each at its own field.
        let refused = owner
            .save(
                ADD,
                &[
                    ("machine_name", Some("taken")),
                    ("region", Some("no_such_region")),
                ],
            )
            .await;
        for field in ["machine_name", "label", "region"] {
            error_at(&refused.body, field);
        }

        saved(
            &owner
                .save(
                    ADD,
                    &[("machine_name", Some("only_on_b")), ("label", Some("Free"))],
                )
                .await,
        );
        assert_eq!(count(a.tenant).await, 2);
    });
}

/// The form offers what this site has: its own text formats among those the
/// person may use, which for its owner is every one, its own gathers and the shared ones by label and id, never
/// another site's.
#[test]
fn the_form_offers_what_the_site_has() {
    run_test(async {
        let (a, b) = (seed_site("bg151offer").await, seed_site("bg151hide").await);
        let own = gather_on(a.tenant, "A's newest").await;
        let shared = gather_on(DEFAULT_TENANT_ID, "Everyone's newest").await;
        let hidden = gather_on(b.tenant, "B's newest").await;
        let mark = suffix();
        let format = TextFormat {
            format: format!("house_{mark}"),
            name: "House style".to_string(),
            weight: 0,
            filter: FilterKind::Escape,
            allowed_tags: vec![],
            allowed_attributes: Default::default(),
            convert_newlines: false,
            convert_urls: false,
        };
        tenant_scope::scope(scope_of(a.tenant), text_format::save(&app().db, &format))
            .await
            .expect("save A's format");
        text_format::changed(&app().db).await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let formats = |html: &str| -> BTreeSet<String> {
            options_of(html, "format")
                .into_iter()
                .map(|(v, _)| v)
                .collect()
        };
        // Someone who lists what the owner role lists and is not an owner.
        site_roles::add_role(
            &app().db,
            &a.machine,
            "deputy",
            site_roles::OWNER_PERMISSIONS,
        )
        .await
        .expect("a role to compare with");
        a.person("deputy", "deputy").await;
        let deputy = Browser::sign_in(app(), &a.host, "deputy").await;
        // What each may use, and not what no site role may: the network's
        // unfiltered format. A new one of the site's own is the owner's at
        // once, and nobody else's until it is given.
        for (browser, new) in [(&owner, true), (&deputy, false)] {
            let html = browser.page(ADD).await;
            for (offered, name) in [
                (true, "filtered_html"),
                (true, "plain_text"),
                (false, "full_html"),
                (new, format.format.as_str()),
            ] {
                assert_eq!(formats(&html).contains(name), offered, "{name}");
            }
        }
        site_roles::add_role(
            &app().db,
            &a.machine,
            "deputy",
            &[&format!("use {}", format.format)],
        )
        .await
        .expect("let the deputy use it");
        app().state.permissions().clear_local_tenant(a.tenant);
        let html = deputy.page(ADD).await;
        assert!(formats(&html).contains(&format.format));
        assert!(
            options_of(&html, "format").contains(&(format.format.clone(), "House style".into()))
        );

        let gathers = options_of(&html, "query_id");
        for (id, label) in [(&own, "A's newest"), (&shared, "Everyone's newest")] {
            let (_, shown) = gathers
                .iter()
                .find(|(value, _)| value == id)
                .unwrap_or_else(|| panic!("{label} is not offered: {gathers:?}"));
            assert!(
                shown.contains(label) && shown.contains(id.as_str()),
                "{shown}"
            );
        }
        assert!(!html.contains(&hidden) && !html.contains("B's newest"));
        let menus = options_of(&html, "menu_name");
        assert!(menus.iter().any(|(value, _)| value == "main"), "{menus:?}");

        saved(
            &owner
                .save(
                    ADD,
                    &[
                        ("machine_name", Some("newest")),
                        ("label", Some("Newest")),
                        ("tile_type", Some("gather_query")),
                        ("query_id", Some(&own)),
                        ("item_types[]", Some("page")),
                    ],
                )
                .await,
        );
        let tile = a.tile("newest").await;
        assert_eq!(tile.config, json!({ "query_id": own, "items": 5 }));
        assert_eq!(tile.visibility, json!({ "item_types": ["page"] }));
    });
}

/// A stored value no longer on offer stays selected and marked, and saving
/// the form as it is shown keeps the tile as it is.
#[test]
fn a_stored_value_no_longer_offered_is_kept() {
    run_test(async {
        let a = seed_site("bg151stale").await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        // A tile type every site has, which the form does not offer.
        let own = format!("gone_kind_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let (db, kind) = (app().db.clone(), own.clone());
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(&kind).execute(&db).await;
            }
        });
        trovato_kernel::models::ItemType::create(
            &app().db,
            trovato_kernel::models::CreateItemType {
                type_name: own.clone(),
                label: own.clone(),
                description: None,
                has_title: Some(true),
                title_label: None,
                plugin: "core".to_string(),
                settings: Some(json!({
                    "has_page": false, "tile": { "renderer": "text" },
                    "fields": [{ "field_name": "body", "field_type": "TextLong", "label": "Body",
                                 "required": false, "cardinality": 1, "settings": {} }],
                })),
                kind: "tile".to_string(),
            },
        )
        .await
        .expect("a tile type every site has");
        common::ship_type(&app().db, &own).await;
        for (name, kind, config, visibility, field, value) in [
            (
                "old_gather",
                "gather_query",
                json!({ "query_id": "gone_gather" }),
                json!({}),
                "query_id",
                "gone_gather",
            ),
            (
                "old_menu",
                "menu",
                json!({ "menu_name": "gone_menu" }),
                json!({}),
                "menu_name",
                "gone_menu",
            ),
            (
                "old_type",
                own.as_str(),
                json!({ "body": "<p>Kept</p>" }),
                json!({ "item_types": ["gone_type"] }),
                "tile_type",
                own.as_str(),
            ),
        ] {
            let tile = put(a.tenant, name, kind, config, visibility).await;
            // The database gives the menu a tile shows a record (BG100).
            sqlx::query("DELETE FROM menu WHERE tenant_id = $1 AND name = 'gone_menu'")
                .bind(a.tenant)
                .execute(&app().db)
                .await
                .unwrap();
            let edit = format!("{PATH}/{}/edit", tile.id);
            let html = owner.page(&edit).await;
            let (_, label) = options_of(&html, field)
                .into_iter()
                .find(|(offered, _)| offered == value)
                .unwrap_or_else(|| panic!("{value} is not offered"));
            assert!(label.contains("(not"), "{label}");
            saved(&owner.save(&edit, &[]).await);
            assert_eq!(stored(&a.tile(name).await), stored(&tile), "{name}");
            saved(&owner.save(&edit, &[("weight", Some("9"))]).await);
            assert_eq!(
                stored(&a.tile(name).await),
                with(&tile, "weight", json!(9)),
                "{name}"
            );
        }
    });
}

/// A tile whose text format the owner may not use: everything else about it
/// is theirs to change, and its body and format are shown read only and kept.
#[test]
fn a_tile_in_a_format_the_owner_may_not_use_keeps_its_body() {
    run_test(async {
        let a = seed_site("bg151lock").await;
        let tile = put(
            a.tenant,
            "banner",
            "custom_html",
            json!({ "body": "<div onclick=\"x()\">Banner</div>\n", "format": "full_html" }),
            json!({}),
        )
        .await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let edit = format!("{PATH}/{}/edit", tile.id);
        let html = owner.page(&edit).await;
        assert!(field_tag(&html, "body").contains("readonly"));
        assert!(html.contains("Banner"));
        assert!(flag(field_tag(&html, "format"), "disabled"));

        saved(
            &owner
                .save(&edit, &[("region", Some("content_bottom"))])
                .await,
        );
        let moved = a.tile("banner").await;
        assert_eq!(
            stored(&moved),
            with(&tile, "region", json!("content_bottom"))
        );

        let id = tile.id;
        for (changes, input, field) in [
            (
                vec![("body", Some("<p>Mine</p>"))],
                json!({ "id": id, "body": "<p>Mine</p>" }),
                "body",
            ),
            (
                vec![("format", Some("filtered_html"))],
                json!({ "id": id, "format": "filtered_html" }),
                "format",
            ),
            (
                vec![("body", Some("<p>Mine</p>")), ("format", Some("full_html"))],
                json!({ "id": id, "body": "<p>Mine</p>", "format": "full_html" }),
                "body",
            ),
            (
                vec![("tile_type", Some("search_form"))],
                json!({ "id": id, "tile_type": "search_form" }),
                "tile_type",
            ),
        ] {
            let refused = owner.save(&edit, &changes).await;
            assert_ne!(refused.status, StatusCode::SEE_OTHER, "{field}");
            error_at(&refused.body, field);
            let refused = a.tool(a.owner, "tile_update", input).await;
            assert!(
                matches!(&refused, Err(ToolError::InvalidInput { pointer, .. })
                    if pointer == &format!("/{field}")),
                "{field}: {refused:?}"
            );
            assert_eq!(stored(&a.tile("banner").await), stored(&moved), "{field}");
        }
        // A tile of the owner's own format cannot be turned into one of it.
        let mine = put(
            a.tenant,
            "mine",
            "custom_html",
            json!({ "body": "Mine", "format": "filtered_html" }),
            json!({}),
        )
        .await;
        let refused = owner
            .save(
                &format!("{PATH}/{}/edit", mine.id),
                &[("format", Some("full_html"))],
            )
            .await;
        error_at(&refused.body, "format");
        assert_eq!(stored(&a.tile("mine").await), stored(&mine));
    });
}

/// Saving a tile changes only the field that was edited: every setting and
/// visibility rule the form has no field for is kept, until the type changes.
#[test]
fn what_the_form_does_not_show_is_kept() {
    run_test(async {
        let a = seed_site("bg151keep").await;
        let query_id = gather_on(a.tenant, "Kept").await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let config = json!({
            "query_id": query_id,
            "items": 3,
            "spread": { "name": "grid", "settings": { "columns": { "base": 3 } } },
            "row": { "lens": "card" },
            "offset": 2,
        });
        let rules = json!({
            "paths": ["/", "/about*"],
            "roles": ["authenticated"],
            "audience": "authenticated",
        });
        let laid_out = put(
            a.tenant,
            "laid_out",
            "gather_query",
            config.clone(),
            json!({}),
        )
        .await;
        let ruled = put(a.tenant, "ruled", "search_form", json!({}), rules.clone()).await;
        let edit = |tile: &Tile| format!("{PATH}/{}/edit", tile.id);

        saved(&owner.save(&edit(&laid_out), &[("items", Some("4"))]).await);
        let mut expected = config.clone();
        expected["items"] = json!(4);
        assert_eq!(
            stored(&a.tile("laid_out").await),
            with(&laid_out, "config", expected.clone())
        );
        a.tool(
            a.owner,
            "tile_update",
            json!({ "id": laid_out.id, "items": 6 }),
        )
        .await
        .expect("the tool saves");
        expected["items"] = json!(6);
        assert_eq!(a.tile("laid_out").await.config, expected);

        saved(
            &owner
                .save(&edit(&ruled), &[("label", Some("Find it"))])
                .await,
        );
        assert_eq!(
            stored(&a.tile("ruled").await),
            with(&ruled, "label", json!("Find it"))
        );
        saved(&owner.save(&edit(&ruled), &[("audience", Some(""))]).await);
        let mut open = rules;
        open.as_object_mut().unwrap().remove("audience");
        assert_eq!(a.tile("ruled").await.visibility, open);

        // Another type starts afresh, and keeps the visibility rules.
        saved(
            &owner
                .save(
                    &edit(&laid_out),
                    &[("tile_type", Some("menu")), ("menu_name", Some("main"))],
                )
                .await,
        );
        assert_eq!(
            a.tile("laid_out").await.config,
            json!({ "menu_name": "main" })
        );
    });
}

/// A tile the theme placed and the owner deleted does not come back when the
/// site's theme is saved again or changed, and one they turned off stays off.
#[test]
fn a_default_tile_the_owner_removed_stays_removed() {
    run_test(async {
        // The theme keys are shared with the other theme test binaries.
        common::hold_across_processes(&app().db, "theme_test:site_config_theme_keys").await;
        registry::load_active(&app().db, app().state.theme()).await;
        let a = seed_site("bg151theme").await;
        let use_theme = |theme: &'static str| {
            choice::write(
                &app().db,
                app().state.theme(),
                a.tenant,
                Writer::NetworkAdmin,
                "theme_default",
                json!(theme),
            )
        };
        use_theme("handbook").await.expect("use the theme");
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        saved(&owner.delete(a.tile("docs_tree").await.id).await);
        let pager = a.tile("docs_pager").await;
        saved(
            &owner
                .save(&format!("{PATH}/{}/edit", pager.id), &[("status", None)])
                .await,
        );
        for theme in ["handbook", "stock", "handbook"] {
            use_theme(theme).await.expect("save the theme");
        }
        assert!(row(a.tenant, "docs_tree").await.is_none());
        assert_eq!(
            stored(&a.tile("docs_pager").await),
            with(&pager, "status", json!(0))
        );
        assert!(row(a.tenant, "docs_contents").await.is_some());
    });
}

/// The same changes through the screen on one site and the tools on another
/// store the same rows.
#[test]
fn the_screen_and_the_tools_store_the_same_row() {
    run_test(async {
        let (a, b) = (seed_site("bg151screen").await, seed_site("bg151tool").await);
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let query_id = gather_on(DEFAULT_TENANT_ID, "Shared").await;
        saved(
            &owner
                .save(
                    ADD,
                    &[
                        ("machine_name", Some("about")),
                        ("label", Some("  About us ")),
                        ("region", Some("footer_top")),
                        ("body", Some("<p>One</p>\r\n<p>Two</p>")),
                        ("weight", Some("-4")),
                        ("audience", Some("anonymous")),
                        ("item_types[]", Some("page")),
                    ],
                )
                .await,
        );
        let made = b
            .tool(
                b.owner,
                "tile_create",
                json!({
                    "machine_name": "about", "label": "  About us ", "region": "footer_top",
                    "tile_type": "custom_html", "body": "<p>One</p>\n<p>Two</p>",
                    "format": "filtered_html", "weight": -4, "audience": "anonymous",
                    "item_types": ["page"],
                }),
            )
            .await
            .expect("the tool adds");
        assert_eq!(
            stored(&a.tile("about").await),
            stored(&b.tile("about").await)
        );
        assert_eq!(a.tile("about").await.label, "About us");
        assert_eq!(made["id"], json!(b.tile("about").await.id));

        let edit = format!("{PATH}/{}/edit", a.tile("about").await.id);
        saved(
            &owner
                .save(
                    &edit,
                    &[
                        ("tile_type", Some("gather_query")),
                        ("query_id", Some(&query_id)),
                        ("items", Some("7")),
                        ("route_args", Some("1")),
                        ("audience", Some("")),
                        ("status", None),
                    ],
                )
                .await,
        );
        b.tool(
            b.owner,
            "tile_update",
            json!({
                "id": made["id"], "tile_type": "gather_query", "query_id": query_id,
                "items": 7, "route_args": true, "audience": "", "active": false,
            }),
        )
        .await
        .expect("the tool changes");
        assert_eq!(
            stored(&a.tile("about").await),
            stored(&b.tile("about").await)
        );

        let read = b
            .tool(b.owner, "tile_get", json!({ "id": made["id"] }))
            .await
            .expect("read");
        assert_eq!(read["active"], json!(false));
        assert_eq!(read["config"], b.tile("about").await.config);
        b.tool(b.owner, "tile_delete", json!({ "id": made["id"] }))
            .await
            .expect("the tool deletes");
        assert!(row(b.tenant, "about").await.is_none());
    });
}

/// Over MCP an owner's agent is offered the five tools, reads at once, and its
/// write waits as a proposal; one that could never be applied is refused.
#[test]
fn an_owners_agent_reads_and_proposes_over_mcp() {
    run_test(async {
        let a = seed_site("bg151mcp").await;
        let (token, _) = ApiToken::create(&app().db, a.owner, "agent", &TokenGrant::full())
            .await
            .expect("mint a token");
        let agent = Principal::api_token(a.owner, token.id);
        let offered = tenant_scope::scope(scope_of(a.tenant), tools::catalog(&app().state, &agent))
            .await
            .expect("the catalog");
        let offered = serde_json::to_value(&offered).unwrap().to_string();
        for (tool, _) in every_tool(Uuid::nil()) {
            assert!(offered.contains(&format!("\"{tool}\"")), "{tool}");
        }
        let read = call(a.tenant, &agent, Channel::Mcp, "tile_list", json!({})).await;
        assert!(matches!(read, Ok(Invoked::Output(_))), "{read:?}");
        let mut input = json!({
            "machine_name": "agents", "label": "Agent's", "region": "sidebar",
            "tile_type": "custom_html", "body": "Hello", "format": "plain_text",
        });
        let answer = call(a.tenant, &agent, Channel::Mcp, "tile_create", input.clone()).await;
        match answer {
            Ok(Invoked::Proposal(receipt)) => {
                let receipt = serde_json::to_value(&receipt).unwrap().to_string();
                assert!(receipt.contains("Agent's"), "{receipt}");
            }
            other => panic!("not a proposal: {other:?}"),
        }
        assert_eq!(count(a.tenant).await, 0);
        input["format"] = json!("full_html");
        let refused = call(a.tenant, &agent, Channel::Mcp, "tile_create", input).await;
        assert!(
            matches!(refused, Err(ToolError::InvalidInput { .. })),
            "{refused:?}"
        );
    });
}

/// The network's administrator keeps the screens on the network's host, with
/// every text format, and is refused a name already used there.
#[test]
fn the_networks_form_keeps_every_format_and_refuses_a_second_name() {
    run_test(async {
        let admin = network_admin().await;
        let name = format!("net_{}", suffix());
        let made = put(
            DEFAULT_TENANT_ID,
            &format!("{name}_first"),
            "search_form",
            json!({}),
            json!({}),
        )
        .await;
        let html = admin.page(ADD).await;
        assert!(
            options_of(&html, "format")
                .iter()
                .any(|(value, _)| value == "full_html")
        );
        let refused = admin
            .save(
                ADD,
                &[
                    ("machine_name", Some(&made.machine_name)),
                    ("label", Some("Second")),
                    ("status", None),
                ],
            )
            .await;
        error_at(&refused.body, "machine_name");
        let (db, cleanup) = (app().db.clone(), name.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query(common::tiles::REMOVE_NAMED)
                .bind(cleanup)
                .execute(&db)
                .await;
        });
        saved(
            &admin
                .save(
                    ADD,
                    &[
                        ("machine_name", Some(&name)),
                        ("label", Some("First")),
                        ("body", Some("<b>Bold</b>")),
                        ("format", Some("full_html")),
                        ("status", None),
                    ],
                )
                .await,
        );
        let tile = row(DEFAULT_TENANT_ID, &name).await.expect("stored");
        assert_eq!(
            tile.config,
            json!({ "body": "<b>Bold</b>", "format": "full_html" })
        );
        saved(&admin.delete(tile.id).await);
        assert!(row(DEFAULT_TENANT_ID, &name).await.is_none());
    });
}

/// Two saves of one new name at once make one tile.
#[test]
fn two_adds_of_one_name_at_once_store_one_tile() {
    run_test(async {
        let a = seed_site("bg151race").await;
        let input = json!({
            "machine_name": "raced", "label": "Raced", "region": "sidebar",
            "tile_type": "search_form",
        });
        let (one, two) = tokio::join!(
            a.tool(a.owner, "tile_create", input.clone()),
            a.tool(a.owner, "tile_create", input.clone()),
        );
        assert_eq!(
            [&one, &two].iter().filter(|made| made.is_ok()).count(),
            1,
            "{one:?} {two:?}"
        );
        assert_eq!(count(a.tenant).await, 1);
    });
}

/// The migration gives the permission to the `owner` role of every site there
/// is, and to no other role: not a site's other roles, not a network role
/// called owner.
#[test]
fn the_migration_reaches_every_sites_owner_and_nobody_else() {
    run_test(async {
        let app = app();
        let dir = common::project_root().join("crates/kernel/migrations");
        let file = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().ends_with(MIGRATION))
            .expect("the migration exists");
        let sql = std::fs::read_to_string(file).unwrap();
        // On one transaction, rolled back.
        let mut tx = app.db.begin().await.expect("begin");
        let mut expected = BTreeSet::new();
        let mut made = Vec::new();
        let sites = [Uuid::now_v7(), Uuid::now_v7()];
        for site in sites {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(site)
                .bind(format!("bg151-upgrade-{}", site.simple()))
                .execute(&mut *tx)
                .await
                .expect("a site made before the upgrade");
        }
        for (tenant, local) in [
            (sites[0], "owner"),
            (sites[0], "author"),
            (sites[0], "moderator"),
            (sites[0], "co_owner"),
            (sites[1], "owner"),
            (DEFAULT_TENANT_ID, "owner"),
        ] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO roles (id, name, tenant_id, local_name) VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(format!("bg151-{local}-{}", id.simple()))
            .bind(tenant)
            .bind(local)
            .execute(&mut *tx)
            .await
            .expect("a role");
            made.push(id);
            if tenant != DEFAULT_TENANT_ID && local == "owner" {
                expected.insert(id);
            }
        }
        // Inside this transaction `roles` is a temporary table of these roles
        // alone, so the migration neither touches nor races the roles of
        // other tests' sites.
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
        assert_eq!(held.into_iter().collect::<BTreeSet<_>>(), expected);

        // A new site's roles are seeded the same way.
        let a = seed_site("bg151seed").await;
        let holders: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name FROM roles r \
             JOIN role_permissions p ON p.role_id = r.id \
             WHERE r.tenant_id = $1 AND p.permission = $2",
        )
        .bind(a.tenant)
        .bind(PERMISSION)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(holders, ["owner"]);
    });
}

/// The owner finds the tiles in the menu and in admin search; an author finds
/// neither.
#[test]
fn the_menu_and_the_search_lead_an_owner_to_the_tiles() {
    run_test(async {
        let a = seed_site("bg151nav").await;
        a.person("author", site_roles::AUTHOR).await;
        let owner = Browser::sign_in(app(), &a.host, "owner").await;
        let link = format!("href=\"{PATH}\"");
        assert!(unescape(&owner.page("/admin").await).contains(&link));
        let found = unescape(&owner.page("/admin/search?q=tiles").await);
        assert!(found.contains(&link), "{found}");
        let author = Browser::sign_in(app(), &a.host, "author").await;
        for path in ["/", "/admin", "/admin/search?q=tiles"] {
            assert!(
                !unescape(&author.get(path).await.body).contains(&link),
                "{path}"
            );
        }
    });
}
