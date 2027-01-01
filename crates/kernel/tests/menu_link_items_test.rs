// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Menu links as items, and links that name an item (BG15 part 18).
//!
//! A `Link` value may name an item (`{"target_item": "<uuid>"}`) and then
//! prints that item's address as it is now, to the people who may see the item
//! and to nobody else. A menu link item is an item of kind `menu_link` in one
//! menu of one site: made through `ItemService` alone, seen and edited by the
//! rule of `access::menu_link`, drawn by `menu::item_links`, and in no listing
//! of content.
//!
//! Every test makes a site of its own on the `host` mode app and works in its
//! scope, so what it makes is on no other test's page and goes with the site.
//! Its content type is removed, with its items, when the test ends.
//!
//! Requires Postgres and Redis.

mod common;

use std::borrow::Cow;
use std::sync::{Arc, Mutex, Once};

use axum::body::to_bytes;
use axum::http::{Request, StatusCode, header};
use common::own_site::{OwnSite, host_app, own_site};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::config_storage::{
    ConfigEntity, ConfigItem, ConfigItemTranslation, ConfigStorage, DirectConfigStorage,
};
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::content::comment_kind::{CommentRefused, NewComment};
use trovato_kernel::content::menu_link_kind::{MENU_LINK_TYPE, MenuLinkRefused, NewMenuLink};
use trovato_kernel::menu::{MenuTreeLink, item_links};
use trovato_kernel::models::menu::Menu;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::services::menu_edit::{self, MenuError};
use trovato_kernel::services::site_menu;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tools::{self, Channel, Mode, Principal};
use uuid::Uuid;

/// The patterns addresses are made by, which the network has one set of.
static PATHAUTO: common::SiteLock = common::SiteLock::new("pathauto_patterns");

/// The end of the migration's file name; its number may change on a merge.
const MIGRATION: &str = "_menu_link_items.sql";

// =============================================================================
// Fixture
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

/// The site administrator, writing as the site's own account `id`.
fn admin(id: Uuid) -> UserContext {
    UserContext::administrator(id, vec!["administer site".to_string()])
}

fn holder(id: Uuid, permissions: &[&str]) -> UserContext {
    UserContext::authenticated(id, permissions.iter().map(|p| (*p).to_string()).collect())
}

/// What the owner of a hosted site holds that matters here.
fn owner(site: &Site) -> UserContext {
    holder(site.owner, &["access content", "administer site menus"])
}

/// Every grant that opens content, and none that opens a menu.
fn editor(id: Uuid) -> UserContext {
    holder(
        id,
        &[
            "access content",
            "view any content",
            "edit any content",
            "delete any content",
            "administer content",
            "view any menu_link",
            "edit any menu_link",
            "delete any menu_link",
            "create menu_link content",
        ],
    )
}

fn visitor() -> UserContext {
    let mut user = UserContext::anonymous();
    user.permissions.push("access content".to_string());
    user
}

/// A site of the test's own, its owner and its post type.
struct Site {
    own: OwnSite,
    owner: Uuid,
    post: String,
}

/// Make a site, and a content type with a `Link` field.
async fn site(label: &str) -> Site {
    let app = host_app();
    let own = own_site(label).await;
    let owner: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
            .bind(own.tenant)
            .fetch_one(&app.db)
            .await
            .expect("the site's owner");
    let post = post_type(app).await;
    Site { own, owner, post }
}

/// A content type every site has, with a `Link` field, removed with its items when the test
/// ends.
async fn post_type(app: &TestApp) -> String {
    let name = format!("bg15s_{}", suffix());
    let (pool, owned) = (app.db.clone(), name.clone());
    let registry = Arc::clone(app.state.content_types());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
        registry.invalidate(&owned);
    });
    app.state
        .content_types()
        .replace(
            &name,
            "BG15s post",
            None,
            json!({ "fields": [
                { "field_name": "field_link", "field_type": "Link", "label": "Link" },
            ] }),
        )
        .await
        .expect("make the post type");
    name
}

impl Site {
    /// A Live post of the site.
    async fn post(&self, title: &str, status: i16, fields: Value) -> anyhow::Result<Item> {
        self.own
            .within(
                host_app()
                    .state
                    .items()
                    .create(self.post_input(title, status, fields), &admin(self.owner)),
            )
            .await
    }

    fn post_input(&self, title: &str, status: i16, fields: Value) -> CreateItem {
        CreateItem {
            item_type: self.post.clone(),
            title: title.to_string(),
            author_id: self.owner,
            status: Some(status),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(fields),
            stage_id: Some(LIVE_STAGE_ID),
            language: Some("en".to_string()),
            log: None,
        }
    }

    async fn change(&self, id: Uuid, change: UpdateItem) -> anyhow::Result<Option<Item>> {
        self.own
            .within(
                host_app()
                    .state
                    .items()
                    .update(id, change, &admin(self.owner)),
            )
            .await
    }

    async fn set_status(&self, id: Uuid, status: i16) {
        self.change(
            id,
            UpdateItem {
                status: Some(status),
                ..change()
            },
        )
        .await
        .expect("change the status")
        .expect("the item");
    }

    /// Give `item` the address `alias` in `language`, in place of the one it had.
    async fn alias(&self, item: Uuid, language: &str, alias: &str) {
        let source = format!("/item/{item}");
        sqlx::query("DELETE FROM url_alias WHERE tenant_id = $1 AND source = $2 AND language = $3")
            .bind(self.own.tenant)
            .bind(&source)
            .bind(language)
            .execute(&host_app().db)
            .await
            .expect("drop the old address");
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed, \
             tenant_id) VALUES ($1, $2, $3, $4, $5, 0, 0, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(&source)
        .bind(alias)
        .bind(language)
        .bind(LIVE_STAGE_ID)
        .bind(self.own.tenant)
        .execute(&host_app().db)
        .await
        .expect("give the item an address");
        trovato_kernel::menu::invalidate_config_menus();
    }

