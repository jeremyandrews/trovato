#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every site has its own item types (hosted tenancy part S5,
//! `docs/design/hosted-tenancy.md`, "What S5 built").
//!
//! A site reads its own types and the catalogue, its own first; the main site
//! reads its templates too. The first edit of a catalogue type gives the site
//! a copy, which keeps the type's kind, still takes what a plugin declares
//! later, and can be put back as shipped. No other site sees any of it.
//!
//! The tests of running sites share one `host` mode app on a scratch database
//! of this file's own, because they edit types on the main site too; those of
//! a start have a database each. Requires Postgres and Redis.

mod common;

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::content::comment_kind::NewComment;
use trovato_kernel::content::menu_link_kind::NewMenuLink;
use trovato_kernel::content::tag_kind::NewTag;
use trovato_kernel::group::{GroupContentType, GroupType, GroupVisibility};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, CreateItemType, ItemType, User};
use trovato_kernel::services::{site_roles, site_templates, tenant_service};
use trovato_kernel::stage::review::resolution_from;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Mode, Principal};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s5-test.invalid";
const BASE_DOMAIN: &str = "bg57s5-test.invalid";
const PASSWORD: &str = "test-password-123";

// ---------------------------------------------------------------------------
// The app, its sites and their types
// ---------------------------------------------------------------------------

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg57s5_app").await;
                let url = db.url();
                db.drop_at_exit();
                TestApp::with_rate_limits(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 10;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.site_url = format!("https://{NETWORK_HOST}");
                })
                .await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A type name no other test uses.
fn type_name(what: &str) -> String {
    format!("{what}_{}", suffix())
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// The main site, as [`Site`].
fn main_site() -> Site {
    Site {
        host: NETWORK_HOST.to_string(),
        tenant: DEFAULT_TENANT_ID,
        machine: "default".to_string(),
        owner: Uuid::nil(),
    }
}

/// A site made through the production service, owned by its own `owner`.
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
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host,
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

fn text_field(name: &str, label: &str) -> Value {
    json!({
        "field_name": name, "field_type": { "Text": { "max_length": null } },
        "label": label, "required": false, "cardinality": 1, "settings": {},
        "personal_data": false,
    })
}

/// A type of `kind` as a plugin's migration seeds one: the catalogue's.
async fn shipped(pool: &PgPool, name: &str, label: &str, kind: &str, settings: Value) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
         VALUES ($1, $2, 'As shipped', true, 'Title', 'trovato_probe', $3, $4) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(name)
    .bind(label)
    .bind(settings)
    .bind(kind)
    .execute(pool)
    .await
    .expect("seed a catalogue type");
}

/// [`shipped`] on the shared app, known to it.
async fn shipped_content(name: &str, label: &str) {
    shipped(
        &app().db,
        name,
        label,
        "content",
        json!({ "fields": [text_field("body_words", "Words")] }),
    )
    .await;
    app()
        .state
        .content_types()
        .reload_from_db()
        .await
        .expect("read the types again");
}

/// What `site` reads as `name`: the label and the fields' names, from the
/// registry, which the database's answer must equal.
async fn reads(site: &Site, name: &str) -> Option<(String, Vec<String>)> {
    let name = name.to_string();
    tenant_scope::scope(scope_of(site.tenant), async move {
        let names = |fields: Vec<Value>| -> Vec<String> {
            fields
                .iter()
                .map(|f| f["field_name"].as_str().unwrap_or_default().to_string())
                .collect()
        };
        let cached = app().state.content_types().get(&name).map(|t| {
            (
                t.label,
                t.fields
                    .into_iter()
                    .map(|f| f.field_name)
                    .collect::<Vec<_>>(),
            )
        });
        let stored = ItemType::find_by_type(&app().db, &name)
            .await
            .expect("look the type up")
            .map(|t| {
                let fields = t.settings["fields"].as_array().cloned().unwrap_or_default();
                (t.label, names(fields))
            });
        assert_eq!(
            cached, stored,
            "the cache and the database disagree on {name}"
        );
        cached
    })
    .await
}

/// `site`'s owner changes `name`: its label, and a field of their own.
async fn change(site: &Site, name: &str, label: &str, field: &str) {
    let types = app().state.content_types();
    tenant_scope::scope(scope_of(site.tenant), async {
        types
            .update(name, label, Some("changed"), json!({}))
            .await
            .unwrap_or_else(|e| panic!("{} changes {name}: {e:#}", site.machine));
        types
            .add_field(name, field, field, "text")
            .await
            .unwrap_or_else(|e| panic!("{} adds a field to {name}: {e:#}", site.machine));
    })
    .await;
}

async fn make_item(site: &Site, kind: &str, title: &str, fields: Value) -> anyhow::Result<Uuid> {
    let input = CreateItem {
        item_type: kind.to_string(),
        title: title.to_string(),
        author_id: site.owner,
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(fields),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    tenant_scope::scope(
        scope_of(site.tenant),
        app().state.items().create(input, &admin()),
    )
    .await
    .map(|i| i.id)
}

/// The ids of `site`'s items a visitor finds by `words`.
async fn found(site: &Site, words: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM item WHERE tenant_id = $1 \
           AND search_vector @@ plainto_tsquery('english', $2) ORDER BY id",
    )
    .bind(site.tenant)
    .bind(words)
    .fetch_all(&app().db)
    .await
    .expect("search")
}

async fn has_row(tenant: Uuid, name: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM site_item_type WHERE tenant_id = $1 AND type = $2)",
    )
    .bind(tenant)
    .bind(name)
    .fetch_one(&app().db)
    .await
    .unwrap()
}

// ---------------------------------------------------------------------------
// Somebody at a browser
// ---------------------------------------------------------------------------

struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    /// The owner of `site` signed in, or an administrator on the main site.
    async fn owner_of(site: &Site) -> Self {
        let name = if site.tenant == DEFAULT_TENANT_ID {
            let name = format!("bg57s5_admin_{}", suffix());
            app()
                .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
                .await;
            name
        } else {
            "owner".to_string()
        };
        let mut browser = Self {
            host: site.host.clone(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        };
        let response = app()
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, &browser.host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &browser.ip)
                    .body(Body::from(
                        json!({ "username": name, "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "sign {name} in");
        browser.cookies = extract_cookies(&response);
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
            .unwrap();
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

    /// Open `path` and post its form `form` back to it with `fields`.
    async fn submit(&self, path: &str, form: &str, fields: &str) -> (StatusCode, String) {
        let mut body = form_fields(&self.page(path).await, form);
        body.push('&');
        body.push_str(fields);
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// A site's own types beside the catalogue's
// ---------------------------------------------------------------------------

/// Two sites and the main site each change one shipped type: each reads its
/// own in its registry, its lists, its forms and its tools, and a site that
/// changed nothing reads it as shipped, which is what the row still holds.
#[test]
fn each_site_changes_a_shipped_type_for_itself_alone() {
    run_test(async {
        let (a, b, untouched) = (
            seed_site("s5a").await,
            seed_site("s5b").await,
            seed_site("s5c").await,
        );
        let network = main_site();
        let name = type_name("leaflet");
        shipped_content(&name, "Leaflet").await;

        change(&a, &name, "Flyer of A", "a_words").await;
        change(&b, &name, "Flyer of B", "b_words").await;
        change(&network, &name, "Flyer of the main site", "main_words").await;

        let expected = [
            (&a, "Flyer of A", Some("a_words")),
            (&b, "Flyer of B", Some("b_words")),
            (&network, "Flyer of the main site", Some("main_words")),
            (&untouched, "Leaflet", None),
        ];
        for reload in [false, true] {
            if reload {
                app().state.content_types().reload_from_db().await.unwrap();
            }
            for (site, label, field) in &expected {
                let mut fields = vec!["body_words".to_string()];
                fields.extend(field.map(str::to_string));
                assert_eq!(
                    reads(site, &name).await,
                    Some(((*label).to_string(), fields)),
                    "{} after reload: {reload}",
                    site.machine
                );
            }
        }
        // The catalogue's row is as shipped.
        let row: (String, Value) = sqlx::query_as(
            "SELECT label::text, settings -> 'fields' FROM item_type WHERE type = $1",
        )
        .bind(&name)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(row.0, "Leaflet");
        assert_eq!(row.1.as_array().unwrap().len(), 1);

        for (site, label, field) in &expected {
            // Each list shows the name once.
            let (listed, stored) = tenant_scope::scope(scope_of(site.tenant), async {
                let of = |names: Vec<(String, String)>| -> Vec<String> {
                    names
                        .into_iter()
                        .filter(|(machine, _)| *machine == name)
                        .map(|(_, label)| label)
                        .collect()
                };
                (
                    of(app()
                        .state
                        .content_types()
                        .list()
                        .into_iter()
                        .map(|t| (t.machine_name, t.label))
                        .collect()),
                    of(ItemType::list(&app().db)
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|t| (t.type_name, t.label))
                        .collect()),
                )
            })
            .await;
            assert_eq!(listed, [label.to_string()], "{}", site.machine);
            assert_eq!(stored, [label.to_string()], "{}", site.machine);

            // The tools, which the JSON API, MCP and the assistant call too.
            if site.tenant != DEFAULT_TENANT_ID {
                let answer = tenant_scope::scope(
                    scope_of(site.tenant),
                    tools::invoke(
                        &app().state,
                        &Principal::session(site.owner),
                        Channel::Form,
                        "content_type_list",
                        json!({}),
                        Mode::Execute,
                    ),
                )
                .await
                .expect("list the types");
                let answer = answer.into_value().to_string();
                assert!(answer.contains(label), "{}: {answer}", site.machine);
                for (_, other, _) in &expected {
                    assert_eq!(answer.contains(other), other == label, "{other}: {answer}");
                }
            }

            // The screens: the owner opens the type and adds content of it.
            let browser = Browser::owner_of(site).await;
            let types = browser.page("/admin/structure/types").await;
            assert_eq!(types.matches(*label).count(), 1, "{}", site.machine);
            let edit = browser
                .page(&format!("/admin/structure/types/{name}/edit"))
                .await;
            assert!(edit.contains(&format!("value=\"{label}\"")), "{edit}");
            let form = browser.page(&format!("/item/add/{name}")).await;
            for (_, _, other) in &expected {
                let Some(other) = other else { continue };
                assert_eq!(
                    form.contains(&format!("name=\"{other}\"")),
                    Some(*other) == *field,
                    "{other} on {}'s form",
                    site.machine
                );
            }
        }
    });
}

/// Two sites each write a type of one new name with fields of their own, by
/// the add form; the main site may have a third of that name.
#[test]
fn two_sites_and_the_main_site_each_write_a_type_of_one_new_name() {
    run_test(async {
        let (a, b, none) = (
            seed_site("s5na").await,
            seed_site("s5nb").await,
            seed_site("s5nc").await,
        );
        let network = main_site();
        let name = type_name("recipe");
        let types = app().state.content_types();
        for (site, field) in [(&a, "a_field"), (&b, "b_field"), (&network, "main_field")] {
            tenant_scope::scope(
                scope_of(site.tenant),
                types.create(
                    &name,
                    &site.machine,
                    None,
                    json!({ "fields": [text_field(field, field)] }),
                ),
            )
            .await
            .unwrap_or_else(|e| panic!("{} writes {name}: {e:#}", site.machine));
            assert_eq!(
                reads(site, &name).await,
                Some((site.machine.clone(), vec![field.to_string()]))
            );
        }
        for (site, field) in [(&a, "a_field"), (&b, "b_field"), (&network, "main_field")] {
            assert_eq!(reads(site, &name).await.unwrap().1, [field]);
            make_item(
                site,
                &name,
                "A recipe",
                json!({ field: { "value": "salt" } }),
            )
            .await
            .unwrap_or_else(|e| panic!("an item on {}: {e:#}", site.machine));
        }
        // Written on the main site, it is a template: no site reads it.
        assert_eq!(reads(&none, &name).await, None);
        assert!(
            make_item(&none, &name, "Not here", json!({}))
                .await
                .is_err()
        );
        // The name is taken on each site that has it.
        let again = tenant_scope::scope(
            scope_of(a.tenant),
            types.create(&name, "Again", None, json!({})),
        )
        .await;
        assert!(again.is_err(), "a site wrote one name twice");
    });
}

/// A site's copy of a type of each kind is still of that kind: items of it are
/// made, shown and deleted as before, and nothing can change its kind.
#[test]
fn a_copy_keeps_its_kind() {
    run_test(async {
        let site = seed_site("s5kind").await;
        let db = &app().db;
        let image: String = sqlx::query_scalar("SELECT media_type_ensure('image')")
            .fetch_one(db)
            .await
            .unwrap();
        app().state.content_types().reload_from_db().await.unwrap();
        let kinds = [
            ("tag", "tag"),
            ("comment", "comment"),
            ("menu_link", "menu_link"),
            ("basic", "tile"),
            ("translation", "translation"),
            (image.as_str(), "media"),
        ];
        let scope = scope_of(site.tenant);
        for (name, kind) in kinds {
            tenant_scope::scope(
                scope,
                app()
                    .state
                    .content_types()
                    .update(name, &format!("Our {name}"), None, json!({})),
            )
            .await
            .unwrap_or_else(|e| panic!("copy {name}: {e:#}"));
            let copy = tenant_scope::scope(scope, ItemType::find_by_type(db, name))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (copy.label, copy.kind.as_str()),
                (format!("Our {name}"), kind)
            );
            let changed = sqlx::query(
                "UPDATE site_item_type SET kind = 'content' WHERE tenant_id = $1 AND type = $2",
            )
            .bind(site.tenant)
            .bind(name)
            .execute(db)
            .await;
            assert!(changed.is_err(), "the kind of a copy of {name} changed");
        }

        tenant_scope::scope(scope, async {
            let items = app().state.items();
            let who = admin();
            let page = make_item(&site, "page", "Host", json!({})).await.unwrap();
            let comment = items
                .create_comment(
                    NewComment {
                        host_id: page,
                        parent_id: None,
                        subject: None,
                        body: Some("said here".to_string()),
                        body_format: None,
                    },
                    &who,
                )
                .await
                .expect("a comment")
                .comment;
            sqlx::query(
                "INSERT INTO category (id, label, hierarchy, weight, tenant_id) VALUES ($1, 'S5', 0, 0, $2)",
            )
            .bind(&site.machine[..12])
            .bind(site.tenant)
            .execute(db)
            .await
            .expect("a category");
            let tag = items
                .create_tag(
                    NewTag {
                        category_id: site.machine[..12].to_string(),
                        label: "A tag".to_string(),
                        description: None,
                        slug: None,
                        weight: None,
                        parent_ids: Vec::new(),
                        owner_key: None,
                        fields: Default::default(),
                    },
                    &who,
                )
                .await
                .expect("a tag");
            let link = items
                .create_menu_link(
                    NewMenuLink::new("main", "A link", json!({ "uri": "/about" })),
                    &who,
                )
                .await
                .expect("a menu link");
            let tile = common::tiles::put(
                db,
                site.tenant,
                json!({ "machine_name": format!("s5_{}", suffix()), "label": "A tile",
                        "tile_type": "basic", "region": "sidebar",
                        "config": { "body": { "value": "words", "format": "plain_text" } } }),
            )
            .await;
            let translation = common::translate(db, page, "it", "Ospite", json!({})).await;
            let media: Uuid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, tenant_id, item_group_id) \
                 VALUES ($1, $2, 'A photo', $3, 1, 1, 1, '{}', $4, $1)",
            )
            .bind(media)
            .bind(&image)
            .bind(site.owner)
            .bind(site.tenant)
            .execute(db)
            .await
            .expect("a media item");

            for (id, code, what) in [
                (comment.id, 1_i16, "comment"),
                (tag.id, 2, "tag"),
                (media, 5, "media"),
                (tile.id, 6, "tile"),
                (link.id, 7, "menu link"),
                (translation, 8, "translation"),
            ] {
                let (kind, tenant): (i16, Uuid) =
                    sqlx::query_as("SELECT kind, tenant_id FROM item WHERE id = $1")
                        .bind(id)
                        .fetch_one(db)
                        .await
                        .unwrap();
                assert_eq!((kind, tenant), (code, site.tenant), "{what}");
            }
            assert!(items.comment(comment.id).await.unwrap().is_some());
            assert!(items.tag(tag.id).await.unwrap().is_some());
            assert_eq!(
                common::tiles::by_id(db, tile.id).await.map(|t| t.tile_type),
                Some("custom_html".to_string())
            );
            assert!(items.delete_comment(comment.id, &who).await.unwrap());
            assert!(items.delete_tag(tag.id, &who).await.unwrap());
            for id in [media, link.id, page] {
                items.delete(id, &who).await.unwrap_or_else(|e| panic!("delete {id}: {e:#}"));
            }
        })
        .await;
    });
}

/// Putting a type back as shipped takes the site's copy away, whatever items
/// it has, and keeps what they hold; a type no catalogue type covers is not
/// put back, and is not deleted while it has items.
#[test]
fn a_site_puts_a_type_back_as_shipped() {
    run_test(async {
        let site = seed_site("s5back").await;
        let name = type_name("poster");
        shipped_content(&name, "Poster").await;
        change(&site, &name, "Our poster", "our_words").await;
        let item = make_item(
            &site,
            &name,
            "One",
            json!({ "our_words": { "value": "kept" } }),
        )
        .await
        .expect("an item");
        let owner = Browser::owner_of(&site).await;
        let edit = format!("/admin/structure/types/{name}/edit");
        let restore = format!("/admin/structure/types/{name}/restore");
        assert!(
            owner.page(&edit).await.contains(&restore),
            "the edit form offers to put the type back"
        );
        // It asks first, and changes nothing until it is answered.
        let asked = owner.page(&restore).await;
        assert!(asked.contains("Our poster"), "{asked}");
        assert!(has_row(site.tenant, &name).await);
        let (status, body) = owner.submit(&restore, "type_restore_form", "").await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(!has_row(site.tenant, &name).await, "the copy is gone");
        assert_eq!(
            reads(&site, &name).await,
            Some(("Poster".to_string(), vec!["body_words".to_string()]))
        );
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert_eq!(fields["our_words"]["value"], "kept");
        // As shipped, there is nothing to put back.
        assert!(!owner.page(&edit).await.contains(&restore));
        assert_eq!(owner.get(&restore).await.0, StatusCode::NOT_FOUND);

        // A type of the site's own writing: nothing covers its items.
        let own = type_name("diary");
        tenant_scope::scope(
            scope_of(site.tenant),
            app()
                .state
                .content_types()
                .create(&own, "Diary", None, json!({})),
        )
        .await
        .unwrap();
        make_item(&site, &own, "Monday", json!({}))
            .await
            .expect("an item");
        assert_eq!(
            owner
                .get(&format!("/admin/structure/types/{own}/restore"))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let deleted =
            tenant_scope::scope(scope_of(site.tenant), ItemType::delete(&app().db, &own)).await;
        assert!(
            deleted.is_err(),
            "a type with items and no shipped one was deleted"
        );
        assert!(reads(&site, &own).await.is_some());
    });
}

/// An item is found by a word in a field its own site's type makes
/// searchable, and by none in a field that type leaves out.
#[test]
fn search_follows_the_items_own_sites_type() {
    run_test(async {
        let (site, other) = (seed_site("s5find").await, seed_site("s5find2").await);
        // A type of the site's own: before this part its search settings were
        // never read, and only `body` was indexed.
        let own = type_name("note");
        let mut hidden = text_field("secret_words", "Secret");
        hidden["settings"] = json!({ "access": { "view": true, "edit": true } });
        tenant_scope::scope(
            scope_of(site.tenant),
            app().state.content_types().create(
                &own,
                "Note",
                None,
                json!({ "fields": [text_field("plain_words", "Plain"), hidden] }),
            ),
        )
        .await
        .unwrap();
        let note = make_item(
            &site,
            &own,
            "Untitled",
            json!({ "plain_words": { "value": "marmalade" }, "secret_words": { "value": "vinegar" } }),
        )
        .await
        .unwrap();
        assert_eq!(
            found(&site, "marmalade").await,
            [note],
            "a searchable field"
        );
        assert!(
            found(&site, "vinegar").await.is_empty(),
            "an excluded field"
        );

        // A copy that leaves the type out of search: on that site alone.
        let name = type_name("handout");
        shipped_content(&name, "Handout").await;
        tenant_scope::scope(
            scope_of(site.tenant),
            app().state.content_types().update(
                &name,
                "Handout",
                None,
                json!({ "search": { "include": false } }),
            ),
        )
        .await
        .unwrap();
        let words = json!({ "body_words": { "value": "quinces" } });
        make_item(&site, &name, "Left out", words.clone())
            .await
            .unwrap();
        let shown = make_item(&other, &name, "Kept in", words).await.unwrap();
        assert!(found(&site, "quinces").await.is_empty());
        assert_eq!(found(&other, "quinces").await, [shown]);
        // The reindex reads the item's own site's type from anywhere.
        for site in [&site, &other] {
            tenant_scope::scope(
                scope_of(site.tenant),
                app().state.search().reindex_own_type(&name),
            )
            .await
            .unwrap();
        }
        app().state.search().reindex_item(note).await.unwrap();
        assert!(found(&site, "quinces").await.is_empty());
        assert_eq!(found(&other, "quinces").await, [shown]);
        assert_eq!(found(&site, "marmalade").await, [note]);
    });
}

/// A unique field, the permission to create, the menus a type offers and the
/// media type of a file each follow the item's own site's type.
#[test]
fn rules_and_permissions_follow_the_items_own_sites_type() {
    run_test(async {
        let (site, other) = (seed_site("s5rule").await, seed_site("s5rule2").await);
        let name = type_name("ticket");
        shipped_content(&name, "Ticket").await;
        // The site asks for one ticket per code; the other site does not.
        let mut code = text_field("code", "Code");
        code["settings"] = json!({ "constraints": { "unique": true } });
        for (on, field) in [(&site, code), (&other, text_field("code", "Code"))] {
            tenant_scope::scope(scope_of(on.tenant), async {
                app()
                    .state
                    .content_types()
                    .add_field(&name, "code", "Code", "text")
                    .await
                    .unwrap();
                app()
                    .state
                    .content_types()
                    .set_field_setting(
                        &name,
                        "code",
                        "constraints",
                        field["settings"]["constraints"].clone(),
                    )
                    .await
                    .unwrap();
            })
            .await;
        }
        let value = json!({ "code": "A1" });
        make_item(&site, &name, "First", value.clone())
            .await
            .unwrap();
        assert!(
            make_item(&site, &name, "Second", value.clone())
                .await
                .is_err()
        );
        make_item(&other, &name, "First", value.clone())
            .await
            .unwrap();
        make_item(&other, &name, "Second", value).await.unwrap();

        // The grant to create is the site's own roles', and putting the type
        // back leaves it: the site still has the type.
        site_roles::add_role(
            &app().db,
            &site.machine,
            "clerk",
            &[&format!("create {name} content")],
        )
        .await
        .expect("a role that makes tickets");
        let clerk = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM role_permissions p JOIN roles r ON r.id = p.role_id \
                 WHERE r.tenant_id = $1 AND r.machine_name = 'clerk' AND p.permission = $2",
            )
            .bind(site.tenant)
            .bind(format!("create {name} content"))
            .fetch_one(&app().db)
            .await
            .unwrap()
        };
        assert_eq!(clerk().await, 1);
        let gone = tenant_scope::scope(scope_of(site.tenant), ItemType::delete(&app().db, &name))
            .await
            .expect("the shipped type covers the items");
        assert!(gone);
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(clerk().await, 1, "the grant of a type the site still has");
        // As shipped nothing is unique.
        make_item(&site, &name, "Third", json!({ "code": "A1" }))
            .await
            .unwrap();

        // A media type of the site's own is what its files become.
        let image: String = sqlx::query_scalar("SELECT media_type_ensure('image')")
            .fetch_one(&app().db)
            .await
            .unwrap();
        app().state.content_types().reload_from_db().await.unwrap();
        tenant_scope::scope(
            scope_of(site.tenant),
            app()
                .state
                .content_types()
                .add_field(&image, "studio", "Studio", "text"),
        )
        .await
        .expect("the site changes its image type");
        let mut conn = app().db.acquire().await.unwrap();
        let settings = tenant_scope::scope(
            scope_of(site.tenant),
            trovato_kernel::content::media::type_settings(&mut conn, &image, Uuid::now_v7()),
        )
        .await
        .unwrap();
        assert_eq!(settings.map(|s| s.source), Some("image".to_string()));
    });
}

// ---------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------

/// A type written on the main site is a template: a site made later has a
/// copy, one made before adopts one, and neither follows it afterwards.
#[test]
fn a_template_is_copied_and_never_read_live() {
    run_test(async {
        let before = seed_site("s5told").await;
        let network = main_site();
        let name = type_name("event");
        app()
            .state
            .content_types()
            .create(
                &name,
                "Event",
                None,
                json!({ "fields": [text_field("place", "Place")] }),
            )
            .await
            .expect("the main site writes a type");
        let after = seed_site("s5tnew").await;
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(
            reads(&before, &name).await,
            None,
            "a site reads a template live"
        );
        let copied = Some(("Event".to_string(), vec!["place".to_string()]));
        assert_eq!(reads(&after, &name).await, copied);

        let adopted = site_templates::adopt(&app().db, &before.machine, "item_type", &name, false)
            .await
            .expect("adopt the template");
        assert!(
            matches!(adopted, site_templates::Adopted::Copied { .. }),
            "{adopted:?}"
        );
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(reads(&before, &name).await, copied);
        let origins: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM template_origin WHERE kind = 'item_type' AND template_id = $1",
        )
        .bind(&name)
        .fetch_all(&app().db)
        .await
        .unwrap();
        for site in [&before, &after] {
            assert!(
                origins.contains(&site.tenant),
                "{} has no origin",
                site.machine
            );
        }
        // Again it changes nothing.
        assert_eq!(
            site_templates::adopt(&app().db, &before.machine, "item_type", &name, false)
                .await
                .unwrap(),
            site_templates::Adopted::Unchanged
        );

        // The main site's change is in its own row, and reaches no copy.
        change(&network, &name, "Happening", "time").await;
        assert!(
            !has_row(DEFAULT_TENANT_ID, &name).await,
            "a template is edited in place"
        );
        assert_eq!(reads(&network, &name).await.unwrap().0, "Happening");
        for site in [&before, &after] {
            assert_eq!(reads(site, &name).await, copied, "{}", site.machine);
        }
        // Deleting it leaves the copies.
        assert!(ItemType::delete(&app().db, &name).await.unwrap());
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(reads(&network, &name).await, None);
        assert_eq!(reads(&after, &name).await, copied);

        // What the code ships is no template.
        assert!(
            site_templates::adopt(&app().db, &before.machine, "item_type", "page", false)
                .await
                .is_err()
        );
    });
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

async fn export(site: &Site, dir: &Path) {
    let storage = DirectConfigStorage::new(app().db.clone());
    tenant_scope::scope(
        scope_of(site.tenant),
        config_yaml::export_config(&storage, &app().db, dir, false),
    )
    .await
    .unwrap_or_else(|e| panic!("export {}: {e:#}", site.machine));
}

async fn import(site: &Site, dir: &Path) {
    let storage = DirectConfigStorage::new(app().db.clone());
    tenant_scope::scope(
        scope_of(site.tenant),
        config_yaml::import_config(&storage, &app().db, dir, false),
    )
    .await
    .unwrap_or_else(|e| panic!("import into {}: {e:#}", site.machine));
    app().state.content_types().reload_from_db().await.unwrap();
}

/// A directory holding only `site`'s file of the type `name`.
async fn file_of(site: &Site, name: &str) -> tempfile::TempDir {
    let whole = tempfile::tempdir().unwrap();
    export(site, whole.path()).await;
    let one = tempfile::tempdir().unwrap();
    let file = format!("item_type.{name}.yml");
    std::fs::copy(whole.path().join(&file), one.path().join(&file))
        .unwrap_or_else(|e| panic!("{} exported no {file}: {e}", site.machine));
    one
}

/// Two sites export and import different types of one name, each its own; a
/// file that says what the site reads already makes no copy.
#[test]
fn config_carries_each_sites_own_type() {
    run_test(async {
        let (a, b, target) = (
            seed_site("s5ca").await,
            seed_site("s5cb").await,
            seed_site("s5cc").await,
        );
        let name = type_name("brochure");
        shipped_content(&name, "Brochure").await;
        change(&a, &name, "Brochure of A", "a_words").await;
        change(&b, &name, "Brochure of B", "b_words").await;
        let (of_a, of_b) = (file_of(&a, &name).await, file_of(&b, &name).await);
        let read = |dir: &tempfile::TempDir| {
            std::fs::read_to_string(dir.path().join(format!("item_type.{name}.yml"))).unwrap()
        };
        assert!(read(&of_a).contains("Brochure of A") && read(&of_b).contains("Brochure of B"));

        // Into its own site again: nothing changes.
        import(&a, of_a.path()).await;
        assert_eq!(reads(&a, &name).await.unwrap().1, ["body_words", "a_words"]);
        // Into another: that site's own, and nobody else's.
        import(&target, of_b.path()).await;
        assert_eq!(
            reads(&target, &name).await,
            Some((
                "Brochure of B".to_string(),
                vec!["body_words".to_string(), "b_words".to_string()]
            ))
        );
        assert_eq!(reads(&a, &name).await.unwrap().0, "Brochure of A");
        assert_eq!(reads(&main_site(), &name).await.unwrap().0, "Brochure");

        // What the main site exports of a shipped type is what each site
        // reads: importing it makes no copy, there or on a site.
        let shipped_file = file_of(&main_site(), &name).await;
        let plain = seed_site("s5cd").await;
        for site in [&plain, &main_site()] {
            import(site, shipped_file.path()).await;
            assert!(
                !has_row(site.tenant, &name).await,
                "{} has a copy",
                site.machine
            );
        }
    });
}

// ---------------------------------------------------------------------------
// Pages and groups
// ---------------------------------------------------------------------------

/// An item page follows its own site's type: a field one site limits is hidden
/// from that site's visitors alone.
#[test]
fn an_item_page_follows_its_own_sites_type() {
    run_test(async {
        let (a, b) = (seed_site("s5pa").await, seed_site("s5pb").await);
        let name = type_name("notice");
        shipped_content(&name, "Notice").await;
        for site in [&a, &b] {
            change(site, &name, "Our notice", "inner_words").await;
        }
        sqlx::query(
            "UPDATE site_item_type SET settings = jsonb_set(settings, '{fields,1,settings,access}', \
                 '{\"view\": true}') WHERE tenant_id = $1 AND type = $2",
        )
        .bind(a.tenant)
        .bind(&name)
        .execute(&app().db)
        .await
        .unwrap();
        app().state.content_types().reload_from_db().await.unwrap();
        for (site, shows) in [(&a, false), (&b, true)] {
            let id = make_item(
                site,
                &name,
                "Posted",
                json!({ "body_words": { "value": "shared words" },
                        "inner_words": { "value": "for the crew" } }),
            )
            .await
            .unwrap();
            let visitor = Browser {
                host: site.host.clone(),
                ip: common::test_ip_for(&Uuid::now_v7().to_string()),
                cookies: String::new(),
            };
            let page = visitor.page(&format!("/item/{id}")).await;
            assert!(page.contains("shared words"));
            assert_eq!(page.contains("for the crew"), shows, "{}", site.machine);
        }
    });
}

/// A site that is given a group type of the main site's gets a copy of the item
/// types it is made of; and it is not given one of the name of a type it wrote,
/// whose items would become groups.
#[test]
fn a_copied_group_types_item_types_come_with_it() {
    run_test(async {
        let site = seed_site("s5group").await;
        let (club, post, taken) = (type_name("club"), type_name("post"), type_name("team"));
        let types = app().state.content_types();
        for (name, tenant) in [(&post, DEFAULT_TENANT_ID), (&taken, site.tenant)] {
            tenant_scope::scope(
                scope_of(tenant),
                types.create(name, "A type", None, json!({})),
            )
            .await
            .unwrap();
        }
        let named = |name: &str| {
            let mut group_type = GroupType::new(name, "Club", GroupVisibility::Public);
            group_type.content_types = vec![GroupContentType {
                item_type: post.clone(),
                cardinality: 1,
            }];
            group_type
        };
        let groups = app().state.groups();
        let adopt = async |name: &str| {
            let done =
                site_templates::adopt(&app().db, &site.machine, "group_type", name, false).await;
            types.reload_from_db().await.unwrap();
            app().state.items().group_rules().reload().await.unwrap();
            done
        };
        groups.save_type(&named(&club)).await.expect("a group type");
        assert!(reads(&site, &club).await.is_none());
        assert!(reads(&site, &post).await.is_none());
        adopt(&club).await.expect("the site's copy");
        assert!(reads(&site, &club).await.is_some());
        assert!(reads(&site, &post).await.is_some());
        tenant_scope::scope(
            scope_of(site.tenant),
            groups.create_group(&club, "Rowers", 1, &admin()),
        )
        .await
        .expect("a group on the site");
        make_item(&site, &taken, "Ours", json!({})).await.unwrap();
        groups
            .save_type(&named(&taken))
            .await
            .expect("no concern of the site's");
        let refused = adopt(&taken).await.unwrap_err();
        assert!(
            refused.to_string().contains("would become groups"),
            "{refused:#}"
        );
    });
}

/// A role a new site copies from the main site grants nothing over a field only
/// the main site's own copy of a type has.
#[test]
fn a_copied_role_grants_nothing_over_a_field_the_site_has_not() {
    run_test(async {
        let name = type_name("flyer");
        shipped_content(&name, "Flyer").await;
        change(&main_site(), &name, "Our flyer", "main_words").await;
        let role = common::create_test_role(app(), &format!("s5crew{}", suffix())).await;
        for field in ["body_words", "main_words"] {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                .bind(role)
                .bind(format!("view field {name} {field}"))
                .execute(&app().db)
                .await
                .unwrap();
        }
        let site = seed_site("s5role").await;
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT p.permission::text FROM role_permissions p \
             JOIN roles r ON r.id = p.role_id \
             WHERE r.tenant_id = $1 AND p.permission LIKE 'view field ' || $2 || ' %'",
        )
        .bind(site.tenant)
        .bind(&name)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(held, [format!("view field {name} body_words")]);
    });
}