    /// A page of the site as a visitor gets it.
    async fn page(&self, path: &str) -> (StatusCode, String) {
        let response = host_app().request(self.own.get(path)).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .expect("read the page");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn item_page(&self, id: Uuid) -> String {
        let (status, html) = self.page(&format!("/item/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        html
    }

    /// A page of the site as its owner gets it, signed in.
    async fn owners_page(&self, path: &str) -> String {
        const PASSWORD: &str = "test-password-123";
        let app = host_app();
        trovato_kernel::models::User::update_password(&app.db, self.owner, PASSWORD)
            .await
            .expect("set the owner's password");
        let ip = common::test_ip_for(&Uuid::now_v7().to_string());
        let request = |builder: axum::http::request::Builder, body: String| {
            builder
                .header(header::HOST, &self.own.host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(axum::body::Body::from(body))
                .expect("a request")
        };
        let signed_in = app
            .request(request(
                Request::post("/user/login/json"),
                json!({ "username": "owner", "password": PASSWORD }).to_string(),
            ))
            .await;
        assert_eq!(signed_in.status(), StatusCode::OK, "sign the owner in");
        let cookies = extract_cookies(&signed_in);
        let response = app
            .request_with_cookies(request(Request::get(path), String::new()), &cookies)
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .expect("read the page");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Make an empty menu of the site.
    async fn menu(&self, name: &str) {
        let made = self
            .own
            .within(async { Menu::named(name, name).insert(&host_app().db).await })
            .await
            .expect("make a menu");
        assert!(made, "the menu {name} is new");
    }

    async fn link(&self, new: NewMenuLink) -> anyhow::Result<Item> {
        self.link_as(new, &owner(self)).await
    }

    async fn link_as(&self, new: NewMenuLink, user: &UserContext) -> anyhow::Result<Item> {
        self.own
            .within(host_app().state.items().create_menu_link(new, user))
            .await
    }

    /// The links of `menu` that `viewer` gets, as the navigation draws them.
    async fn tree(&self, menu: &str, language: &str, viewer: &UserContext) -> Vec<MenuTreeLink> {
        let state = &host_app().state;
        self.own
            .within(async {
                let menus = item_links::load(state, &[menu], language)
                    .await
                    .expect("load the menu");
                menus.tree(state, viewer, menu, "/nowhere").await
            })
            .await
    }

    async fn may(&self, item: &Item, op: &str, user: &UserContext) -> bool {
        self.own
            .within(host_app().state.items().check_access(item, op, user))
            .await
            .expect("check access")
    }

    /// The targets `source` is indexed as naming, with the field that does.
    async fn references(&self, source: Uuid) -> Vec<(String, Uuid)> {
        sqlx::query_as(
            "SELECT field, target_id FROM item_reference WHERE source_id = $1 \
             ORDER BY field, target_id",
        )
        .bind(source)
        .fetch_all(&host_app().db)
        .await
        .expect("read the references")
    }

    async fn has_menu(&self, name: &str) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM menu WHERE tenant_id = $1 AND name = $2)")
            .bind(self.own.tenant)
            .bind(name)
            .fetch_one(&host_app().db)
            .await
            .expect("look for a menu")
    }

    async fn delete_menu(&self, name: &str) -> Result<(), MenuError> {
        self.own
            .within(menu_edit::delete_menu(
                &host_app().state,
                &owner(self),
                name,
            ))
            .await
    }
}

fn to_item(id: Uuid) -> Value {
    json!({ "target_item": id })
}

/// An edit that changes nothing.
fn change() -> UpdateItem {
    serde_json::from_value(json!({})).expect("an empty edit")
}

fn new_link(menu: &str, title: &str, link: Value) -> NewMenuLink {
    NewMenuLink::new(menu, title, link)
}

/// The refusals of field values `result` carries, as `(field, message)`.
fn refused<T: std::fmt::Debug>(result: anyhow::Result<T>) -> Vec<(String, String)> {
    let e = result.expect_err("refused");
    let Some(invalid) = e.downcast_ref::<InvalidFieldValues>() else {
        panic!("not a refusal of a field value: {e:#}");
    };
    invalid
        .0
        .iter()
        .map(|e| (e.field.clone(), e.message.clone()))
        .collect()
}

/// The refusal of a menu link `result` carries.
fn link_refused<T: std::fmt::Debug>(result: anyhow::Result<T>) -> MenuLinkRefused {
    let e = result.expect_err("refused");
    match e.downcast_ref::<MenuLinkRefused>() {
        Some(refused) => *refused,
        None => panic!("not a refusal of a menu link: {e:#}"),
    }
}

/// The refusal every kind but content gives a stage, naming this one.
fn live_only<T: std::fmt::Debug>(result: anyhow::Result<T>) {
    let e = result.expect_err("refused in a stage");
    let refused = e
        .downcast_ref::<trovato_kernel::content::kind::LiveOnly>()
        .expect("the stage refusal");
    assert_eq!(refused.kind, "menu_link");
}

fn drawn(tree: &[MenuTreeLink]) -> Vec<(&str, &str)> {
    tree.iter()
        .map(|link| (link.title.as_str(), link.path.as_str()))
        .collect()
}

// =============================================================================
// A link to an item
// =============================================================================

/// A `Link` field that names an item prints the item's address, the new one
/// once it changes, and the one of the page's language. Without a title of its
/// own it reads as the item does.
#[test]
fn a_link_field_that_names_an_item_prints_its_current_address() {
    run_test(async {
        let site = site("bg15s-field").await;
        let target = site
            .post("The target of it", 1, json!({}))
            .await
            .expect("a target");
        let tag = suffix();
        let (first, second) = (format!("/first-{tag}"), format!("/second-{tag}"));
        site.alias(target.id, "en", &first).await;
        let titled = site
            .post(
                "Titled",
                1,
                json!({ "field_link": {
                    "target_item": target.id, "title": "See it", "new_tab": true,
                } }),
            )
            .await
            .expect("a post with a link");
        let bare = site
            .post("Bare", 1, json!({ "field_link": to_item(target.id) }))
            .await
            .expect("a post with a bare link");

        let html = site.item_page(titled.id).await;
        assert!(html.contains(&format!("href=\"{first}\"")), "{html}");
        assert!(html.contains(">See it</a>"), "{html}");
        assert!(html.contains("target=\"_blank\""), "{html}");
        let html = site.item_page(bare.id).await;
        assert!(
            html.contains(&format!("href=\"{first}\">The target of it</a>")),
            "{html}"
        );

        site.alias(target.id, "en", &second).await;
        let html = site.item_page(titled.id).await;
        assert!(html.contains(&format!("href=\"{second}\"")), "{html}");
        assert!(!html.contains(&first), "{html}");

        let italian = format!("/secondo-{tag}");
        site.alias(target.id, "it", &italian).await;
        let (status, html) = site.page(&format!("/it/item/{}", titled.id)).await;
        assert_eq!(status, StatusCode::OK);
        let address = format!("/it{italian}");
        assert!(html.contains(&format!("href=\"{address}\"")), "{html}");
        assert!(!html.contains(&second), "{html}");
        // Followed as it is written, by a visitor nothing is known of.
        let (status, html) = site.page(&address).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("<html lang=\"it\""), "{html}");
        assert!(html.contains("The target of it"), "{html}");

        // And one that has no address in the language.
        let plain = site.post("Plain", 1, json!({})).await.expect("a target");
        let third = format!("/third-{tag}");
        site.alias(plain.id, "en", &third).await;
        let post = site
            .post("Third", 1, json!({ "field_link": to_item(plain.id) }))
            .await
            .expect("a post with a link");
        let (_, html) = site.page(&format!("/it/item/{}", post.id)).await;
        let address = format!("/it{third}");
        assert!(html.contains(&format!("href=\"{address}\"")), "{html}");
        let (status, html) = site.page(&address).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("<html lang=\"it\""), "{html}");
    });
}

/// The JSON API and the tools that read an item show no link to an item the
/// viewer may not see, and the API gives one they may its address.
#[test]
fn the_api_and_the_tools_show_no_link_to_a_hidden_item() {
    run_test(async {
        let site = site("bg15s-api").await;
        let target = site.post("Target", 0, json!({})).await.expect("a draft");
        let address = format!("/api-{}", suffix());
        site.alias(target.id, "en", &address).await;
        let link = json!({ "target_item": target.id, "title": "Follow me" });
        let post = site
            .post("Points", 1, json!({ "field_link": link }))
            .await
            .expect("a post with a link");
        let paths = [
            format!("/api/v1/item/{}", post.id),
            format!("/api/v1/items?type={}", site.post),
        ];
        for path in &paths {
            let (status, body) = site.page(path).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert!(body.contains(&post.id.to_string()), "{path}: {body}");
            assert!(!body.contains(&target.id.to_string()), "{path}: {body}");
            assert!(!body.contains("Follow me"), "{path}: {body}");
        }
        // The rows a gather answers with, as its JSON has them: the link of each
        // item, the whole `fields` or the field on its own.
        let gathered = async || {
            let mut links = Vec::new();
            for columns in [json!([]), json!([{ "field_name": "fields.field_link" }])] {
                let definition = json!({
                    "base_table": "item", "item_type": site.post, "fields": columns,
                    "sorts": [{ "field": "title", "direction": "desc" }],
                });
                let result = site
                    .own
                    .within(host_app().state.gather().execute_definition(
                        &serde_json::from_value(definition).expect("a gather"),
                        &Default::default(),
                        1,
                        Default::default(),
                        LIVE_STAGE_ID,
                        &trovato_kernel::gather::QueryContext {
                            viewer: Some(visitor()),
                            ..Default::default()
                        },
                    ))
                    .await
                    .expect("run the gather");
                let rows: Vec<Value> = result
                    .items
                    .iter()
                    .map(|row| {
                        let whole = row.pointer("/fields/field_link").cloned();
                        // On its own a field is its JSON as text.
                        let own = row.get("field_link").and_then(Value::as_str);
                        let own = own.map(|text| serde_json::from_str(text).expect("JSON"));
                        whole.or(own).unwrap_or_default()
                    })
                    .collect();
                if !links.is_empty() {
                    assert_eq!(links, rows, "{columns}");
                }
                links = rows;
            }
            links
        };
        assert_eq!(gathered().await, [json!(null)]);
        let got = async || {
            site.own
                .within(tools::invoke(
                    &host_app().state,
                    &Principal::session(site.owner),
                    Channel::Api,
                    "item_get",
                    json!({ "id": post.id }),
                    Mode::Execute,
                ))
                .await
                .expect("item_get")
                .into_value()
        };

        site.set_status(target.id, 1).await;
        for path in &paths {
            let (_, body) = site.page(path).await;
            let body: Value = serde_json::from_str(&body).expect("JSON");
            let listed = body["data"].as_array().or(body["items"].as_array());
            let item = listed.map_or(&body, |items| {
                let item = items.iter().find(|item| item["id"] == json!(post.id));
                item.expect("the post")
            });
            assert_eq!(
                item["fields"]["field_link"],
                json!({ "uri": address, "title": "Follow me" }),
                "{path}"
            );
        }
        assert_eq!(gathered().await, [json!(null), link.clone()], "a shown one");
        // A tool's caller may write it back, so it is as it is stored.
        assert_eq!(got().await["fields"]["field_link"], link);

        site.own
            .within(
                host_app()
                    .state
                    .items()
                    .delete(target.id, &admin(site.owner)),
            )
            .await
            .expect("delete the target");
        assert_eq!(got().await["fields"], json!({}));
    });
}

/// No search index holds the text of a link to an item: one index serves every
/// visitor, and the item may be hidden from some. The text of a link to an
/// address is searched.
#[test]
fn the_text_of_a_link_to_an_item_is_not_searched() {
    run_test(async {
        let site = site("bg15s-words").await;
        let app = host_app();
        let hidden = site.post("Target", 0, json!({})).await.expect("a draft");
        let (secret, plain) = (format!("zs{}", suffix()), format!("zp{}", suffix()));
        let to_hidden = site
            .post(
                "Points",
                1,
                json!({ "field_link": { "target_item": hidden.id, "title": secret } }),
            )
            .await
            .expect("a post with a link");
        let to_address = site
            .post(
                "Leads",
                1,
                json!({ "field_link": { "uri": "/about", "title": plain } }),
            )
            .await
            .expect("a post with an address");
        let documents = site
            .own
            .within(async {
                trovato_kernel::cron::indexable_documents(&app.db, app.state.items())
                    .await
                    .expect("the search index's documents")
            })
            .await;
        let holding = |word: &str| {
            documents
                .iter()
                .map(|document| format!("{document:?}"))
                .filter(|document| document.contains(word))
                .count()
        };
        assert_eq!((holding(&secret), holding(&plain)), (0, 1));
        for (id, word, found) in [
            (to_hidden.id, &secret, false),
            (to_address.id, &plain, true),
        ] {
            let matches: bool = sqlx::query_scalar(
                "SELECT search_vector @@ plainto_tsquery('english', $2) FROM item WHERE id = $1",
            )
            .bind(id)
            .bind(word)
            .fetch_one(&app.db)
            .await
            .expect("read the vector");
            assert_eq!(matches, found, "{word}");
        }
    });
}

/// A media item of the test's own type, published, with a file.
async fn media(site: &Site) -> (Item, Uuid) {
    let app = host_app();
    let media_type = format!("bg15s_media_{}", suffix());
    let (pool, owned) = (app.db.clone(), media_type.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM file_managed WHERE media_id IN (SELECT id FROM item WHERE type = $1)",
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings, kind) \
         VALUES ($1, 'Media', 'core', '{\"fields\": []}', 'media')",
    )
    .bind(&media_type)
    .execute(&app.db)
    .await
    .expect("a media type");
    let mut input = site.post_input("A picture", 1, json!({}));
    input.item_type = media_type;
    // Somebody else's.
    input.author_id = Uuid::nil();
    let item = site
        .own
        .within(Item::create(&app.db, input))
        .await
        .expect("a media item");
    let file = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed, tenant_id, media_id) \
         VALUES ($1, $2, 'a.png', $3, 'image/png', 1, 1, 0, 0, $4, $5)",
    )
    .bind(file)
    .bind(Uuid::nil())
    .bind(format!("local://bg15s/{file}.png"))
    .bind(site.own.tenant)
    .bind(item.id)
    .execute(&app.db)
    .await
    .expect("its file");
    (item, file)
}

/// A link to a media item is no use of it: whoever may write a page cannot open
/// a picture of somebody else's by linking to it, neither the item nor its file,
/// and the link itself stays hidden. A field that shows the picture opens both.
#[test]
fn a_link_to_a_media_item_opens_it_to_nobody() {
    run_test(async {
        let site = site("bg15s-media").await;
        let app = host_app();
        let (picture, file) = media(&site).await;
        let post = site
            .post(
                "Points",
                1,
                json!({ "field_link": { "target_item": picture.id, "title": "Follow me" } }),
            )
            .await
            .expect("a post with a link");
        assert_eq!(
            site.references(post.id).await,
            [("field_link".to_string(), picture.id)]
        );
        // Whether a listing's rule, the check and the file's say `viewer` may
        // see it.
        let seen = async |viewer: &UserContext| {
            let checked = site.may(&picture, "view", viewer).await;
            site.own
                .within(async {
                    let facts = trovato_kernel::access::ViewerFacts::of(viewer);
                    let rule =
                        trovato_kernel::access::sql::site_rule_sql(&facts, "view", &[], "$2");
                    let listed: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                        "SELECT {} FROM item WHERE id = $1 AND $2::uuid IS NOT DISTINCT FROM $2",
                        rule.as_sql()
                    )))
                    .bind(picture.id)
                    .bind(viewer.id)
                    .fetch_one(&app.db)
                    .await
                    .expect("run the rule");
                    let served = app
                        .state
                        .items()
                        .servable_files_by_id(&[file], str::to_string, viewer, None)
                        .await
                        .expect("decide the file");
                    (checked, listed, served.contains_key(&file))
                })
                .await
        };
        for viewer in [visitor(), editor(site.owner)] {
            assert_eq!(seen(&viewer).await, (false, false, false));
        }
        assert!(!site.item_page(post.id).await.contains("Follow me"));

        sqlx::query(
            "INSERT INTO item_reference \
             (target_id, source_id, field, stage_id, source_live_published, tenant_id) \
             VALUES ($1, $2, 'field_image', $3, TRUE, $4)",
        )
        .bind(picture.id)
        .bind(post.id)
        .bind(LIVE_STAGE_ID)
        .bind(site.own.tenant)
        .execute(&app.db)
        .await
        .expect("a field that shows it");
        for viewer in [visitor(), editor(site.owner)] {
            assert_eq!(seen(&viewer).await, (true, true, true));
        }
        assert!(site.item_page(post.id).await.contains("Follow me"));
    });
}