// ---------------------------------------------------------------------------
// What is read and written for an item of another site than the reader's
// ---------------------------------------------------------------------------

/// `site` replaces its type `name` whole, as a config import does.
async fn replace_own(site: &Site, name: &str, label: &str, fields: Vec<Value>) {
    let input = CreateItemType {
        type_name: name.to_string(),
        label: label.to_string(),
        description: None,
        has_title: Some(true),
        title_label: None,
        plugin: "core".to_string(),
        settings: Some(json!({ "fields": fields })),
        kind: "content".to_string(),
    };
    tenant_scope::scope(
        scope_of(site.tenant),
        ItemType::import_replace(&app().db, input),
    )
    .await
    .unwrap_or_else(|e| panic!("{} replaces {name}: {e:#}", site.machine));
    app().state.content_types().reload_from_db().await.unwrap();
}

fn number_field(name: &str, filterable: bool) -> Value {
    json!({
        "field_name": name, "field_type": "Integer", "label": name, "required": false,
        "cardinality": 1, "settings": { "filterable": filterable },
    })
}

/// The titles of `site`'s items of `name` a gather finds, in its order.
async fn gathered(site: &Site, name: &str, filter: Value, sort: &str) -> Vec<String> {
    use trovato_kernel::gather::{QueryContext, QueryDisplay};
    let definition = serde_json::from_value(json!({
        "base_table": "item", "item_type": name,
        "filters": [filter],
        "sorts": [{ "field": sort, "direction": "desc" }],
    }))
    .unwrap();
    let display = QueryDisplay {
        items_per_page: Some(20),
        ..QueryDisplay::default()
    };
    tenant_scope::scope(scope_of(site.tenant), async {
        app()
            .state
            .gather()
            .execute_definition(
                &definition,
                &display,
                1,
                Default::default(),
                LIVE_STAGE_ID,
                &QueryContext {
                    viewer: Some(admin()),
                    ..QueryContext::default()
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{} gathers {name}: {e:#}", site.machine))
            .items
            .iter()
            .map(|row| row["title"].as_str().unwrap().to_string())
            .collect()
    })
    .await
}

/// A field the main site's type says is text and marked for indexing, which a
/// site made a number: that site's gathers filter, sort and count by the number,
/// as the other sites' do by the text. A field only that site marks answers too.
#[test]
fn a_gather_reads_a_field_as_the_items_own_site_has_it() {
    run_test(async {
        let (site, other) = (seed_site("s5gather").await, seed_site("s5gather2").await);
        let name = type_name("entry");
        let mut rank = text_field("rank", "Rank");
        rank["settings"] = json!({ "filterable": true });
        shipped(
            &app().db,
            &name,
            "Entry",
            "content",
            json!({ "fields": [rank] }),
        )
        .await;
        app().state.content_types().reload_from_db().await.unwrap();
        replace_own(
            &site,
            &name,
            "Our entry",
            vec![number_field("rank", true), number_field("size", true)],
        )
        .await;
        for (title, rank, size) in [("five", 5, 1), ("forty", 40, 3), ("nine", 9, 2)] {
            make_item(&site, &name, title, json!({ "rank": rank, "size": size }))
                .await
                .unwrap();
        }
        for rank in ["low", "high"] {
            make_item(&other, &name, rank, json!({ "rank": { "value": rank } }))
                .await
                .unwrap();
        }
        let gather = app().state.gather();
        let served = async |site: &Site| {
            tenant_scope::scope(scope_of(site.tenant), async { gather.served(&name).0 }).await
        };
        // One build runs at a time: another test's may have this one's turn.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !served(&other).await.contains("rank") {
            assert!(
                std::time::Instant::now() < deadline,
                "the main site's field has no index, so this shows nothing"
            );
            trovato_kernel::gather::field_index::reconcile_and_drain(
                &app().db,
                app().state.content_types(),
                gather,
            )
            .await
            .expect("index the fields");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(served(&site).await.is_empty(), "read from the text's copy");

        let is = |field: &str, operator: &str, value: Value| json!({ "field": field, "operator": operator, "value": value });
        let more = is("fields.rank", "greater_than", json!(6));
        assert_eq!(
            gathered(&site, &name, more, "fields.rank").await,
            ["forty", "nine"]
        );
        let nine = is("fields.rank", "equals", json!(9));
        assert_eq!(gathered(&site, &name, nine, "fields.rank").await, ["nine"]);
        let sized = is("fields.size", "greater_than", json!(1));
        assert_eq!(
            gathered(&site, &name, sized, "fields.size").await,
            ["forty", "nine"]
        );
        let high = is("fields.rank", "equals", json!("high"));
        assert_eq!(gathered(&other, &name, high, "fields.rank").await, ["high"]);

        // What a facet offers.
        let facet = async |site: &Site| -> Vec<String> {
            let definition =
                serde_json::from_value(json!({ "base_table": "item", "item_type": name })).unwrap();
            let none = std::collections::HashMap::new();
            tenant_scope::scope(scope_of(site.tenant), async {
                let access = gather
                    .facet_access(&definition, &admin(), &[LIVE_STAGE_ID])
                    .await
                    .unwrap();
                let mut values = gather
                    .fetch_faceted_distinct_values("fields.rank", &name, &[], "", &none, &access)
                    .await
                    .unwrap()
                    .values
                    .clone();
                values.sort();
                values
            })
            .await
        };
        assert_eq!(facet(&site).await, ["40", "5", "9"]);
        assert_eq!(facet(&other).await, ["high", "low"]);
    });
}

/// A file of `owner`'s on `site`, with its bytes.
async fn upload(site: &Site, owner: Uuid, name: &str) -> (Uuid, String) {
    let file = tenant_scope::scope(
        scope_of(site.tenant),
        app()
            .state
            .files()
            .upload(owner, name, "text/plain", b"garden field notes"),
    )
    .await
    .expect("upload");
    (file.id, file.uri)
}

fn file_field(name: &str) -> Value {
    json!({
        "field_name": name, "field_type": "File", "label": name, "required": false,
        "cardinality": 1, "settings": {},
    })
}

/// A type of which only `site`'s copy says that `attached` is a file.
async fn type_with_a_file_on(site: &Site, what: &str) -> String {
    let name = type_name(what);
    shipped(
        &app().db,
        &name,
        "Letter",
        "content",
        json!({ "fields": [text_field("attached", "Attached")] }),
    )
    .await;
    app().state.content_types().reload_from_db().await.unwrap();
    replace_own(site, &name, "Our letter", vec![file_field("attached")]).await;
    name
}

/// An account deleted from the network takes its files out of the fields that
/// hold them on the item's own site, whatever the main site's type says.
#[test]
fn an_erasure_reads_the_items_own_sites_fields() {
    run_test(async {
        let site = seed_site("s5erase").await;
        let name = type_with_a_file_on(&site, "letter").await;
        let writer = User::create_with_status(
            &app().db,
            trovato_kernel::models::CreateUser {
                name: format!("writer{}", suffix()),
                password: PASSWORD.to_string(),
                mail: format!("writer-{}@{BASE_DOMAIN}", suffix()),
                display_name: String::new(),
            },
            1,
        )
        .await
        .expect("an account")
        .id;
        sqlx::query("UPDATE users SET tenant_id = $2 WHERE id = $1")
            .bind(writer)
            .bind(site.tenant)
            .execute(&app().db)
            .await
            .unwrap();
        let (file, _) = upload(&site, writer, "garden.txt").await;
        let letter = make_item(&site, &name, "Letter", json!({ "attached": file }))
            .await
            .expect("an item with a file");
        assert!(
            app()
                .state
                .users()
                .delete(
                    writer,
                    &UserContext::authenticated(writer, vec![]),
                    app().state.session_registry(),
                )
                .await
                .expect("the account goes")
        );
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(letter)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert!(
            !fields.to_string().contains(&file.to_string()),
            "the erased file is still named: {fields}"
        );
    });
}

/// A stage published from the network gives the file a site's item holds its
/// media item, by the item's own site's type; the media type is one of that
/// site's, not the main site's own.
#[test]
fn a_publish_reads_the_items_own_sites_fields() {
    run_test(async {
        let site = seed_site("s5stage").await;
        let name = type_with_a_file_on(&site, "minutes").await;
        // The main site's own media type, which no site has.
        let network_only = type_name("papers");
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings, kind, template) \
             VALUES ($1, 'Papers', 'core', $2, 'media', TRUE)",
        )
        .bind(&network_only)
        .bind(json!({
            "fields": [file_field("file")],
            "media": { "source": "file", "source_field": "file" },
        }))
        .execute(&app().db)
        .await
        .unwrap();
        let item = make_item(&site, &name, "Minutes", json!({})).await.unwrap();
        let stage = app()
            .stage()
            .create_stage(trovato_kernel::models::CreateStage {
                label: "Review".to_string(),
                machine_name: type_name("review"),
                description: None,
                visibility: None,
                is_default: None,
                weight: None,
            })
            .await
            .expect("a stage")
            .id;
        let (file, _) = upload(&site, site.owner, "minutes.txt").await;
        tenant_scope::scope(
            scope_of(site.tenant),
            app().state.items().update_in_stage(
                item,
                trovato_kernel::models::UpdateItem {
                    title: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(json!({ "attached": file })),
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                stage,
                &admin(),
            ),
        )
        .await
        .expect("a pending revision");
        // Its media item went since, as one somebody deleted.
        let media = async || -> Option<(Uuid, String)> {
            sqlx::query_as(
                "SELECT m.id, m.type::text FROM file_managed f JOIN item m ON m.id = f.media_id \
                 WHERE f.id = $1",
            )
            .bind(file)
            .fetch_optional(&app().db)
            .await
            .unwrap()
        };
        let (first, _) = media().await.expect("the save gave the file a media item");
        sqlx::query("UPDATE file_managed SET media_id = NULL WHERE id = $1")
            .bind(file)
            .execute(&app().db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(first)
            .execute(&app().db)
            .await
            .unwrap();
        assert!(media().await.is_none());

        app().stage().publish(stage).await.expect("the publish");
        let (_, kind) = media().await.expect("the published file has no media item");
        assert_ne!(kind, network_only, "a type the site does not have");
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&network_only)
            .execute(&app().db)
            .await
            .unwrap();
    });
}

/// An item deleted in a stage and put back by the undo of that publish, with its
/// translation, has its files read by its own site's type: the main site's copy
/// of the name says that the field is a text.
#[test]
fn an_undone_deletion_reads_the_items_own_sites_fields() {
    run_test(async {
        let site = seed_site("s5undo").await;
        let name = type_with_a_file_on(&site, "minutes").await;
        let mut attached = file_field("attached");
        attached["settings"] = json!({ "translatable": true });
        replace_own(&site, &name, "Our letter", vec![attached]).await;
        let language = format!("x{}", &suffix()[4..]);
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ($1, $1, 90, FALSE, 'ltr')",
        )
        .bind(&language)
        .execute(&app().db)
        .await
        .unwrap();
        app().state.reload_languages().await.unwrap();
        let (original, _) = upload(&site, site.owner, "minutes.txt").await;
        let (translated, _) = upload(&site, site.owner, "verbale.txt").await;
        let item = make_item(&site, &name, "Minutes", json!({ "attached": original }))
            .await
            .unwrap();
        tenant_scope::scope(
            scope_of(site.tenant),
            app().state.items().save_translation(
                item,
                &language,
                "Verbale",
                &json!({ "attached": translated }),
                &admin(),
            ),
        )
        .await
        .expect("a translation with a file of its own");
        let owned = async |file: Uuid| -> bool {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM file_managed f JOIN item m ON m.id = f.media_id \
                 WHERE f.id = $1)",
            )
            .bind(file)
            .fetch_one(&app().db)
            .await
            .unwrap()
        };
        assert!(owned(original).await && owned(translated).await);

        let stage = app()
            .stage()
            .create_stage(trovato_kernel::models::CreateStage {
                label: "Cleaning".to_string(),
                machine_name: type_name("cleaning"),
                description: None,
                visibility: None,
                is_default: None,
                weight: None,
            })
            .await
            .expect("a stage")
            .id;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ($1, 'item', $2, $3)",
        )
        .bind(stage)
        .bind(item)
        .bind(chrono::Utc::now().timestamp() + 60)
        .execute(&app().db)
        .await
        .unwrap();
        let clean = resolution_from(&[], false);
        let review = app().stage().review(stage, &admin(), &clean).await.unwrap();
        let published = app()
            .stage()
            .publish_reviewed(stage, &admin(), &clean, &review.fingerprint)
            .await
            .expect("the deletion is published")
            .publish_id
            .expect("the publish is recorded");
        // Neither file has its media item any more, as when somebody deleted them.
        sqlx::query("UPDATE file_managed SET media_id = NULL WHERE id = ANY($1)")
            .bind(vec![original, translated])
            .execute(&app().db)
            .await
            .unwrap();
        assert!(!owned(original).await && !owned(translated).await);

        let (_, review) = app()
            .stage()
            .undo_review(published, &admin(), &clean)
            .await
            .unwrap();
        app()
            .stage()
            .undo(published, &admin(), &clean, &review.fingerprint)
            .await
            .expect("the undo");
        assert_eq!(
            (owned(original).await, owned(translated).await),
            (true, true),
            "the item's file and the translation's have a media item again"
        );
    });
}