/// A list of one link to an item is that link, stored as one: in the index, in
/// the menu and to the rule that hides it.
#[test]
fn a_list_of_one_link_to_an_item_is_stored_as_the_link() {
    run_test(async {
        let site = site("bg15s-one").await;
        site.menu("side").await;
        let target = site.post("Target", 1, json!({})).await.expect("a post");
        let list = json!([to_item(target.id)]);
        let post = site
            .post("Post", 1, json!({ "field_link": list }))
            .await
            .expect("a post with a list of one");
        let link = site
            .link(new_link("side", "Link", list))
            .await
            .expect("a menu link with a list of one");
        for (item, field) in [(&post, "field_link"), (&link, "link")] {
            assert_eq!(item.fields[field], to_item(target.id));
            assert_eq!(
                site.references(item.id).await,
                [(field.to_string(), target.id)]
            );
        }
        let path = format!("/item/{}", target.id);
        let tree = site.tree("side", "en", &visitor()).await;
        assert_eq!(drawn(&tree), [("Link", path.as_str())]);
        assert!(site.may(&link, "view", &visitor()).await);
        site.set_status(target.id, 0).await;
        assert!(site.tree("side", "en", &visitor()).await.is_empty());
        assert!(!site.may(&link, "view", &visitor()).await);
    });
}

/// A link to an item the viewer may not see prints nothing: not its address,
/// not its title, not the field. It is there again once the item is.
#[test]
fn a_link_field_prints_nothing_of_an_item_the_viewer_may_not_see() {
    run_test(async {
        let site = site("bg15s-hidden").await;
        let word = format!("Unseen{}", suffix());
        let target = site.post(&word, 0, json!({})).await.expect("a draft");
        let post = site
            .post(
                "Points",
                1,
                json!({ "field_link": { "target_item": target.id, "title": "Follow me" } }),
            )
            .await
            .expect("a post with a link");
        let html = site.item_page(post.id).await;
        for part in [word.as_str(), "Follow me", &target.id.to_string()] {
            assert!(!html.contains(part), "{part} is shown: {html}");
        }

        site.set_status(target.id, 1).await;
        let html = site.item_page(post.id).await;
        assert!(html.contains(">Follow me</a>"), "{html}");

        site.own
            .within(
                host_app()
                    .state
                    .items()
                    .delete(target.id, &admin(site.owner)),
            )
            .await
            .expect("delete the target");
        let html = site.item_page(post.id).await;
        assert!(!html.contains("Follow me"), "a link to nothing: {html}");
    });
}

/// A link value that names an item and an address, names no item of the site,
/// or names a menu link, is refused at its field on every way an item is
/// written, and nothing is stored.
#[test]
fn a_link_that_cannot_be_is_refused_on_every_write_path() {
    run_test(async {
        let site_a = site("bg15s-refuse").await;
        let site_b = site("bg15s-other").await;
        let app = host_app();
        let own = site_a.post("Own", 1, json!({})).await.expect("a post");
        let theirs = site_b.post("Theirs", 1, json!({})).await.expect("a post");
        site_a.menu("side").await;
        let link_item = site_a
            .link(new_link("side", "A link", json!({ "uri": "/x" })))
            .await
            .expect("a menu link");

        let bad = [
            json!({ "target_item": own.id, "uri": "/about" }),
            to_item(theirs.id),
            to_item(Uuid::now_v7()),
            to_item(link_item.id),
            json!({ "target_item": "not an id" }),
            json!({ "target_item": 7 }),
            json!({ "title": "Nowhere" }),
        ];
        for (at, value) in bad.iter().enumerate() {
            let fields = json!({ "field_link": value });
            // Create.
            let errors = refused(site_a.post("Bad", 1, fields.clone()).await);
            assert_eq!(errors[0].0, "field_link", "{value}: {errors:?}");
            // Update.
            let errors = refused(
                site_a
                    .change(
                        own.id,
                        UpdateItem {
                            fields: Some(fields.clone()),
                            ..change()
                        },
                    )
                    .await,
            );
            assert_eq!(errors[0].0, "field_link", "{value}: {errors:?}");
            // A menu link item, made and changed.
            let errors = refused(site_a.link(new_link("side", "Bad", value.clone())).await);
            assert_eq!(errors[0].0, "link", "{value}: {errors:?}");
            let errors = refused(
                site_a
                    .change(
                        link_item.id,
                        UpdateItem {
                            fields: Some(json!({ "link": value })),
                            ..change()
                        },
                    )
                    .await,
            );
            assert_eq!(errors[0].0, "link", "{value}: {errors:?}");
            // `trovato import`.
            let line = json!({
                "type": "item", "id": Uuid::now_v7(), "item_type": site_a.post,
                "title": format!("Imported {at}"), "author_id": site_a.owner,
                "created": 1_388_534_400, "changed": 1_388_534_400, "fields": fields,
            });
            let e = site_a
                .own
                .within(trovato_kernel::import::import(
                    &app.state,
                    format!("{line}\n").as_bytes(),
                    false,
                ))
                .await
                .expect_err("the import is refused");
            assert!(format!("{e:#}").contains("Link"), "{value}: {e:#}");
            // Config import.
            let dir = tempfile::tempdir().expect("a directory");
            let id = Uuid::now_v7();
            let entity = json!({
                "id": id, "type": site_a.post, "title": "Configured", "status": 1,
                "fields": fields,
            });
            std::fs::write(
                dir.path().join(format!("item.{id}.yml")),
                entity.to_string(),
            )
            .expect("write the set");
            let e = site_a
                .own
                .within(async {
                    let storage = DirectConfigStorage::new(app.db.clone());
                    config_yaml::import_config(&storage, &app.db, dir.path(), false).await
                })
                .await
                .expect_err("the set is refused");
            assert!(format!("{e:#}").contains("Link"), "{value}: {e:#}");
            // One item stored on its own.
            let item: ConfigItem = serde_json::from_value(entity).expect("a config item");
            let stored = site_a
                .own
                .within(async {
                    DirectConfigStorage::new(app.db.clone())
                        .save(&ConfigEntity::Item(item))
                        .await
                })
                .await;
            assert!(stored.is_err(), "{value} was stored");
        }
        let posts: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE type = $1")
            .bind(&site_a.post)
            .fetch_one(&app.db)
            .await
            .expect("count the posts");
        assert_eq!(posts, 1, "nothing refused is stored");
    });
}

/// A translation's link is judged as the item's own is, by the translation
/// form and by a config import, where the field says it differs by language. In
/// any other field a translation has the item's link, and no address of its own.
#[test]
fn a_translated_link_that_cannot_be_is_refused() {
    run_test(async {
        let site = site("bg15s-translate").await;
        let app = host_app();
        common::ensure_translation_table(app);
        let target = site.post("Target", 1, json!({})).await.expect("a post");
        let post = site.post("Post", 1, json!({})).await.expect("a post");
        let translate = |value: Value| {
            let fields = json!({ "field_link": value });
            let (site, id) = (&site, post.id);
            async move {
                site.own
                    .within(app.state.items().save_translation(
                        id,
                        "it",
                        "Tradotto",
                        &fields,
                        &admin(site.owner),
                    ))
                    .await
            }
        };
        let bad = [
            json!({ "target_item": target.id, "uri": "/about" }),
            to_item(Uuid::now_v7()),
        ];
        for value in &bad {
            let saved = translate(value.clone()).await.expect("saved without it");
            assert_eq!(saved.fields, json!({}), "{value}");
        }
        app.state
            .content_types()
            .replace(
                &site.post,
                "BG15s post",
                None,
                json!({ "fields": [
                    { "field_name": "field_link", "field_type": "Link", "label": "Link",
                      "settings": { "translatable": true } },
                ] }),
            )
            .await
            .expect("let the link differ by language");
        for value in &bad {
            let errors = refused(translate(value.clone()).await);
            assert_eq!(errors[0].0, "field_link", "{value}: {errors:?}");
            let translation: ConfigItemTranslation = serde_json::from_value(json!({
                "item_id": post.id, "language": "it", "title": "Tradotto",
                "fields": { "field_link": value },
            }))
            .expect("a config translation");
            let saved = site
                .own
                .within(async {
                    DirectConfigStorage::new(app.db.clone())
                        .save(&ConfigEntity::ItemTranslation(translation))
                        .await
                })
                .await;
            assert!(saved.is_err(), "{value} was stored");
        }
        // An address alone is stored as it is in the file, as it always was, and
        // judged when it is shown.
        let kept: ConfigItemTranslation = serde_json::from_value(json!({
            "item_id": post.id, "language": "it", "title": "Tradotto",
            "fields": { "field_link": { "uri": "javascript:alert(1)", "title": "Old" } },
        }))
        .expect("a config translation");
        site.own
            .within(async {
                DirectConfigStorage::new(app.db.clone())
                    .save(&ConfigEntity::ItemTranslation(kept))
                    .await
            })
            .await
            .expect("a value an earlier release exported");
        translate(to_item(target.id))
            .await
            .expect("a link to an item is one a translation may have");
    });
}

/// An import may name an item a later record brings, and is refused when none
/// does.
#[test]
fn an_import_may_link_to_an_item_a_later_record_brings() {
    run_test(async {
        let site = site("bg15s-later").await;
        let app = host_app();
        let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
        let record = |id: Uuid, fields: Value| {
            json!({
                "type": "item", "id": id, "item_type": site.post, "title": "Imported",
                "author_id": site.owner, "created": 1_388_534_400, "changed": 1_388_534_400,
                "fields": fields,
            })
        };
        let lines = format!(
            "{}\n{}\n",
            record(first, json!({ "field_link": to_item(second) })),
            record(second, json!({})),
        );
        site.own
            .within(trovato_kernel::import::import(
                &app.state,
                lines.as_bytes(),
                false,
            ))
            .await
            .expect("import both");
        assert_eq!(
            site.references(first).await,
            [("field_link".to_string(), second)]
        );
    });
}

/// A config set may link to an item a later file holds. When that file fails,
/// the item with the link is left without it, and the import says so for both.
#[test]
fn a_config_import_leaves_no_link_to_an_item_that_did_not_come() {
    run_test(async {
        let site = site("bg15s-set").await;
        let app = host_app();
        let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
        let dir = tempfile::tempdir().expect("a directory");
        let write = |id: Uuid, item_type: &str, fields: Value| {
            let entity = json!({
                "id": id, "type": item_type, "title": "Set", "status": 1, "fields": fields,
            });
            std::fs::write(
                dir.path().join(format!("item.{id}.yml")),
                entity.to_string(),
            )
            .expect("write the set");
        };
        let import = async || {
            site.own
                .within(async {
                    let storage = DirectConfigStorage::new(app.db.clone());
                    config_yaml::import_config(&storage, &app.db, dir.path(), false).await
                })
                .await
        };
        write(first, &site.post, json!({ "field_link": to_item(second) }));
        // A menu link names no menu in a file, which only its save finds out.
        write(second, MENU_LINK_TYPE, json!({ "link": { "uri": "/x" } }));
        let told = format!("{:#}", import().await.expect_err("one file fails"));
        for id in [first, second] {
            assert!(told.contains(&format!("item.{id}.yml")), "{told}");
        }
        let stored: Vec<(Uuid, Value)> =
            sqlx::query_as("SELECT id, fields FROM item WHERE type = $1")
                .bind(&site.post)
                .fetch_all(&app.db)
                .await
                .expect("read the items");
        assert_eq!(stored, [(first, json!({}))], "no link to nothing");

        // With the file put right the same set links them, each to the other.
        write(second, &site.post, json!({ "field_link": to_item(first) }));
        import().await.expect("the set is whole");
        for (from, to) in [(first, second), (second, first)] {
            assert_eq!(
                site.references(from).await,
                [("field_link".to_string(), to)]
            );
        }
    });
}

/// The item a link names has its row in the reference index, which goes when
/// the link names another, or an address.
#[test]
fn a_links_target_is_in_the_reference_index() {
    run_test(async {
        let site = site("bg15s-refs").await;
        let one = site.post("One", 1, json!({})).await.expect("a post");
        let two = site.post("Two", 1, json!({})).await.expect("a post");
        site.menu("side").await;
        let post = site
            .post("Post", 1, json!({ "field_link": to_item(one.id) }))
            .await
            .expect("a post with a link");
        let link = site
            .link(new_link("side", "Link", to_item(one.id)))
            .await
            .expect("a menu link");
        for (id, field) in [(post.id, "field_link"), (link.id, "link")] {
            assert_eq!(site.references(id).await, [(field.to_string(), one.id)]);
            let put = |value: Value| UpdateItem {
                fields: Some(json!({ field: value })),
                ..change()
            };
            site.change(id, put(to_item(two.id))).await.expect("change");
            assert_eq!(site.references(id).await, [(field.to_string(), two.id)]);
            site.change(id, put(json!({ "uri": "/about" })))
                .await
                .expect("change");
            assert_eq!(site.references(id).await, []);
        }
    });
}

// =============================================================================
// Menu links
// =============================================================================

/// A menu link to an item leads to its address of now, in the page's language;
/// the links come by weight, each under its parent.
#[test]
fn a_menu_link_follows_the_item_it_names() {
    run_test(async {
        let site = site("bg15s-menu").await;
        let target = site.post("Target", 1, json!({})).await.expect("a post");
        let tag = suffix();
        let (first, second) = (format!("/one-{tag}"), format!("/two-{tag}"));
        site.alias(target.id, "en", &first).await;
        site.menu("side").await;
        // The links the site was made with, which follow the plugins it runs.
        let main = site.tree("main", "en", &visitor()).await;
        let mut plain = new_link("side", "Elsewhere", json!({ "uri": "/elsewhere" }));
        plain.weight = 5;
        let plain = site.link(plain).await.expect("a link to a path");
        let top = site
            .link(new_link("side", "Top", to_item(target.id)))
            .await
            .expect("a link to an item");
        let mut under = new_link("side", "Away", json!({ "uri": "https://example.com/" }));
        under.parent = Some(plain.id);
        site.link(under).await.expect("a link under a link");

        let viewer = visitor();
        let tree = site.tree("side", "en", &viewer).await;
        assert_eq!(
            drawn(&tree),
            [("Top", first.as_str()), ("Elsewhere", "/elsewhere")]
        );
        assert_eq!(drawn(&tree[1].children), [("Away", "https://example.com/")]);

        site.alias(target.id, "en", &second).await;
        let tree = site.tree("side", "en", &viewer).await;
        assert_eq!(tree[0].path, second);

        let italian = format!("/uno-{tag}");
        site.alias(target.id, "it", &italian).await;
        let tree = site.tree("side", "it", &viewer).await;
        assert_eq!(tree[0].path, format!("/it{italian}"));

        // Another menu of the site has none of them, only what it had, and a link
        // stays one of its own menu.
        assert_eq!(drawn(&site.tree("main", "en", &viewer).await), drawn(&main));
        let kept: Option<String> = sqlx::query_scalar("SELECT menu_name FROM item WHERE id = $1")
            .bind(top.id)
            .fetch_one(&host_app().db)
            .await
            .expect("read the menu");
        assert_eq!(kept.as_deref(), Some("side"));
    });
}

/// The translated title of an item is read for the site it is on alone: a link
/// may be a path somebody typed, with any id in it.
#[test]
fn a_translated_title_stays_on_its_site() {
    run_test(async {
        let site_a = site("bg15s-words-a").await;
        let site_b = site("bg15s-words-b").await;
        let app = host_app();
        common::ensure_translation_table(app);
        let post = site_a.post("Post", 1, json!({})).await.expect("a post");
        site_a
            .own
            .within(app.state.items().save_translation(
                post.id,
                "it",
                "Tradotto",
                &json!({}),
                &admin(site_a.owner),
            ))
            .await
            .expect("translate it");
        for (site, count) in [(&site_a, 1), (&site_b, 0)] {
            let titles = site
                .own
                .within(app.state.items().translated_titles_for(&[post.id], "it"))
                .await
                .expect("read the titles");
            assert_eq!(titles.len(), count);
        }
    });
}

/// A menu link has no page and gets no address, made or changed, whatever
/// pattern its type is given.
#[test]
fn a_menu_link_gets_no_address() {
    run_test(async {
        PATHAUTO.hold().await;
        let site = site("bg15s-noalias").await;
        let app = host_app();
        site.menu("side").await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query(
                "UPDATE site_config SET value = value - 'menu_link' WHERE key = 'pathauto_patterns'",
            )
            .execute(&pool)
            .await;
        });
        sqlx::query(
            "INSERT INTO site_config (tenant_id, key, value) \
             VALUES ($1, 'pathauto_patterns', '{\"menu_link\": \"links/[title]\"}') \
             ON CONFLICT (tenant_id, key) DO UPDATE SET value = site_config.value || EXCLUDED.value",
        )
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&app.db)
        .await
        .expect("set a pattern");
        let link = site
            .link(new_link("side", "Link", json!({ "uri": "/x" })))
            .await
            .expect("a link");
        site.change(
            link.id,
            UpdateItem {
                title: Some("Renamed".to_string()),
                ..change()
            },
        )
        .await
        .expect("rename it");
        let addresses: i64 = sqlx::query_scalar("SELECT count(*) FROM url_alias WHERE source = $1")
            .bind(format!("/item/{}", link.id))
            .fetch_one(&app.db)
            .await
            .expect("count its addresses");
        assert_eq!(addresses, 0);
    });
}

/// A menu draws a link for exactly the people the item check lets view it,
/// while it is enabled: the two read the same facts by different statements.
#[test]
fn a_menu_draws_what_the_check_shows() {
    run_test(async {
        let site = site("bg15s-same").await;
        site.menu("side").await;
        let open = site.post("Open", 1, json!({})).await.expect("a post");
        let draft = site.post("Draft", 0, json!({})).await.expect("a draft");
        let gone = site.post("Gone", 1, json!({})).await.expect("a post");
        let (picture, _) = media(&site).await;
        let alias = format!("/same-{}", suffix());
        site.alias(draft.id, "en", &alias).await;
        let mut links = Vec::new();
        for (at, value) in [
            to_item(open.id),
            to_item(draft.id),
            to_item(gone.id),
            to_item(picture.id),
            json!({ "uri": "/path?a=b#c" }),
            json!({ "uri": alias }),
            json!({ "uri": format!("/item/{}", open.id) }),
            json!({ "uri": "/admin/people" }),
            json!({ "uri": "https://example.com/" }),
        ]
        .into_iter()
        .enumerate()
        {
            for enabled in [true, false] {
                let mut new = new_link("side", &format!("Link {at} {enabled}"), value.clone());
                new.enabled = enabled;
                links.push(site.link(new).await.expect("a link"));
            }
        }
        site.own
            .within(host_app().state.items().delete(gone.id, &admin(site.owner)))
            .await
            .expect("delete a target");
        let mut hidden = 0;
        for (who, user) in [
            ("a visitor", visitor()),
            ("nobody", UserContext::anonymous()),
            ("an editor", editor(site.owner)),
            (
                "the author of drafts",
                holder(
                    site.owner,
                    &["access content", "view own unpublished content"],
                ),
            ),
            ("the owner", owner(&site)),
        ] {
            let mut drawn: Vec<String> = site
                .tree("side", "en", &user)
                .await
                .into_iter()
                .map(|link| link.title)
                .collect();
            drawn.sort();
            let mut shown = Vec::new();
            for link in links.iter().filter(|link| link.status == 1) {
                // One whose item is gone is on its editors' screen, and leads
                // nowhere, so it is drawn for nobody.
                if site.may(link, "view", &user).await && link.fields["link"] != to_item(gone.id) {
                    shown.push(link.title.clone());
                } else {
                    hidden += 1;
                }
            }
            shown.sort();
            assert_eq!(drawn, shown, "{who}");
        }
        assert!(hidden > 0, "something is hidden from somebody");
    });
}

/// Who sees and changes a menu link: an enabled one is seen by whoever may
/// follow it, a disabled one by the people who may change the site's menus,
/// who alone make, change and delete one. No grant on content is such a right,
/// and neither is that right on another site.
#[test]
fn a_menu_link_is_its_own_sites_menu_editors_to_change() {
    run_test(async {
        let site_a = site("bg15s-access").await;
        let site_b = site("bg15s-access-b").await;
        site_a.menu("side").await;
        let draft = site_a.post("Draft", 0, json!({})).await.expect("a draft");
        let open = site_a
            .link(new_link("side", "Open", json!({ "uri": "/open" })))
            .await
            .expect("an enabled link");
        let mut off = new_link("side", "Off", json!({ "uri": "/off" }));
        off.enabled = false;
        let off = site_a.link(off).await.expect("a disabled link");
        let closed = site_a
            .link(new_link("side", "Closed", to_item(draft.id)))
            .await
            .expect("a link to a draft");

        let (own, network) = (owner(&site_a), holder(site_a.owner, &["administer menus"]));
        let content = editor(site_a.owner);
        for (who, user) in [
            ("a visitor", &visitor()),
            // The author of every link here, without the right to edit menus.
            ("an editor", &content),
            ("the network's permission", &network),
        ] {
            assert!(
                site_a.may(&open, "view", user).await || who.starts_with("the"),
                "{who}"
            );
            assert!(!site_a.may(&off, "view", user).await, "{who}");
            for link in [&open, &off, &closed] {
                for op in ["edit", "update", "delete"] {
                    assert!(!site_a.may(link, op, user).await, "{who} may {op}");
                }
            }
            let made = site_a
                .link_as(new_link("side", "No", json!({ "uri": "/no" })), user)
                .await;
            assert_eq!(link_refused(made), MenuLinkRefused::Denied, "{who}");
        }
        assert!(!site_a.may(&closed, "view", &visitor()).await);
        for link in [&open, &off, &closed] {
            for op in ["view", "edit", "update", "delete"] {
                assert!(site_a.may(link, op, &own).await, "the owner may {op}");
            }
        }

        // The other site's owner, on their own site and reaching across.
        let other = owner(&site_b);
        let items = host_app().state.items();
        for link in [&open, &off, &closed] {
            for op in ["view", "edit", "update", "delete"] {
                assert!(!site_b.may(link, op, &other).await, "another site may {op}");
            }
            assert!(
                site_b
                    .own
                    .within(items.load(link.id))
                    .await
                    .expect("load")
                    .is_none()
            );
            assert!(
                !site_b
                    .own
                    .within(items.delete(link.id, &other))
                    .await
                    .expect("nothing to delete")
            );
        }
        assert!(site_b.tree("side", "en", &other).await.is_empty());

        // What each is drawn.
        let tree = site_a.tree("side", "en", &visitor()).await;
        assert_eq!(drawn(&tree), [("Open", "/open")]);
        let titles: Vec<String> = site_a
            .tree("side", "en", &own)
            .await
            .into_iter()
            .map(|link| link.title)
            .collect();
        assert_eq!(titles, ["Closed", "Open"], "a menu draws no disabled link");

        // The owner changes and deletes them.
        let edit = UpdateItem {
            title: Some("Renamed".to_string()),
            status: Some(0),
            ..change()
        };
        let renamed = site_a
            .own
            .within(items.update(open.id, edit, &own))
            .await
            .expect("the owner edits")
            .expect("the link");
        assert_eq!((renamed.title.as_str(), renamed.status), ("Renamed", 0));
        assert!(
            site_a
                .own
                .within(items.delete(off.id, &own))
                .await
                .expect("the owner deletes")
        );
    });
}