/// A field that a template or an imported file limits to see leaves the search of
/// the site's stored items with the change.
#[test]
fn a_replaced_type_builds_the_search_again() {
    run_test(async {
        let site = seed_site("s5vectors").await;
        let network = main_site();
        let mut hidden = text_field("body_words", "Words");
        hidden["settings"] = json!({ "access": { "view": true, "edit": true } });

        let name = type_name("dossier");
        app()
            .state
            .content_types()
            .create(
                &name,
                "Dossier",
                None,
                json!({ "fields": [text_field("body_words", "Words")] }),
            )
            .await
            .unwrap();
        site_templates::adopt(&app().db, &site.machine, "item_type", &name, false)
            .await
            .unwrap();
        app().state.content_types().reload_from_db().await.unwrap();
        let words = json!({ "body_words": { "value": "gooseberry" } });
        let item = make_item(&site, &name, "Untitled", words.clone())
            .await
            .unwrap();
        assert_eq!(found(&site, "gooseberry").await, [item]);
        replace_own(&network, &name, "Dossier", vec![hidden.clone()]).await;
        assert_eq!(found(&site, "gooseberry").await, [item], "not its type yet");
        site_templates::adopt(&app().db, &site.machine, "item_type", &name, true)
            .await
            .unwrap();
        assert!(found(&site, "gooseberry").await.is_empty(), "adopted");

        let name = type_name("report");
        shipped_content(&name, "Report").await;
        let other = seed_site("s5vectors2").await;
        let mut items = Vec::new();
        for site in [&site, &other] {
            items.push(
                make_item(site, &name, "Untitled", words.clone())
                    .await
                    .unwrap(),
            );
        }
        replace_own(&site, &name, "Report", vec![hidden]).await;
        assert!(found(&site, "gooseberry").await.is_empty(), "imported");
        assert_eq!(found(&other, "gooseberry").await, [items[1]]);
    });
}