/// The rule in SQL ([`trovato_kernel::access::sql::SiteRule::link_sql`]) admits
/// no link the check refuses, whoever asks, and what it leaves to the check is a
/// link to a path alone. For the people who may change the menus, and for a link
/// to a post, the two are the same.
#[test]
fn the_link_rule_in_sql_agrees_with_the_check() {
    run_test(async {
        let site = site("bg15s-sql").await;
        site.menu("side").await;
        let mut links = Vec::new();
        for status in [1, 0] {
            let post = site.post("Post", status, json!({})).await.expect("a post");
            for (enabled, link) in [
                (true, to_item(post.id)),
                (false, to_item(post.id)),
                (true, json!({ "uri": "/path" })),
            ] {
                let to_path = link.get("uri").is_some();
                let mut new = new_link("side", "Link", link);
                new.enabled = enabled;
                links.push((site.link(new).await.expect("a link"), to_path));
            }
        }
        let ids: Vec<Uuid> = links.iter().map(|(link, _)| link.id).collect();
        let nobody = Uuid::now_v7();
        let mut seen = 0;
        for (who, user) in [
            ("a visitor", visitor()),
            ("nobody", UserContext::anonymous()),
            ("the owner", owner(&site)),
            ("the author, an editor", editor(site.owner)),
            ("another editor", editor(nobody)),
            (
                "the author of drafts",
                holder(site.owner, &["view own unpublished content"]),
            ),
            (
                "the network's menu editor",
                holder(nobody, &["administer menus"]),
            ),
        ] {
            for op in ["view", "edit", "update", "delete", "create", "publish"] {
                let viewer = trovato_kernel::access::ViewerFacts::of(&user);
                let admitted: Vec<Uuid> = site
                    .own
                    .within(async {
                        let rule =
                            trovato_kernel::access::sql::site_rule_sql(&viewer, op, &[], "$2");
                        let sql = rule.link_sql().map_or("FALSE", |(sql, _)| sql);
                        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                            "SELECT id FROM item WHERE id = ANY($1) AND {sql} \
                             AND $2::uuid IS NOT DISTINCT FROM $2"
                        )))
                        .bind(&ids)
                        .bind(user.id)
                        .fetch_all(&host_app().db)
                        .await
                        .expect("run the rule")
                    })
                    .await;
                for (link, to_path) in &links {
                    let checked = site.may(link, op, &user).await;
                    let admitted = admitted.contains(&link.id);
                    assert!(checked || !admitted, "{who}, {op}: SQL admits too much");
                    if !to_path || user.can("administer site menus") {
                        assert_eq!(admitted, checked, "{who}, {op}");
                    }
                    seen += usize::from(admitted);
                }
            }
        }
        assert!(seen > 0, "the rule admits something");
    });
}

/// The permission a menu link asks for is the one that opens the menu screens
/// where the request is: the network's on a single site, the site's own on a
/// hosted site.
#[test]
fn the_right_is_the_one_that_opens_the_menu_screens() {
    run_test(async {
        let site = site("bg15s-right").await;
        let here = site
            .own
            .within(async { site_menu::permission_here() })
            .await;
        assert_eq!(here, "administer site menus");
        assert_eq!(site_menu::permission_here(), "administer menus");
        site.menu("side").await;
        let mut off = new_link("side", "Off", json!({ "uri": "/off" }));
        off.enabled = false;
        let off = site.link(off).await.expect("a disabled link");
        let user = holder(site.owner, &[here]);
        assert!(site.may(&off, "view", &user).await);
        // Outside any site's scope the same link asks for the other one.
        let app = host_app();
        let network = holder(site.owner, &["administer menus"]);
        assert!(
            app.state
                .items()
                .check_access(&off, "edit", &network)
                .await
                .expect("check access")
        );
        assert!(
            !app.state
                .items()
                .check_access(&off, "edit", &user)
                .await
                .expect("check access")
        );
    });
}

/// A menu link is made in a menu the site has, under a link of that menu, on
/// Live, and by `create_menu_link` alone.
#[test]
fn a_menu_link_is_made_in_a_menu_of_the_site() {
    run_test(async {
        let site = site("bg15s-make").await;
        let app = host_app();
        site.menu("side").await;
        site.menu("other").await;
        let uri = || json!({ "uri": "/x" });
        let link = site
            .link(new_link("side", "Top", uri()))
            .await
            .expect("a link");
        assert_eq!(link.item_type, MENU_LINK_TYPE);

        let nowhere = site.link(new_link("nowhere", "Lost", uri())).await;
        assert_eq!(link_refused(nowhere), MenuLinkRefused::UnknownMenu);
        assert!(
            !site.has_menu("nowhere").await,
            "a refused link makes no menu"
        );

        // A standard menu is there with or without its record.
        sqlx::query("DELETE FROM menu WHERE tenant_id = $1 AND name = 'legal'")
            .bind(site.own.tenant)
            .execute(&app.db)
            .await
            .expect("drop a record");
        site.link(new_link("legal", "Terms", uri()))
            .await
            .expect("a link in a standard menu");
        assert!(site.has_menu("legal").await);

        // A parent in another menu, one that is no link, and one that is not.
        let elsewhere = site
            .link(new_link("other", "Else", uri()))
            .await
            .expect("a link");
        let post = site.post("Post", 1, json!({})).await.expect("a post");
        for parent in [elsewhere.id, post.id, Uuid::now_v7()] {
            let mut under = new_link("side", "Under", uri());
            under.parent = Some(parent);
            let errors = refused(site.link(under).await);
            assert_eq!(errors[0].0, "parent", "{errors:?}");
            let errors = refused(
                site.change(
                    link.id,
                    UpdateItem {
                        fields: Some(json!({ "link": uri(), "parent": parent })),
                        ..change()
                    },
                )
                .await,
            );
            assert_eq!(errors[0].0, "parent", "{errors:?}");
        }

        // The writes that cannot name a menu.
        let mut input = site.post_input("Plain", 1, json!({ "link": uri() }));
        input.item_type = MENU_LINK_TYPE.to_string();
        let plain = site
            .own
            .within(app.state.items().create(input, &admin(site.owner)))
            .await;
        assert_eq!(link_refused(plain), MenuLinkRefused::NoMenu);
        let line = json!({
            "type": "item", "id": Uuid::now_v7(), "item_type": MENU_LINK_TYPE,
            "title": "Imported", "author_id": site.owner, "created": 1, "changed": 1,
            "fields": { "link": uri() },
        });
        site.own
            .within(trovato_kernel::import::import(
                &app.state,
                format!("{line}\n").as_bytes(),
                false,
            ))
            .await
            .expect_err("an import names no menu");
        for id in [Uuid::now_v7(), link.id] {
            let item: ConfigItem = serde_json::from_value(json!({
                "id": id, "type": MENU_LINK_TYPE, "title": "Configured", "status": 1,
                "fields": { "link": uri() },
            }))
            .expect("a config item");
            site.own
                .within(async {
                    DirectConfigStorage::new(app.db.clone())
                        .save(&ConfigEntity::Item(item))
                        .await
                })
                .await
                .expect_err("a config item names no menu");
        }
        // Nor does the database take a link without a menu, or a menu on
        // anything else.
        for (sql, id) in [
            ("UPDATE item SET menu_name = NULL WHERE id = $1", link.id),
            ("UPDATE item SET menu_name = 'side' WHERE id = $1", post.id),
        ] {
            sqlx::query(sql)
                .bind(id)
                .execute(&app.db)
                .await
                .expect_err("the check refuses it");
        }
    });
}

/// Menu links are on Live alone: none is made in a stage, saved in one or
/// moved to one.
#[test]
fn a_menu_link_is_part_of_no_stage() {
    run_test(async {
        let site = site("bg15s-stage").await;
        let app = host_app();
        let stage = common::create_test_stage(app, "bg15s").await;
        site.menu("side").await;
        let user = admin(site.owner);
        let mut staged = new_link("side", "Staged", json!({ "uri": "/x" }));
        staged.stage_id = Some(stage);
        live_only(site.link_as(staged, &user).await);
        let link = site
            .link(new_link("side", "Live", json!({ "uri": "/x" })))
            .await
            .expect("a link");
        let edit = UpdateItem {
            title: Some("Staged".to_string()),
            ..change()
        };
        let saved = site
            .own
            .within(
                app.state
                    .items()
                    .update_in_stage(link.id, edit, stage, &user),
            )
            .await;
        live_only(saved);
        let moved = site
            .change(
                link.id,
                UpdateItem {
                    stage_id: Some(stage),
                    ..change()
                },
            )
            .await;
        live_only(moved);
        let revisions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM stage_item_revision WHERE item_id = $1")
                .bind(link.id)
                .fetch_one(&app.db)
                .await
                .expect("count the stage's revisions");
        assert_eq!(revisions, 0);
    });
}

/// A menu is the site's, not the person's who edited it. Their links take no
/// retention window from their account, and stay in the menu when it is erased,
/// with everything else of theirs gone.
#[test]
fn a_menu_keeps_its_links_when_their_author_is_erased() {
    run_test(async {
        let site = site("bg15s-gone").await;
        let app = host_app();
        site.menu("side").await;
        let editor = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, tenant_id, data_retention_days) \
             VALUES ($1, $2, 'x', $3, 1, $4, 1)",
        )
        .bind(editor)
        .bind(format!("bg15s{}", suffix()))
        .bind(format!("bg15s{}@example.invalid", suffix()))
        .bind(site.own.tenant)
        .execute(&app.db)
        .await
        .expect("make an account");
        let link = site
            .link_as(
                new_link("side", "Kept", json!({ "uri": "/kept" })),
                &holder(editor, &["administer site menus"]),
            )
            .await
            .expect("a link");
        assert_eq!(link.author_id, editor);
        let window: Option<i32> =
            sqlx::query_scalar("SELECT retention_days FROM item WHERE id = $1")
                .bind(link.id)
                .fetch_one(&app.db)
                .await
                .expect("read the window");
        assert_eq!(window, None);

        assert!(
            site.own
                .within(Box::pin(trovato_kernel::models::User::delete(
                    &app.db, editor
                )))
                .await
                .expect("erase the account")
        );
        assert_eq!(
            drawn(&site.tree("side", "en", &visitor()).await),
            [("Kept", "/kept")]
        );
        let theirs: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE author_id = $1) \
             + (SELECT count(*) FROM item_revision WHERE author_id = $1)",
        )
        .bind(editor)
        .fetch_one(&app.db)
        .await
        .expect("count what names the account");
        assert_eq!(theirs, 0);
    });
}

/// A menu link item is in no list of content, whoever asks, and has no page.
#[test]
fn a_menu_link_is_in_no_listing() {
    run_test(async {
        let site = site("bg15s-lists").await;
        let app = host_app();
        site.menu("side").await;
        let word = format!("zq{}", suffix());
        let post = site
            .post(&format!("{word} post"), 1, json!({}))
            .await
            .expect("a post");
        let mut link = new_link("side", &format!("{word} link"), json!({ "uri": "/x" }));
        link.description = Some(format!("{word} description"));
        let link = site.link(link).await.expect("a menu link");
        // As promoted as an item can be, both of them.
        sqlx::query("UPDATE item SET promote = 1, sticky = 1 WHERE id = ANY($1)")
            .bind(vec![link.id, post.id])
            .execute(&app.db)
            .await
            .expect("promote them");
        assert_eq!((link.kind, link.status), (7, 1));

        // Each list that is there has the post, so what it lacks it leaves out.
        let (status, sitemap) = site.page("/sitemap.xml").await;
        assert_eq!(status, StatusCode::OK);
        let mut paths = vec![
            ("/".to_string(), true),
            (format!("/search?q={word}"), true),
            (format!("/api/v1/search?q={word}"), true),
            ("/api/v1/items?per_page=100".to_string(), true),
            (
                "/api/v1/items?type=menu_link&per_page=100".to_string(),
                false,
            ),
        ];
        let chunks = common::sitemap_chunk_paths(&sitemap);
        assert!(!chunks.is_empty(), "{sitemap}");
        paths.extend(chunks.into_iter().map(|path| (path, true)));
        for (path, lists_posts) in &paths {
            let (status, body) = site.page(path).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(
                body.contains(&format!("{word} post")) || body.contains(&post.id.to_string()),
                *lists_posts,
                "{path}: {body}"
            );
            assert!(!body.contains(&link.id.to_string()), "{path} names a link");
            assert!(!body.contains(&format!("{word} link")), "{path}: {body}");
            assert!(!body.contains(&format!("{word} description")), "{path}");
        }
        let dashboard = site.owners_page("/admin").await;
        assert!(
            dashboard.contains("You have written 1 item; 0 not published."),
            "{dashboard}"
        );
        assert!(dashboard.contains(&format!("{word} post")), "{dashboard}");
        assert!(!dashboard.contains(&format!("{word} link")), "{dashboard}");
        for path in [
            format!("/item/{}", link.id),
            format!("/it/item/{}", link.id),
            format!("/item/{}/revisions", link.id),
        ] {
            let (status, _) = site.page(&path).await;
            assert_ne!(status, StatusCode::OK, "{path}");
        }
        let (status, _) = site.page(&format!("/item/{}", link.id)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        site.own
            .within(async {
                let items = app.state.items();
                // What a feed, a tile and a listing page are made of.
                let definition = serde_json::from_value(json!({ "base_table": "item" }))
                    .expect("a gather of every item");
                let gathered = app
                    .state
                    .gather()
                    .execute_definition(
                        &definition,
                        &Default::default(),
                        1,
                        Default::default(),
                        LIVE_STAGE_ID,
                        &trovato_kernel::gather::QueryContext {
                            viewer: Some(visitor()),
                            ..Default::default()
                        },
                    )
                    .await
                    .expect("run a gather");
                let gathered: Vec<&Value> = gathered.items.iter().map(|row| &row["id"]).collect();
                assert_eq!(gathered, [&json!(post.id)]);
                // The lists the screens and the API are made of.
                let mut listed: Vec<Uuid> = Vec::new();
                for status in [None, Some(1)] {
                    let (page, total) = items
                        .list_filtered(None, status, None, None, 100, 0)
                        .await
                        .expect("list the items");
                    assert_eq!(total, 1, "one post");
                    listed.extend(page.into_iter().map(|item| item.id));
                }
                assert_eq!(listed, [post.id, post.id]);
                assert_eq!(
                    Item::count_by_author(&app.db, site.owner).await.unwrap(),
                    1,
                    "an account's items are its content"
                );
                // What cancelling an account unpublishes.
                let theirs = Item::list_by_author(&app.db, site.owner).await.unwrap();
                assert_eq!(theirs.iter().map(|i| i.id).collect::<Vec<_>>(), [post.id]);
                let comment = NewComment {
                    host_id: link.id,
                    parent_id: None,
                    subject: None,
                    body: Some("On a link".to_string()),
                    body_format: None,
                };
                let refused = items
                    .create_comment(comment, &admin(site.owner))
                    .await
                    .expect_err("nobody comments on a menu link");
                assert!(
                    matches!(
                        refused.downcast_ref::<CommentRefused>(),
                        Some(CommentRefused::HostNotFound)
                    ),
                    "{refused:#}"
                );
                assert_eq!(
                    Item::count_by_type(&app.db, MENU_LINK_TYPE).await.unwrap(),
                    0
                );
                let documents = trovato_kernel::cron::indexable_documents(&app.db, items)
                    .await
                    .expect("the search index's documents");
                let named: Vec<String> = documents
                    .iter()
                    .map(|document| format!("{document:?}"))
                    .filter(|document| document.contains(&word))
                    .collect();
                assert_eq!(named.len(), 1, "the post alone: {named:?}");
                assert!(!named[0].contains(&format!("{word} link")), "{named:?}");
                let types: Vec<String> = app
                    .state
                    .content_types()
                    .list_all()
                    .await
                    .into_iter()
                    .map(|t| t.machine_name)
                    .collect();
                assert!(!types.contains(&MENU_LINK_TYPE.to_string()), "{types:?}");
                let exported = DirectConfigStorage::new(app.db.clone())
                    .list("item", None)
                    .await
                    .expect("list the items");
                assert!(
                    !exported
                        .iter()
                        .any(|e| matches!(e, ConfigEntity::Item(i) if i.id == link.id)),
                    "an export has the link"
                );
            })
            .await;
        let searchable: bool = sqlx::query_scalar(
            "SELECT COALESCE(search_vector, ''::tsvector) <> ''::tsvector FROM item WHERE id = $1",
        )
        .bind(link.id)
        .fetch_one(&app.db)
        .await
        .expect("read the vector");
        assert!(!searchable, "a link's words are not searched");
        let granted: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT permission FROM role_permissions \
             WHERE permission LIKE '%menu_link content'",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(granted.is_empty(), "no role is granted {granted:?}");
    });
}

// =============================================================================
// Menus
// =============================================================================

/// The menu `side` under another name, which no screen offers.
const RENAME_SIDE: &str = "UPDATE menu SET name = 'aside' WHERE tenant_id = $1 AND name = 'side'";

/// A menu with a link item is neither deleted nor renamed, and is deleted once
/// it has none.
#[test]
fn a_menu_with_a_link_item_is_not_deleted_or_renamed() {
    run_test(async {
        let site = site("bg15s-use").await;
        let app = host_app();
        site.menu("side").await;
        let link = site
            .link(new_link("side", "Link", json!({ "uri": "/x" })))
            .await
            .expect("a link");
        assert!(matches!(
            site.delete_menu("side").await,
            Err(MenuError::Refused(_))
        ));
        sqlx::query(RENAME_SIDE)
            .bind(site.own.tenant)
            .execute(&app.db)
            .await
            .expect_err("a menu in use keeps its name");
        assert!(site.has_menu("side").await);
        site.own
            .within(app.state.items().delete(link.id, &owner(&site)))
            .await
            .expect("delete the link");
        sqlx::query(RENAME_SIDE)
            .bind(site.own.tenant)
            .execute(&app.db)
            .await
            .expect("an empty menu may be renamed");
        site.delete_menu("aside").await.expect("and deleted");
        assert!(!site.has_menu("aside").await);
    });
}

/// Wait until a statement holding `text` waits for a lock.
async fn wait_for_a_lock(pool: &PgPool, text: &str) {
    let mut watch = trovato_test_utils::login_role::activity_watcher(pool).await;
    for _ in 0..2_000 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event_type = 'Lock' \
             AND datname = current_database() AND strpos(query, $1) > 0 \
             AND pid <> pg_backend_pid())",
        )
        .bind(text)
        .fetch_one(&mut watch)
        .await
        .expect("read who waits");
        if waiting {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nothing waits for a lock at: {text}");
}

/// A link on its way in when its menu is deleted keeps the menu, and one that
/// comes after the delete is refused: never a link in a menu that is gone.
#[test]
fn a_menu_is_not_deleted_under_a_link_being_added() {
    run_test(async {
        let site = Arc::new(site("bg15s-race").await);
        // Connections of the test's own to hold locks on and to watch from: the
        // app has few, and every other test here needs them.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .connect(&trovato_test_utils::env::database_url())
            .await
            .expect("connect");
        site.menu("side").await;

        // The link first: the delete waits for it, and is then refused.
        let mut tx = pool.begin().await.expect("begin");
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
             fields, tenant_id, menu_name) VALUES ($1, 'menu_link', 'Adding', 1, $2, 0, 0, $3, \
             '{\"link\": {\"uri\": \"/x\"}}', $4, 'side')",
        )
        .bind(Uuid::now_v7())
        .bind(site.owner)
        .bind(LIVE_STAGE_ID)
        .bind(site.own.tenant)
        .execute(&mut *tx)
        .await
        .expect("add a link");
        let deleting = {
            let site = Arc::clone(&site);
            tokio::spawn(async move { site.delete_menu("side").await })
        };
        let renaming = {
            let (pool, tenant) = (pool.clone(), site.own.tenant);
            tokio::spawn(async move { sqlx::query(RENAME_SIDE).bind(tenant).execute(&pool).await })
        };
        wait_for_a_lock(&pool, "DELETE FROM menu WHERE").await;
        wait_for_a_lock(&pool, RENAME_SIDE).await;
        tx.commit().await.expect("commit the link");
        renaming
            .await
            .expect("the rename ends")
            .expect_err("a menu in use keeps its name");
        assert!(matches!(
            deleting.await.expect("the delete ends"),
            Err(MenuError::Refused(_))
        ));
        assert!(site.has_menu("side").await);

        // The delete first: the link waits for it, and is then refused.
        site.menu("brief").await;
        let mut tx = pool.begin().await.expect("begin");
        sqlx::query("DELETE FROM menu WHERE tenant_id = $1 AND name = 'brief'")
            .bind(site.own.tenant)
            .execute(&mut *tx)
            .await
            .expect("delete a menu");
        let adding = {
            let site = Arc::clone(&site);
            tokio::spawn(async move {
                site.link(new_link("brief", "Late", json!({ "uri": "/x" })))
                    .await
            })
        };
        wait_for_a_lock(
            &pool,
            "FROM menu WHERE tenant_id = $1 AND name = $2 FOR KEY SHARE",
        )
        .await;
        tx.commit().await.expect("commit the delete");
        let added = adding.await.expect("the link ends");
        assert_eq!(link_refused(added), MenuLinkRefused::UnknownMenu);
        assert!(!site.has_menu("brief").await);
    });
}