/// The words the media library finds a media item by are those its own site's
/// type lets anyone read, and the name of a file of that site.
#[test]
fn a_media_items_words_follow_its_own_sites_type() {
    run_test(async {
        let limited = seed_site("s5media").await;
        let open = seed_site("s5media2").await;
        let name = type_name("scan");
        let settings = |hidden: bool| {
            let mut alt = text_field("alt", "Alternative text");
            if hidden {
                alt["settings"] = json!({ "access": { "view": true, "edit": true } });
            }
            json!({
                "fields": [file_field("file"), alt],
                "media": { "source": "document", "source_field": "file" },
            })
        };
        shipped(&app().db, &name, "Scan", "media", settings(false)).await;
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) 
             VALUES ($1, $2, 'Our scan', 'trovato_probe', $3, 'media')",
        )
        .bind(limited.tenant)
        .bind(&name)
        .bind(settings(true))
        .execute(&app().db)
        .await
        .expect("the site's own type");
        let (file, _) = upload(&limited, limited.owner, "rhubarb.txt").await;
        let words = async |site: &Site| -> String {
            sqlx::query_scalar("SELECT item_search_vector($1, $2, 'Barn', $3, $4)::text")
                .bind(Uuid::now_v7())
                .bind(&name)
                .bind(json!({ "file": file.to_string(), "alt": "gooseberry" }))
                .bind(site.tenant)
                .fetch_one(&app().db)
                .await
                .expect("the vector")
        };
        let own = words(&limited).await;
        assert!(own.contains("barn") && own.contains("rhubarb"), "{own}");
        assert!(!own.contains("gooseberri"), "limited on its site: {own}");
        let shipped = words(&open).await;
        assert!(shipped.contains("gooseberri"), "open there: {shipped}");
        assert!(
            !shipped.contains("rhubarb"),
            "another site's file: {shipped}"
        );
    });
}

/// A config import on the network that changes another site's item judges it by
/// that site's type.
#[test]
fn a_network_import_judges_an_item_by_its_own_site() {
    run_test(async {
        let site = seed_site("s5judge").await;
        let name = type_name("card");
        shipped_content(&name, "Card").await;
        replace_own(
            &site,
            &name,
            "Our card",
            vec![json!({
                "field_name": "body_words", "field_type": "Link", "label": "See",
                "required": false, "cardinality": 1, "settings": {},
            })],
        )
        .await;
        let item = make_item(&site, &name, "Card", json!({})).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let whole = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(app().db.clone());
        tenant_scope::scope(
            scope_of(site.tenant),
            config_yaml::export_config(&storage, &app().db, whole.path(), true),
        )
        .await
        .expect("export the site");
        let file = std::fs::read_dir(whole.path())
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|p| p.to_string_lossy().contains(&item.to_string()))
            .expect("the item's file");
        // A link to an item that is not there.
        let mut held: serde_yml::Value =
            serde_yml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        held["fields"] = serde_yml::to_value(json!({
            "body_words": { "target_item": Uuid::now_v7(), "title": "Nowhere" }
        }))
        .unwrap();
        std::fs::write(
            dir.path().join(file.file_name().unwrap()),
            serde_yml::to_string(&held).unwrap(),
        )
        .unwrap();
        let imported = tenant_scope::scope(
            scope_of(DEFAULT_TENANT_ID),
            config_yaml::import_config(&storage, &app().db, dir.path(), false),
        )
        .await;
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert!(
            imported.is_err() && !fields.to_string().contains("target_item"),
            "a link to nothing was stored: {fields}"
        );
    });
}