/// A site's menus come out in `menu.*.yml` files and go into a clean site as
/// they were, whatever they are set to, with link items or none.
#[test]
fn menus_move_to_a_clean_site_unchanged() {
    run_test(async {
        let (from, to) = (site("bg15s-out").await, site("bg15s-in").await);
        let app = host_app();
        let menu = Menu {
            description: "Of ours".to_string(),
            max_depth: 3,
            link_types: vec![MENU_LINK_TYPE.to_string()],
            settings: json!({ "overrides": { "/admin": { "weight": 4 } } }),
            ..Menu::named("side", "On the side")
        };
        let storage = DirectConfigStorage::new(app.db.clone());
        from.own
            .within(menu.insert(&app.db))
            .await
            .expect("make a menu");
        from.link(new_link("side", "Link", json!({ "uri": "/x" })))
            .await
            .expect("a link item");
        let dir = tempfile::tempdir().expect("a directory");
        from.own
            .within(config_yaml::export_config(
                &storage,
                &app.db,
                dir.path(),
                false,
            ))
            .await
            .expect("export the site");
        // The menus alone: other parts of the set are other tests'.
        for entry in std::fs::read_dir(dir.path()).expect("read the set") {
            let path = entry.expect("a file").path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_file() && !name.starts_with("menu.") {
                std::fs::remove_file(&path).expect("leave a file out");
            }
        }
        to.own
            .within(config_yaml::import_config(
                &storage,
                &app.db,
                dir.path(),
                false,
            ))
            .await
            .expect("import the menus");
        let menus = |site: &Site| {
            let tenant = site.own.tenant;
            async move {
                sqlx::query_scalar::<_, Value>(
                    "SELECT to_jsonb(m) - 'tenant_id' FROM menu m WHERE tenant_id = $1 ORDER BY name",
                )
                .bind(tenant)
                .fetch_all(&app.db)
                .await
                .expect("read the menus")
            }
        };
        let (out, back) = (menus(&from).await, menus(&to).await);
        assert_eq!(out, back);
        assert!(
            out.iter()
                .any(|m| m["name"] == "side" && m["max_depth"] == 3)
        );
    });
}

// =============================================================================
// What a menu costs
// =============================================================================

tokio::task_local! {
    /// The statements run by the task that set it.
    static STATEMENTS: Arc<Mutex<Vec<String>>>;
}

/// Keeps the summary of every statement a counted task runs.
struct KeepStatements;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for KeepStatements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        #[derive(Default)]
        struct Summary(String);
        impl tracing::field::Visit for Summary {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "summary" {
                    self.0 = value.to_string();
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        if event.metadata().target() == "sqlx::query" {
            let mut summary = Summary::default();
            event.record(&mut summary);
            let _ = STATEMENTS.try_with(|kept| kept.lock().unwrap().push(summary.0));
        }
    }
}

/// Run `work` and return the statements it ran.
async fn statements_of<F: std::future::Future>(work: F) -> (F::Output, Vec<String>) {
    // The binary's one global subscriber: a scoped one can miss the first
    // statement of a callsite whose interest was cached before it existed.
    // Installed through the fixture, so a concurrent test's statement does
    // not fix `never` on `sqlx::query` while it is being installed.
    static SUBSCRIBER: Once = Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::{Layer, filter::dynamic_filter_fn};
        let counted = dynamic_filter_fn(|meta, _| {
            meta.target() == "sqlx::query" && STATEMENTS.try_with(|_| ()).is_ok()
        });
        common::set_global_subscriber(
            tracing_subscriber::registry().with(KeepStatements.with_filter(counted)),
        )
        .expect("the only subscriber in this binary");
    });
    let kept = Arc::new(Mutex::new(Vec::new()));
    let output = STATEMENTS.scope(Arc::clone(&kept), work).await;
    let kept = kept.lock().unwrap().clone();
    (output, kept)
}

/// Write `count` enabled links to `target` into `menu` in one statement, each
/// indexed as naming it.
async fn fill(pool: &PgPool, tenant: Uuid, author: Uuid, menu: &str, count: i32, target: Uuid) {
    sqlx::query(
        "WITH links AS ( \
             INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                               fields, tenant_id, menu_name) \
             SELECT gen_random_uuid(), 'menu_link', 'Link ' || n, 1, $1, 0, 0, $2, \
                    jsonb_build_object('link', jsonb_build_object('target_item', $3::text), \
                                       'weight', n), $4, $5 \
             FROM generate_series(1, $6) n RETURNING id) \
         INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                     source_live_published, tenant_id) \
         SELECT $3::uuid, id, 'link', $2, TRUE, $4 FROM links",
    )
    .bind(author)
    .bind(LIVE_STAGE_ID)
    .bind(target)
    .bind(tenant)
    .bind(menu)
    .bind(count)
    .execute(pool)
    .await
    .expect("fill a menu");
}

/// Write `count` published items of `item_type`, by nobody, each used by `user`
/// (a media item is seen by who sees a page it is on), and as many links in
/// `menu`, one to each.
async fn fill_with_targets(site: &Site, menu: &str, count: i32, item_type: &str, user: Uuid) {
    sqlx::query(
        "WITH targets AS ( \
             INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                               fields, tenant_id) \
             SELECT gen_random_uuid(), $1, 'Target ' || n, 1, $2, 0, 0, $3, '{}', $4 \
             FROM generate_series(1, $6) n RETURNING id), \
         uses AS ( \
             INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id) \
             SELECT id, $7, 'field_image', $3, TRUE, $4 FROM targets) \
         INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                           fields, tenant_id, menu_name) \
         SELECT gen_random_uuid(), 'menu_link', 'Link', 1, $2, 0, 0, $3, \
                jsonb_build_object('link', jsonb_build_object('target_item', id::text)), $4, $5 \
         FROM targets",
    )
    .bind(item_type)
    .bind(Uuid::nil())
    .bind(LIVE_STAGE_ID)
    .bind(site.own.tenant)
    .bind(menu)
    .bind(count)
    .bind(user)
    .execute(&host_app().db)
    .await
    .expect("fill a menu");
}

/// What an import runs for each link of a set beyond the first few: its place, its
/// parent, whether its id is taken, its target, its path, one that stores it with its
/// first revision, and the end of its savepoint.
const STATEMENTS_A_LINK: usize = 7;

/// A set of links is stored by a few statements each, and the planner is told of
/// them once when there are many: it plans for an empty table otherwise.
#[test]
fn an_import_of_many_links_costs_a_few_statements_each() {
    run_test(async {
        let site = site("bg15u-import").await;
        let storage = DirectConfigStorage::new(host_app().db.clone());
        let mut runs = Vec::new();
        for count in [10, 20, 1_000] {
            let menu = format!("many{count}");
            let set: Vec<trovato_kernel::models::MenuLink> = (0..count)
                .map(|n| trovato_kernel::models::MenuLink {
                    id: Uuid::now_v7(),
                    menu_name: menu.clone(),
                    path: format!("/many/{n}"),
                    title: format!("Many {n}"),
                    parent_id: None,
                    weight: n,
                    hidden: false,
                    plugin: "core".to_string(),
                    stage_id: LIVE_STAGE_ID,
                    follows_page: false,
                    created: 0,
                    changed: 0,
                })
                .scan(None, |above: &mut Option<Uuid>, mut link| {
                    link.parent_id = *above;
                    above.get_or_insert(link.id);
                    Some(link)
                })
                .collect();
            let set: Vec<&trovato_kernel::models::MenuLink> = set.iter().collect();
            let (saved, ran) = site
                .own
                .within(statements_of(storage.save_menu_links(&set)))
                .await;
            for one in saved.expect("import the links") {
                one.expect("import a link");
            }
            runs.push(ran);
        }
        let each = (runs[1].len() - runs[0].len()).div_ceil(10);
        assert!(
            each <= STATEMENTS_A_LINK,
            "{each} statements a link: {:#?}",
            &runs[0][..runs[0].len().min(3 * each)]
        );
        let told = |ran: &[String]| ran.iter().filter(|sql| sql.contains("ANALYZE")).count();
        assert_eq!(
            runs.iter().map(|ran| told(ran)).collect::<Vec<_>>(),
            [0, 0, 1]
        );
    });
}

/// An import of many links is not held up by another session holding `item`'s
/// `ANALYZE` lock, as `DROP INDEX CONCURRENTLY` does while it waits for the
/// import's transaction: the planner's hint is skipped rather than waited for,
/// which would be a deadlock.
#[test]
fn an_import_of_many_links_waits_for_no_lock_on_item() {
    run_test(async {
        let site = site("bg15u-import-locked").await;
        let app = host_app();
        let storage = DirectConfigStorage::new(app.db.clone());
        let set: Vec<trovato_kernel::models::MenuLink> = (0..1_000)
            .map(|n| trovato_kernel::models::MenuLink {
                id: Uuid::now_v7(),
                menu_name: "locked".to_string(),
                path: format!("/locked/{n}"),
                title: format!("Locked {n}"),
                parent_id: None,
                weight: n,
                hidden: false,
                plugin: "core".to_string(),
                stage_id: LIVE_STAGE_ID,
                follows_page: false,
                created: 0,
                changed: 0,
            })
            .collect();
        let set: Vec<&trovato_kernel::models::MenuLink> = set.iter().collect();
        let mut holder = app.db.begin().await.unwrap();
        sqlx::query("LOCK TABLE item IN SHARE UPDATE EXCLUSIVE MODE")
            .execute(&mut *holder)
            .await
            .expect("hold the lock ANALYZE takes");
        // A guard against a hang, not a measure: the import takes seconds.
        let saved = tokio::time::timeout(
            std::time::Duration::from_secs(300),
            site.own.within(storage.save_menu_links(&set)),
        )
        .await;
        holder.rollback().await.unwrap();
        let saved = saved.expect("the import waited for the lock on item");
        for one in saved.expect("import the links") {
            one.expect("import a link");
        }
    });
}

/// A page is made and saved by the same statements whether one link is written with
/// its address or 40 are, each of another menu: the menus are locked, and the links led,
/// together.
#[test]
fn a_page_is_saved_by_the_same_statements_whatever_links_lead_to_it() {
    run_test(async {
        use trovato_kernel::content::item_alias::AliasWrite;
        use trovato_kernel::models::menu_link::{CreateMenuLink, MenuLink};
        let site = site("bg15u-saves").await;
        let app = host_app();
        let editor = UserContext::administrator(site.owner, Vec::new());
        let mut runs = Vec::new();
        for count in [0, 1, 40] {
            let (made, moved) = (format!("/made-{count}"), format!("/moved-{count}"));
            for n in 0..count {
                for path in [&made, &moved] {
                    let link = CreateMenuLink {
                        menu_name: Some(format!("saves{count}-{n}")),
                        path: path.clone(),
                        title: format!("Link {n}"),
                        parent_id: None,
                        weight: None,
                        hidden: None,
                        plugin: None,
                        stage_id: None,
                    };
                    site.own
                        .within(MenuLink::create(&app.db, link))
                        .await
                        .expect("store a link");
                }
            }
            let input = CreateItem {
                item_type: "page".to_string(),
                title: "A page".to_string(),
                author_id: site.owner,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            };
            let (page, create) = site
                .own
                .within(statements_of(app.state.items().create_addressed(
                    input,
                    None,
                    None,
                    None,
                    AliasWrite::Set(made.clone()),
                    &editor,
                )))
                .await;
            let page = page.expect("make a page").id;
            let mut ran = vec![create.len()];
            for alias in [
                AliasWrite::Keep,
                AliasWrite::Set(made.clone()),
                AliasWrite::Set(moved.clone()),
            ] {
                let input: UpdateItem =
                    serde_json::from_value(json!({ "title": "Saved" })).unwrap();
                let (saved, save) = site
                    .own
                    .within(statements_of(
                        app.state
                            .items()
                            .update_addressed(page, input, None, None, alias, &editor),
                    ))
                    .await;
                saved.expect("save the page").expect("the page is there");
                ran.push(save.len());
            }
            let led: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM item WHERE kind = 7 AND tenant_id = $1 \
                 AND fields->'link'->>'target_item' = $2::text",
            )
            .bind(site.own.tenant)
            .bind(page)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(
                led,
                2 * i64::from(count),
                "both addresses led their links here"
            );
            runs.push(ran);
        }
        // Made, saved, saved with the address it has, saved with another.
        assert_eq!(runs[1], runs[2], "a statement for each link");
        // A save that leaves the address, or sends the one it has, asks for no menu.
        assert_eq!(runs[0][1..3], runs[1][1..3]);
    });
}

/// A menu of 1,000 links is read and drawn by the statements a menu of 3 is,
/// each link to an item of its own: one for the links, one for the addresses,
/// and, for a viewer whose view of a media item turns on the pages it is on, one
/// for those.
#[test]
fn a_menu_costs_the_same_statements_whatever_its_links_name() {
    run_test(async {
        let site = site("bg15s-each").await;
        let state = &host_app().state;
        let page = site.post("A page", 1, json!({})).await.expect("a post");
        let (picture, _) = media(&site).await;
        for (kind, item_type, statements) in
            [("post", &site.post, 2), ("media", &picture.item_type, 3)]
        {
            let mut runs = Vec::new();
            for count in [3, 1_000] {
                let menu = format!("{kind}-{count}");
                site.menu(&menu).await;
                fill_with_targets(&site, &menu, count, item_type, page.id).await;
                let count = usize::try_from(count).unwrap();
                // Once uncounted, as below.
                assert_eq!(site.tree(&menu, "en", &visitor()).await.len(), count);
                let menu = menu.as_str();
                let (tree, ran) = site
                    .own
                    .within(statements_of(async {
                        let menus = item_links::load(state, &[menu], "en")
                            .await
                            .expect("load the menu");
                        menus.tree(state, &visitor(), menu, "/").await
                    }))
                    .await;
                assert_eq!(tree.len(), count);
                runs.push(ran);
            }
            assert_eq!(runs[0].len(), statements, "{kind}: {:?}", runs[0]);
            assert_eq!(runs[0], runs[1], "{kind}");
        }
    });
}

/// A menu of 1,000 links to one item is read by the statements a menu of 3 is:
/// one for the links, one for the addresses, and what they read is one site's.
#[test]
fn a_menu_costs_the_same_statements_whatever_it_holds() {
    run_test(async {
        let site = site("bg15s-cost").await;
        let app = host_app();
        let target = site.post("Target", 1, json!({})).await.expect("a post");
        site.alias(target.id, "en", &format!("/cost-{}", suffix()))
            .await;
        let mut runs = Vec::new();
        for (menu, count) in [("small", 3), ("large", 1_000)] {
            site.menu(menu).await;
            fill(
                &host_app().db,
                site.own.tenant,
                site.owner,
                menu,
                count,
                target.id,
            )
            .await;
            let state = &app.state;
            // Once uncounted, so what a server reads once in its life is read.
            assert_eq!(
                site.tree(menu, "en", &visitor()).await.len(),
                usize::try_from(count).unwrap()
            );
            let (tree, loaded) = site
                .own
                .within(async {
                    let (menus, loaded) =
                        statements_of(item_links::load(state, &[menu], "en")).await;
                    let menus = menus.expect("load the menu");
                    (menus.tree(state, &visitor(), menu, "/").await, loaded)
                })
                .await;
            assert_eq!(tree.len(), usize::try_from(count).unwrap());
            runs.push(loaded);
        }
        assert_eq!(runs[0].len(), 2, "links and addresses: {:?}", runs[0]);
        assert_eq!(runs[0], runs[1]);
    });
}

/// The statement that reads a menu's links reads them by the partial index,
/// with ten thousand items beside them.
#[test]
fn a_menus_links_are_read_by_their_index() {
    run_test(async {
        // A database of its own: which plan is the cheapest depends on how much
        // else is in the table, and where.
        let db = common::migrated_db::migrated_scratch_db("bg15s_plan").await;
        let pool = db.pool();
        let tenant: Uuid = sqlx::query_scalar("SELECT id FROM tenant LIMIT 1")
            .fetch_one(pool)
            .await
            .expect("the site");
        let (author, target) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
             VALUES ($1, 'planner', 'x', 'planner@example.invalid', 1, $2)",
        )
        .bind(author)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("an author");
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings, kind) \
             VALUES ('bg15s_post', 'Post', 'core', '{\"fields\": []}', 'content')",
        )
        .execute(pool)
        .await
        .expect("a type");
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
             fields, tenant_id) VALUES ($1, 'bg15s_post', 'Target', 1, $2, 0, 0, $3, '{}', $4)",
        )
        .bind(target)
        .bind(author)
        .bind(LIVE_STAGE_ID)
        .bind(tenant)
        .execute(pool)
        .await
        .expect("a post");
        for (menu, count) in [("side", 1_000), ("other", 9_000)] {
            sqlx::query("INSERT INTO menu (tenant_id, name, label) VALUES ($1, $2, $2)")
                .bind(tenant)
                .bind(menu)
                .execute(pool)
                .await
                .expect("a menu");
            fill(pool, tenant, author, menu, count, target).await;
        }
        let mut conn = pool.acquire().await.expect("a connection");
        sqlx::query("ANALYZE item")
            .execute(&mut *conn)
            .await
            .expect("analyze");
        let sql = item_links::links_sql(host_app().state.items());
        let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, BUFFERS) {sql}"
        )))
        .bind(vec!["side".to_string()])
        .bind(tenant)
        .fetch_all(&mut *conn)
        .await
        .expect("explain the read");
        let plan = plan.join("\n");
        println!("{plan}");
        assert!(plan.contains("idx_item_menu_links"), "{plan}");
        assert!(!plan.contains("Seq Scan on item"), "{plan}");
    });
}

// =============================================================================
// The migration
// =============================================================================

/// The migrations, up to and without `limit` when one is given.
async fn migrate(pool: &PgPool, limit: Option<i64>) -> Result<(), sqlx::migrate::MigrateError> {
    let dir = common::project_root().join("crates/kernel/migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path()).await?;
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
    migrator.run(pool).await
}

/// A type named `menu_link` of another kind stops the upgrade with a message
/// that names it, and is left as it was: the network's type and a site's own.
#[test]
fn a_menu_link_type_of_another_kind_stops_the_upgrade() {
    run_test(async {
        let version: i64 =
            std::fs::read_dir(common::project_root().join("crates/kernel/migrations"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .find(|name| name.ends_with(MIGRATION))
                .and_then(|name| name.split_once('_')?.0.parse().ok())
                .expect("the migration");
        for (label, taken) in [
            (
                "bg15s_mig_net",
                "INSERT INTO item_type (type, label, plugin, settings, kind) \
                 VALUES ('menu_link', 'Our links', 'core', '{\"fields\": []}', 'content')",
            ),
            (
                "bg15s_mig_site",
                "INSERT INTO site_item_type (tenant_id, type, label, settings) \
                 SELECT id, 'menu_link', 'Our links', '{\"fields\": []}' FROM tenant LIMIT 1",
            ),
        ] {
            let db = trovato_test_utils::ScratchDb::create(label).await;
            let pool = db.pool();
            migrate(pool, Some(version))
                .await
                .expect("the release before");
            sqlx::query(taken)
                .execute(pool)
                .await
                .expect("take the name");
            let e = migrate(pool, None).await.expect_err("the upgrade stops");
            let told = format!("{:#}", anyhow::Error::from(e));
            assert!(
                told.contains("menu_link") && told.contains("Our links"),
                "{told}"
            );
            let kinds: i64 =
                sqlx::query_scalar("SELECT count(*) FROM item_kind WHERE name = 'menu_link'")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(kinds, 0, "nothing of the migration is there");
        }
    });
}

// =============================================================================
// Generated links
// =============================================================================

/// `trovato generate --menu-links` writes the same links for the same seed, as
/// a save would leave them: in a menu, with a revision, and with what they name
/// in the reference index.
#[test]
fn generated_menu_links_are_the_same_for_one_seed() {
    run_test(async {
        let mut sites = Vec::new();
        for label in ["bg15s_gen_a", "bg15s_gen_b"] {
            let db = trovato_test_utils::ScratchDb::create(label).await;
            let pool = db.pool();
            migrate(pool, None).await.expect("migrate");
            sqlx::query(
                "INSERT INTO item_type (type, label, description, has_title, title_label, \
                 plugin, settings) \
                 VALUES ('blog', 'Blog', '', true, 'Title', 'core', '{\"fields\": []}')",
            )
            .execute(pool)
            .await
            .expect("the blog type");
            let options = trovato_kernel::generate::GenerateOptions {
                items: 5,
                comments: 0,
                tags: 2,
                users: 2,
                media: 0,
                menu_links: 40,
                tiles: 0,
                seed: 5,
                // Smaller than a branch, so a link's parent is in another batch.
                batch: 7,
                parallel: 2,
            };
            trovato_kernel::generate::generate(pool, &options, "bg15s-password-0", |_| {})
                .await
                .expect("generate");
            let links: Vec<(Uuid, String, i16, Value, String)> = sqlx::query_as(
                "SELECT id, title, status, fields, menu_name FROM item WHERE kind = 7 ORDER BY id",
            )
            .fetch_all(pool)
            .await
            .expect("read the links");
            let count = |sql: &'static str| async move {
                sqlx::query_scalar::<_, i64>(sql)
                    .fetch_one(pool)
                    .await
                    .expect("count")
            };
            assert_eq!(links.len(), 40);
            assert_eq!(links.iter().filter(|link| link.2 == 0).count(), 2);
            // Three in four name a post that is there, nine in ten a parent.
            assert_eq!(
                count(
                    "SELECT count(*) FROM item_reference r JOIN item t ON t.id = r.target_id \
                     WHERE r.field = 'link' AND t.type = 'blog'"
                )
                .await,
                30
            );
            assert_eq!(
                count(
                    "SELECT count(*) FROM item_reference r \
                     JOIN item p ON p.id = r.target_id AND p.menu_name = 'main' \
                     WHERE r.field = 'parent' AND NOT p.fields ? 'parent'"
                )
                .await,
                36
            );
            assert_eq!(
                count(
                    "SELECT count(*) FROM item i \
                     JOIN item_revision r ON r.id = i.current_revision_id AND r.item_id = i.id \
                     WHERE i.kind = 7"
                )
                .await,
                40
            );
            sites.push(links);
        }
        assert_eq!(sites[0], sites[1]);
    });
}