// ---------------------------------------------------------------------------
// Writers at once, grants, order, deletion
// ---------------------------------------------------------------------------

/// Two sites make their first copy of a type at once, and items of it are saved
/// meanwhile: none waits for another. One site twice: the second waits for the
/// first and changes what it wrote, or makes the copy when the first gave up.
#[test]
fn first_copies_at_once_wait_for_their_own_site_alone() {
    run_test(async {
        let (a, b, c) = (
            seed_site("s5at1").await,
            seed_site("s5at2").await,
            seed_site("s5at3").await,
        );
        let name = type_name("ledger");
        shipped_content(&name, "Ledger").await;
        let soon = std::time::Duration::from_secs(20);
        let mut first = app().db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *first)
            .await
            .unwrap();
        let opened = tenant_scope::scope(
            scope_of(a.tenant),
            ItemType::open_for_write(&mut first, &name),
        )
        .await
        .unwrap()
        .expect("the type");
        assert!(opened.copied);
        // While it is open: another site's change, and an item of a third.
        tokio::time::timeout(soon, change(&b, &name, "Ledger of B", "b_words"))
            .await
            .expect("another site's first change waited");
        tokio::time::timeout(soon, make_item(&c, &name, "Row", json!({})))
            .await
            .expect("another site's item waited")
            .expect("the item");

        // The same site again waits, first for a change that is given up.
        let again = |label: &'static str, field: &'static str| {
            let (name, tenant) = (name.clone(), a.tenant);
            tokio::spawn(tenant_scope::scope(scope_of(tenant), async move {
                app()
                    .state
                    .content_types()
                    .update(&name, label, None, json!({}))
                    .await
                    .expect("the second change");
                app()
                    .state
                    .content_types()
                    .add_field(&name, field, field, "text")
                    .await
                    .expect("the second field");
            }))
        };
        let second = again("Ledger of A", "a_words");
        let waits = async || {
            let deadline = std::time::Instant::now() + soon;
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_locks \
                     WHERE NOT granted AND $1 = ANY (pg_blocking_pids(pid))",
                )
                .bind(holder)
                .fetch_one(&app().db)
                .await
                .unwrap();
                if waiting > 0 {
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "nobody waits");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        waits().await;
        first.rollback().await.unwrap();
        tokio::time::timeout(soon, second).await.unwrap().unwrap();
        assert_eq!(
            reads(&a, &name).await,
            Some((
                "Ledger of A".to_string(),
                vec!["body_words".to_string(), "a_words".to_string()]
            ))
        );

        // Then two changes at once with nothing held, each making the copy when
        // it is first: there is one copy, and both changes are in it.
        let other = type_name("ledger2");
        shipped_content(&other, "Ledger").await;
        let (one, two) = tokio::join!(
            tenant_scope::scope(
                scope_of(a.tenant),
                app()
                    .state
                    .content_types()
                    .add_field(&other, "one", "One", "text"),
            ),
            tenant_scope::scope(
                scope_of(a.tenant),
                app()
                    .state
                    .content_types()
                    .update(&other, "Other ledger", None, json!({})),
            ),
        );
        one.expect("the field");
        two.expect("the label");
        assert_eq!(
            reads(&a, &other).await,
            Some((
                "Other ledger".to_string(),
                vec!["body_words".to_string(), "one".to_string()]
            ))
        );
        // Nobody else's reading changed.
        assert_eq!(reads(&b, &name).await.unwrap().0, "Ledger of B");
        assert_eq!(reads(&c, &name).await.unwrap().0, "Ledger");
    });
}

/// Whether `site`'s `system` role may create items of `name`.
async fn system_creates(site: &Site, name: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM role_permissions p JOIN roles r ON r.id = p.role_id \
         WHERE r.tenant_id = $1 AND r.machine_name = 'system' AND p.permission = $2)",
    )
    .bind(site.tenant)
    .bind(format!("create {name} content"))
    .fetch_one(&app().db)
    .await
    .unwrap()
}

/// A type that comes to every site under a name a site has a type of its own by
/// gives that site no grant: its owner took it back.
#[test]
fn a_new_shipped_type_gives_no_grant_over_a_sites_own() {
    run_test(async {
        let (own, plain) = (seed_site("s5grant").await, seed_site("s5grant2").await);
        let write_own = async |name: &str| {
            tenant_scope::scope(
                scope_of(own.tenant),
                app()
                    .state
                    .content_types()
                    .create(name, "Ours", None, json!({ "fields": [] })),
            )
            .await
            .expect("the site writes a type");
            sqlx::query(
                "DELETE FROM role_permissions p USING roles r \
                 WHERE r.id = p.role_id AND r.tenant_id = $1 AND p.permission = $2",
            )
            .bind(own.tenant)
            .bind(format!("create {name} content"))
            .execute(&app().db)
            .await
            .unwrap();
        };
        let name = type_name("invoice");
        write_own(&name).await;
        shipped_content(&name, "Invoice").await;
        assert!(!system_creates(&own, &name).await, "a shipped type's");
        assert!(system_creates(&plain, &name).await);

        // And a template given to each.
        let name = type_name("receipt");
        write_own(&name).await;
        app()
            .state
            .content_types()
            .create(&name, "Receipt", None, json!({ "fields": [] }))
            .await
            .expect("the main site writes one too");
        for site in [&own, &plain] {
            site_templates::adopt(&app().db, &site.machine, "item_type", &name, false)
                .await
                .unwrap();
        }
        assert!(!system_creates(&own, &name).await, "a template's");
        assert!(system_creates(&plain, &name).await);
    });
}

/// A template is given to a site while the site's `system` role is being deleted:
/// its grant is passed over, and another site has its own.
#[test]
fn a_role_deleted_meanwhile_does_not_stop_a_template_given_to_a_site() {
    run_test(async {
        let (losing, plain) = (seed_site("s26losing").await, seed_site("s26plain").await);
        let name = type_name("voucher");
        app()
            .state
            .content_types()
            .create(&name, "Voucher", None, json!({ "fields": [] }))
            .await
            .expect("the main site writes a type");
        let mut deleting = app().db.begin().await.unwrap();
        // As an import that gives the role a new id does.
        sqlx::query("SELECT set_config('trovato.role_rekey', 'on', true)")
            .execute(&mut *deleting)
            .await
            .unwrap();
        let gone =
            sqlx::query("DELETE FROM roles WHERE tenant_id = $1 AND machine_name = 'system'")
                .bind(losing.tenant)
                .execute(&mut *deleting)
                .await
                .unwrap();
        assert_eq!(gone.rows_affected(), 1);
        let me: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *deleting)
            .await
            .unwrap();
        let (given, ()) = tokio::join!(
            site_templates::adopt(&app().db, &losing.machine, "item_type", &name, false),
            async {
                // Until it waits for the delete.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(me)
                .fetch_one(&app().db)
                .await
                .unwrap()
                {
                    assert!(std::time::Instant::now() < deadline, "nothing waited");
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                deleting.commit().await.unwrap();
            }
        );
        given.expect("the template is given to the site");
        site_templates::adopt(&app().db, &plain.machine, "item_type", &name, false)
            .await
            .expect("and to another");
        assert!(system_creates(&plain, &name).await);
        assert!(!system_creates(&losing, &name).await);
    });
}

/// Every list of a site's types is by label, then machine name.
#[test]
fn the_types_are_listed_by_label_then_name() {
    run_test(async {
        let site = seed_site("s5order").await;
        let mut names = Vec::new();
        for (what, label) in [
            ("zz", "apple cart"),
            ("ab", "Zebra crossing"),
            ("bb", "Apple cart"),
            ("aa", "Middle"),
            ("cc", "Apple cart"),
        ] {
            let name = type_name(what);
            shipped_content(&name, label).await;
            names.push(name);
        }
        // One of them the site's own, which another cache holds.
        tenant_scope::scope(
            scope_of(site.tenant),
            app()
                .state
                .content_types()
                .update(&names[2], "Apple cart", Some("ours"), json!({})),
        )
        .await
        .unwrap();
        for _ in 0..3 {
            app().state.content_types().reload_from_db().await.unwrap();
            let listed: Vec<String> = tenant_scope::scope(scope_of(site.tenant), async {
                app().state.content_types().list()
            })
            .await
            .into_iter()
            .map(|t| t.machine_name)
            .filter(|name| names.contains(name))
            .collect();
            assert_eq!(
                listed,
                [&names[2], &names[4], &names[0], &names[3], &names[1]].map(String::clone)
            );
        }
    });
}

/// What the code ships is not the main site's to delete: its own copy goes, which
/// puts the type back, and then there is nothing left to delete.
#[test]
fn the_main_site_deletes_no_shipped_type() {
    run_test(async {
        let main = main_site();
        let name = type_name("voucher");
        shipped_content(&name, "Voucher").await;
        change(&main, &name, "Our voucher", "ours").await;
        assert!(ItemType::delete(&app().db, &name).await.unwrap());
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(reads(&main, &name).await.unwrap().0, "Voucher");
        let refused = ItemType::delete(&app().db, &name)
            .await
            .expect_err("a shipped type was deleted for every site");
        assert!(format!("{refused:#}").contains("shipped"), "{refused:#}");
        assert_eq!(reads(&main, &name).await.unwrap().0, "Voucher");
        assert!(
            !ItemType::delete(&app().db, &type_name("never"))
                .await
                .unwrap()
        );
    });
}

/// The search weights of a type stay while any site has a type of the name, and
/// go with the last. In a database of its own: a site another test makes is given
/// a copy of the template too.
#[test]
fn the_search_weights_go_with_the_last_type() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("bg57s5_weights").await;
        let pool = db.pool().clone();
        let site = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, 'a', 'a', 1)",
        )
        .bind(site)
        .execute(&pool)
        .await
        .unwrap();
        for sql in [
            "INSERT INTO item_type (type, label, plugin, settings, template) \
             VALUES ('almanac', 'Almanac', 'core', '{\"fields\": []}', TRUE)",
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
             SELECT id, 'almanac', 'Almanac', 'core', '{\"fields\": []}' FROM tenant \
             WHERE machine_name = 'a'",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        let weigh = async || {
            sqlx::query(
                "INSERT INTO search_field_config (id, bundle, field_name, weight) \
                 VALUES ($1, 'almanac', 'body_words', 'B')",
            )
            .bind(Uuid::now_v7())
            .execute(&pool)
            .await
        };
        weigh().await.expect("a weight");
        let weights = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM search_field_config WHERE bundle = 'almanac'")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert!(ItemType::delete(&pool, "almanac").await.unwrap());
        assert_eq!(weights().await, 1, "the site's copy lost its weight");
        let gone = tenant_scope::scope(scope_of(site), ItemType::delete(&pool, "almanac")).await;
        assert!(gone.unwrap());
        assert_eq!(weights().await, 0, "a weight of no type is left");
        assert!(weigh().await.is_err(), "a weight for a type nobody has");
    });
}

/// The first process of this database that waits for one `pid` holds a lock of.
async fn waiting_for(pool: &PgPool, pid: i32) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_locks WHERE NOT granted AND $1 = ANY (pg_blocking_pids(pid)) LIMIT 1",
    )
    .bind(pid)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn backend_of(tx: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(tx)
        .await
        .unwrap()
}

/// Until `task` waits for a lock `pid` holds, or is done without.
async fn settled<T>(pool: &PgPool, pid: i32, task: &tokio::task::JoinHandle<T>) {
    while !task.is_finished() && waiting_for(pool, pid).await.is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The last two types of a name deleted at once, by two sites, leave no search
/// weight, and so does a weight added while the last is deleted, whichever of the
/// two comes first.
#[test]
fn no_search_weight_outlives_two_transactions() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("bg57s5_weights2").await;
        let pool = db.pool().clone();
        for name in ["a", "b"] {
            sqlx::query(
                "INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)",
            )
            .bind(Uuid::now_v7())
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        }
        const WEIGH: &str = "INSERT INTO search_field_config (id, bundle, field_name, weight) \
                             VALUES (gen_random_uuid(), 'almanac', 'body_words', 'B')";
        const DELETE: &str = "DELETE FROM site_item_type s USING tenant t \
                              WHERE t.id = s.tenant_id AND s.type = 'almanac' \
                                AND t.machine_name = ";
        let own = async |sites: &[&str]| {
            sqlx::query(
                "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
                 SELECT id, 'almanac', 'Almanac', 'core', '{\"fields\": []}' FROM tenant \
                 WHERE machine_name = ANY($1)",
            )
            .bind(sites)
            .execute(&pool)
            .await
            .unwrap();
        };
        // `second` runs beside `first`, which is open, and is committed after it.
        let at_once = async |first: String, second: String| -> bool {
            let mut tx = pool.begin().await.unwrap();
            let holder = backend_of(&mut tx).await;
            sqlx::query(sqlx::AssertSqlSafe(first))
                .execute(&mut *tx)
                .await
                .unwrap();
            let mut other = pool.begin().await.unwrap();
            let beside = tokio::spawn(async move {
                let done = sqlx::query(sqlx::AssertSqlSafe(second))
                    .execute(&mut *other)
                    .await;
                (done, other)
            });
            settled(&pool, holder, &beside).await;
            tx.commit().await.unwrap();
            let (done, other) = beside.await.unwrap();
            if done.is_ok() {
                other.commit().await.unwrap();
            }
            done.is_ok()
        };
        let weights = async || -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM search_field_config WHERE bundle = 'almanac'")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let (a, b) = (format!("{DELETE}'a'"), format!("{DELETE}'b'"));

        own(&["a", "b"]).await;
        sqlx::query(WEIGH).execute(&pool).await.unwrap();
        assert!(at_once(a.clone(), b).await, "the second delete");
        assert_eq!(weights().await, 0, "two deletes at once left a weight");

        own(&["a"]).await;
        assert!(at_once(WEIGH.to_string(), a.clone()).await, "the delete");
        assert_eq!(weights().await, 0, "a weight written before the delete");

        own(&["a"]).await;
        assert!(
            !at_once(a, WEIGH.to_string()).await,
            "a weight for a type that was going"
        );
        assert_eq!(weights().await, 0, "a weight written beside the delete");
    });
}

/// A site that takes the main site's template again while the main site changes
/// it waits for the change, and is given it.
#[test]
fn a_template_taken_while_it_is_changed_is_the_changed_one() {
    run_test(async {
        let main = main_site();
        let name = type_name("gazette");
        app()
            .state
            .content_types()
            .create(&name, "Gazette", None, json!({ "fields": [] }))
            .await
            .unwrap();
        let site = seed_site("s5take").await;
        replace_own(&site, &name, "Ours", vec![]).await;
        let mut change = app().db.begin().await.unwrap();
        let holder = backend_of(&mut change).await;
        tenant_scope::scope(
            scope_of(main.tenant),
            ItemType::open_for_write(&mut change, &name),
        )
        .await
        .unwrap()
        .expect("the template");
        sqlx::query("UPDATE item_type SET label = 'New gazette' WHERE type = $1")
            .bind(&name)
            .execute(&mut *change)
            .await
            .unwrap();
        let (machine, kind) = (site.machine.clone(), name.clone());
        let taking = tokio::spawn(async move {
            site_templates::adopt(&app().db, &machine, "item_type", &kind, true).await
        });
        settled(&app().db, holder, &taking).await;
        change.commit().await.unwrap();
        taking.await.unwrap().expect("the site takes the template");
        // Taken as the command does, which leaves the server's cache to its own.
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(reads(&site, &name).await.unwrap().0, "New gazette");
    });
}

/// The default media type takes its plain name although some other site has a type
/// of it, and another where the asking site has.
#[test]
fn another_sites_type_takes_no_media_name() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("bg57s5_media").await;
        let pool = db.pool().clone();
        sqlx::query("DELETE FROM item_type WHERE kind = 'media'")
            .execute(&pool)
            .await
            .unwrap();
        let mut sites = Vec::new();
        for name in ["taken", "free"] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)",
            )
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
            sites.push(id);
        }
        sqlx::query(
            "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
             VALUES ($1, 'video', 'Our videos', 'core', '{\"fields\": []}')",
        )
        .bind(sites[0])
        .execute(&pool)
        .await
        .unwrap();
        let ensure = async |family: &str, site: Uuid| -> String {
            sqlx::query_scalar("SELECT media_type_ensure($1, $2)")
                .bind(family)
                .bind(site)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert_eq!(ensure("video", sites[1]).await, "video");
        assert_eq!(ensure("video", sites[0]).await, "media_video");
        assert_eq!(ensure("video", sites[1]).await, "video");
    });
}
