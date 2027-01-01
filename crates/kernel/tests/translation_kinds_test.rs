// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The translation screen on every kind of item (BG167,
//! `docs/design/translations-as-items.md`, T11): content, media, tiles and menu
//! links are translated on the same screen, by whoever may edit the item under
//! its own kind's rule, and what is translated is what a visitor is shown.
//!
//! Each test makes items of its own, and drives the real router.
//!
//! Requires Postgres and Redis.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::content::menu_link_kind::NewMenuLink;
use trovato_kernel::menu::item_links;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tile_placement::CreatePlacement;
use trovato_kernel::models::{CreateItem, CreateItemType, ItemType, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A name of this call alone.
fn own(label: &str) -> String {
    format!("{label}{}", &Uuid::now_v7().simple().to_string()[16..])
}

/// The network's site with the translation plugin, media and Italian.
async fn site() -> &'static TestApp {
    let app = shared_app().await;
    common::ensure_translation_table(app);
    common::ensure_plugin_tables(app, "trovato_media");
    for plugin in ["trovato_content_translation", "trovato_media"] {
        app.ensure_plugin_enabled(plugin).await;
    }
    sqlx::query("INSERT INTO language (id, label) VALUES ('it', 'Italian') ON CONFLICT DO NOTHING")
        .execute(&app.db)
        .await
        .unwrap();
    app.state.reload_languages().await.unwrap();
    app
}

/// Delete item `id`, with its translations, when the test ends.
fn owned(app: &'static TestApp, id: Uuid) {
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await;
        app.state.items().invalidate(id);
    });
}

/// A published item in English, made as every form makes one.
async fn item(app: &'static TestApp, item_type: &str, title: &str, fields: Value) -> Uuid {
    let input = CreateItem {
        item_type: item_type.to_string(),
        title: title.to_string(),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(fields),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    let made = app.state.items().create(input, &admin()).await;
    let id = made
        .unwrap_or_else(|e| panic!("create {item_type}: {e:#}"))
        .id;
    owned(app, id);
    id
}

/// A content type with `fields`, gone with its items when the test ends.
async fn content_type(app: &'static TestApp, fields: Value) -> String {
    a_type(app, "content", json!({ "fields": fields })).await
}

/// A type of `kind` with `settings`, gone with its items when the test ends.
async fn a_type(app: &'static TestApp, kind: &str, settings: Value) -> String {
    let name = own("bg167g_");
    let gone = name.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&gone).execute(&app.db).await;
        }
        app.state.content_types().invalidate(&gone);
    });
    // The kind of a type is said when it is made; the registry reads it after.
    let made = CreateItemType {
        type_name: name.clone(),
        label: "Farm".to_string(),
        description: None,
        has_title: Some(true),
        title_label: Some("Title".to_string()),
        plugin: "core".to_string(),
        settings: Some(settings.clone()),
        kind: kind.to_string(),
    };
    ItemType::create(&app.db, made)
        .await
        .expect("make the type");
    let types = app.state.content_types();
    let read = types.replace(&name, "Farm", None, settings).await;
    read.expect("read the type");
    name
}

/// An image that says `alt`, with a file of its own: the item and the file.
async fn image(app: &'static TestApp, title: &str, alt: &str) -> (Uuid, Uuid) {
    let file = upload(app).await;
    let fields = json!({ "file": file.to_string(), "alt": alt });
    (item(app, "image", title, fields).await, file)
}

/// A picture of eight by eight pixels, gone when the test ends.
async fn upload(app: &'static TestApp) -> Uuid {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30])))
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode a PNG");
    let name = format!("{}.png", own("photo"));
    let up = app
        .state
        .files()
        .upload(Uuid::nil(), &name, "image/png", &png.into_inner())
        .await
        .expect("upload a picture");
    defer_cleanup(move || async move {
        let _ = app.state.files().delete(up.id).await;
    });
    up.id
}

/// A text tile, and its place in the sidebar of the page at `path` alone.
async fn tile(app: &'static TestApp, title: &str, body: &str, path: &str) -> (Uuid, Uuid) {
    let fields = json!({ "body": { "value": body, "format": "filtered_html" } });
    let id = item(app, "basic", title, fields).await;
    (id, place(app, id, path).await)
}

/// Place tile `tile` in the sidebar of the page at `path` alone.
async fn place(app: &'static TestApp, tile: Uuid, path: &str) -> Uuid {
    let input = CreatePlacement {
        machine_name: own("bg167g_"),
        tile_id: tile,
        theme: String::new(),
        region: "sidebar".to_string(),
        weight: 0,
        active: true,
        conditions: json!({ "paths": [path] }),
    };
    let placed = app.state.tile_placements().create(&admin(), &input).await;
    placed.expect("place the tile").id
}

/// A menu of the test's own.
async fn menu(app: &'static TestApp) -> String {
    let name = own("bg167g-");
    common::defer_menu_cleanup(&app.db, &name);
    sqlx::query("INSERT INTO menu (tenant_id, name, label) VALUES ($1, $2, 'Farm')")
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .bind(&name)
        .execute(&app.db)
        .await
        .unwrap();
    name
}

/// A link of `menu` with this text.
async fn link(app: &'static TestApp, menu: &str, title: &str, parent: Option<Uuid>) -> Uuid {
    let new = NewMenuLink {
        parent,
        language: Some("en".to_string()),
        description: Some("What we grow".to_string()),
        ..NewMenuLink::new(menu, title, json!({ "uri": "/orchard" }))
    };
    let made = app.state.items().create_menu_link(new, &admin()).await;
    let id = made.expect("make a menu link").id;
    owned(app, id);
    id
}

/// Save the Italian words of `item`.
async fn say(app: &TestApp, item: Uuid, title: &str, fields: Value) {
    app.state
        .items()
        .translate(item, "it", title, &fields, &admin())
        .await
        .unwrap();
}

/// The titles of the versions of `item` in Italian, oldest first.
async fn versions(app: &TestApp, item: Uuid) -> Vec<(Uuid, String)> {
    sqlx::query_as(
        "SELECT r.id, r.title FROM item_revision r JOIN item i ON i.id = r.item_id \
         WHERE i.kind = 8 AND i.host_id = $1 AND i.language = 'it' ORDER BY r.created, r.id",
    )
    .bind(item)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// What readers have of `item` in Italian.
async fn shown(app: &TestApp, item: Uuid) -> Option<(String, Value)> {
    sqlx::query_as(
        "SELECT title, fields FROM item_translation WHERE item_id = $1 AND language = 'it'",
    )
    .bind(item)
    .fetch_optional(&app.db)
    .await
    .unwrap()
}

/// The screen that lists the languages of `item`.
fn languages(item: Uuid) -> String {
    format!("/admin/content/{item}/translate")
}

/// The screen of `item` in Italian.
fn italian(item: Uuid) -> String {
    format!("/admin/content/{item}/translate/it")
}

struct Browser {
    app: &'static TestApp,
    id: Uuid,
    cookies: String,
    ip: String,
}

impl Browser {
    async fn administrator(app: &'static TestApp) -> Self {
        let (name, cookies) = common::owned_login(app, "kinds_admin", true).await;
        Self {
            app,
            id: common::user_id_of(app, &name).await,
            cookies,
            ip: test_ip_for(&name),
        }
    }

    async fn holding(app: &'static TestApp, permissions: &[&str]) -> Self {
        let (id, cookies) = common::user_holding(app, "kinds", permissions).await;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&app.db)
                .await;
        });
        Self {
            app,
            id,
            cookies,
            ip: test_ip_for(&id.to_string()),
        }
    }

    /// Call tool `name` as this account.
    async fn tool(&self, name: &str, input: Value) -> (StatusCode, Value) {
        let token = common::tool_token(self.app, self.id).await;
        common::call_tool(self.app, &token, name, input).await
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, String, String) {
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let status = response.status();
        let to = response
            .headers()
            .get(header::LOCATION)
            .map(|to| to.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        // The templates write a slash in an address as an entity.
        let html = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
        (status, to, html)
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        let request = Request::get(path).header("x-forwarded-for", &self.ip);
        let (status, _, html) = self.send(request.body(Body::empty()).unwrap()).await;
        (status, html)
    }

    /// The page at `path`, which this account may open.
    async fn page(&self, path: &str) -> String {
        let (status, html) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {html}");
        html
    }

    async fn post(&self, path: &str, body: String) -> (StatusCode, String, String) {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &self.ip)
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }

    /// Submit the form `id` of the page at `from` to `to` with `values`: where
    /// it leads.
    async fn submit(&self, from: &str, id: &str, to: &str, values: &[(&str, &str)]) -> String {
        let html = self.page(from).await;
        let mut body = common::form_fields(&html, id);
        let form = common::form_in(&html, id).unwrap();
        for name in ["_source_revision", "_version", "_newest", "_versions"] {
            if let Some(value) = common::input_value_in(form, name) {
                body.push_str(&format!("&{name}={}", urlencoding::encode(&value)));
            }
        }
        for (name, value) in values {
            body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
        }
        let (status, location, html) = self.post(to, body).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{to}: {html}");
        location
    }

    /// Save the Italian form of `item`: a draft, unless `values` tick `_published`.
    async fn save(&self, item: Uuid, values: &[(&str, &str)]) -> String {
        let at = italian(item);
        // The form of these types has the box Published, and says so.
        let values = [values, &[("_published_box", "1")]].concat();
        self.submit(&at, "content_translation_form", &at, &values)
            .await
    }
}

/// The current link of the admin sidebar in `html`.
fn current_page(html: &str) -> Option<String> {
    let nav = &html[html.find("<nav class=\"admin-sidebar")?..];
    let nav = &nav[..nav.find("</nav>")?];
    let link = nav
        .split("<a ")
        .find(|link| link.contains("aria-current=\"page\""))?;
    let href = link.split("href=\"").nth(1)?;
    Some(href.split('"').next()?.to_string())
}

/// One kind of item, and who may do what to it.
struct Kind {
    name: &'static str,
    item: Uuid,
    /// What lets somebody edit an item of the kind and translate it.
    edits: Vec<String>,
    /// What lets somebody see it and not edit it. All but the content
    /// translator, whose grant it is, hold `translate content` too.
    sees: Vec<String>,
    /// Whether they are told that there is such an item.
    told: bool,
    /// What deletes it, besides what edits it.
    deletes: Vec<String>,
    /// The page of the admin its screens are under.
    under: String,
    /// Where the item itself is edited.
    edited_at: String,
}

fn strings(of: &[&str]) -> Vec<String> {
    of.iter().map(|p| (*p).to_string()).collect()
}

/// One item of each kind that is translated.
async fn kinds(app: &'static TestApp) -> Vec<Kind> {
    let farm = content_type(
        app,
        json!([{ "field_name": "tagline", "label": "Tagline",
                 "field_type": { "Text": { "max_length": null } } }]),
    )
    .await;
    let page = item(app, &farm, "The farm", json!({ "tagline": "Quiet" })).await;
    let (photo, _) = image(app, "The barn", "A red barn").await;
    let (hours, placement) = tile(app, "Hours", "<p>Nine to five</p>", "/bg167g-nowhere").await;
    let menu = menu(app).await;
    let orchard = link(app, &menu, "Orchard", None).await;
    vec![
        Kind {
            name: "content",
            item: page,
            edits: strings(&[
                "access content",
                "translate content",
                &format!("edit any {farm}"),
            ]),
            sees: strings(&["access content"]),
            told: false,
            deletes: strings(&[&format!("delete any {farm}")]),
            under: "/admin/content".to_string(),
            edited_at: format!("/admin/content/{page}/edit"),
        },
        Kind {
            name: "media",
            item: photo,
            edits: strings(&["access content", "edit any media"]),
            sees: strings(&[
                "access content",
                "access media overview",
                "translate content",
            ]),
            told: true,
            deletes: strings(&["delete any media"]),
            under: "/admin/content/media".to_string(),
            edited_at: format!("/admin/content/{photo}/edit"),
        },
        Kind {
            name: "tile",
            item: hours,
            edits: strings(&["access content", "administer site"]),
            sees: strings(&["access content", "view any content", "translate content"]),
            told: false,
            deletes: Vec::new(),
            under: "/admin/structure/tiles".to_string(),
            edited_at: format!("/admin/structure/tiles/{placement}/edit"),
        },
        Kind {
            name: "menu link",
            item: orchard,
            edits: strings(&["access content", "administer menus"]),
            sees: strings(&["access content", "view any content", "translate content"]),
            told: true,
            deletes: Vec::new(),
            under: "/admin/structure/menus".to_string(),
            edited_at: format!("/admin/structure/menus/{menu}/{orchard}/edit"),
        },
    ]
}

fn borrowed(of: &[String]) -> Vec<&str> {
    of.iter().map(String::as_str).collect()
}

/// For each kind, who may edit an item may translate it, take the language off
/// the site and go back, on the one screen and with the tools; and who may only
/// see it may not, on any address of the screen.
#[test]
fn who_may_edit_an_item_translates_it_and_who_only_sees_it_does_not() {
    run_test(async {
        let app = site().await;
        for kind in kinds(app).await {
            let (name, item) = (kind.name, kind.item);
            let at = italian(item);
            let editor = Browser::holding(app, &borrowed(&kind.edits)).await;

            // The screens of the editor.
            let list = editor.page(&languages(item)).await;
            assert!(list.contains("Add the Italian translation"), "{name}");
            editor
                .save(item, &[("title", "Primo"), ("_published", "1")])
                .await;
            assert_eq!(shown(app, item).await.unwrap().0, "Primo", "{name}");
            let form = editor.page(&at).await;
            assert!(form.contains("Remove the Italian translation"), "{name}");
            editor
                .save(item, &[("title", "Secondo"), ("_published", "1")])
                .await;
            let history = editor.page(&format!("{at}/revisions")).await;
            assert!(
                history.contains(&format!("href=\"{at}\"")),
                "{name}: the history leads to the form"
            );
            let said = versions(app, item).await;
            assert_eq!(said.len(), 2, "{name}");
            let (first, second) = (said[0].0, said[1].0);
            editor.page(&format!("{at}/revisions/{first}")).await;
            let compared = format!("{at}/revisions/compare?from={first}&to={second}");
            assert!(editor.page(&compared).await.contains("Primo"), "{name}");
            editor
                .submit(
                    &format!("{at}/revisions"),
                    "revision_revert_form",
                    &format!("{at}/revert/{first}"),
                    &[],
                )
                .await;
            assert_eq!(shown(app, item).await.unwrap().0, "Primo", "{name}");

            // The tools say the same.
            let words = json!({ "id": item, "language": "it", "title": "Terzo", "fields": {} });
            let (status, said) = editor.tool("item_translation_save", words.clone()).await;
            assert_eq!(status, StatusCode::OK, "{name}: {said}");
            let back = json!({ "id": item, "language": "it", "revision_id": first });
            let (status, said) = editor.tool("item_translation_revert", back.clone()).await;
            assert_eq!(status, StatusCode::OK, "{name}: {said}");

            // Whoever only sees the item changes nothing, by any address.
            let onlooker = Browser::holding(app, &borrowed(&kind.sees)).await;
            let refused = if kind.told || name == "content" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::NOT_FOUND
            };
            for path in [
                languages(item),
                at.clone(),
                format!("{at}/revisions"),
                format!("{at}/revisions/{first}"),
                compared.clone(),
                format!("{at}/delete-for-good"),
            ] {
                let (status, html) = onlooker.get(&path).await;
                assert_eq!(status, refused, "{name}: {path}");
                assert!(!html.contains("Primo"), "{name}: {path}");
            }
            for path in [
                at.clone(),
                format!("{at}/delete"),
                format!("{at}/revert/{first}"),
                format!("{at}/delete-for-good"),
            ] {
                let (status, _, _) = onlooker.post(&path, "title=Quarto".to_string()).await;
                assert_eq!(status, refused, "{name}: POST {path}");
            }
            for (tool, input) in [
                ("item_translation_save", words),
                ("item_translation_revert", back),
                (
                    "item_translation_remove",
                    json!({ "id": item, "language": "it" }),
                ),
            ] {
                let (status, said) = onlooker.tool(tool, input).await;
                assert!(status.is_client_error(), "{name}: {tool}: {said}");
            }
            assert_eq!(shown(app, item).await.unwrap().0, "Primo", "{name}");

            // Off the site, by who may edit; the words stay.
            let to = editor
                .submit(
                    &at,
                    "content_translation_delete_form",
                    &format!("{at}/delete"),
                    &[],
                )
                .await;
            assert_eq!(to, languages(item), "{name}");
            assert_eq!(shown(app, item).await, None, "{name}");
            assert!(!versions(app, item).await.is_empty(), "{name}");
        }
    });
}

/// Delete for good asks who may delete the original, on every kind.
#[test]
fn who_may_delete_an_item_deletes_its_words_for_good() {
    run_test(async {
        let app = site().await;
        for kind in kinds(app).await {
            let (name, item) = (kind.name, kind.item);
            say(app, item, "Primo", json!({})).await;
            let path = format!("{}/delete-for-good", italian(item));
            let editor = Browser::holding(app, &borrowed(&kind.edits)).await;
            if !kind.deletes.is_empty() {
                let (status, _) = editor.get(&path).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{name}");
                assert!(!editor.page(&italian(item)).await.contains(&path), "{name}");
            }
            let mut deletes = kind.edits.clone();
            deletes.extend(kind.deletes.clone());
            let owner = Browser::holding(app, &borrowed(&deletes)).await;
            assert!(owner.page(&italian(item)).await.contains(&path), "{name}");
            let to = owner
                .submit(&path, "translation_delete_for_good_form", &path, &[])
                .await;
            assert_eq!(to, languages(item), "{name}: back to the languages");
            assert!(versions(app, item).await.is_empty(), "{name}");
        }
    });
}

/// The screens of an item are where its kind is in the admin: the navigation
/// marks that page, and the links back lead to the kind's own form.
#[test]
fn the_screens_of_a_kind_are_under_its_own_page() {
    run_test(async {
        let app = site().await;
        let browser = Browser::administrator(app).await;
        for kind in kinds(app).await {
            let (name, at) = (kind.name, italian(kind.item));
            say(app, kind.item, "Primo", json!({})).await;
            say(app, kind.item, "Secondo", json!({})).await;
            let said = versions(app, kind.item).await;
            let (first, second) = (said[0].0, said[1].0);
            for path in [
                languages(kind.item),
                at.clone(),
                format!("{at}/revisions"),
                format!("{at}/revisions/{first}"),
                format!("{at}/revisions/compare?from={first}&to={second}"),
                format!("{at}/delete-for-good"),
            ] {
                let html = browser.page(&path).await;
                assert_eq!(
                    current_page(&html).as_ref(),
                    Some(&kind.under),
                    "{name}: {path}"
                );
                if name != "content" {
                    assert!(
                        !html.contains(&format!("href=\"/item/{}\"", kind.item)),
                        "{name}: it has no page: {path}"
                    );
                }
            }
            let list = browser.page(&languages(kind.item)).await;
            assert!(
                list.contains(&format!("href=\"{}\"", kind.edited_at)),
                "{name}: {list}"
            );
            // The original, not a translation, is what that page shows.
            browser.page(&kind.edited_at).await;
        }
    });
}

/// The Translate tab is on the edit form of each kind that has one here, and
/// beside the item in its list, for who may use it and for nobody else.
#[test]
fn each_kind_leads_to_its_translations() {
    run_test(async {
        let app = site().await;
        let all = kinds(app).await;
        let of = |name: &str| all.iter().find(|k| k.name == name).unwrap();
        let tab = |item: Uuid| format!("href=\"{}\"", languages(item));

        let (page, photo, hours) = (of("content"), of("media"), of("tile"));
        let orchard = of("menu link");
        let mut edits = page.edits.clone();
        edits.push("access administration pages".to_string());
        let translator = Browser::holding(app, &borrowed(&edits)).await;
        let form = translator.page(&page.edited_at).await;
        assert!(form.contains(&tab(page.item)), "content: {form}");
        edits.retain(|p| p != "translate content");
        let editor = Browser::holding(app, &borrowed(&edits)).await;
        let form = editor.page(&page.edited_at).await;
        assert!(!form.contains(&tab(page.item)), "without the permission");

        // Media: both of its forms, and the library.
        let keeper = Browser::holding(
            app,
            &[
                "access content",
                "access administration pages",
                "access files",
                "access media overview",
                "edit any media",
            ],
        )
        .await;
        let library = "/admin/content/media";
        for path in [
            photo.edited_at.clone(),
            format!("/item/{}/edit", photo.item),
        ] {
            let html = keeper.page(&path).await;
            assert!(html.contains(&tab(photo.item)), "media: {path}");
        }
        let created: i64 = sqlx::query_scalar("SELECT created FROM item WHERE id = $1")
            .bind(photo.item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        // The library has no words search (a later part adds it): a page of
        // the newest that starts just after the greatest id of the photo's
        // second starts at the photo, whatever else the site holds.
        let library =
            format!("{library}?sort=newest&after=ffffffff-ffff-ffff-ffff-ffffffffffff.{created}");
        assert!(
            keeper.page(&library).await.contains(&tab(photo.item)),
            "the library"
        );
        let onlooker = Browser::holding(
            app,
            &[
                "access content",
                "access media overview",
                "translate content",
            ],
        )
        .await;
        let seen = onlooker.page(&library).await;
        let row = format!("id=\"row-{}\"", photo.item);
        assert!(seen.contains(&row) && !seen.contains(&tab(photo.item)));

        // Tiles: the form and the list.
        let builder = Browser::holding(app, &borrowed(&hours.edits)).await;
        let name: String =
            sqlx::query_scalar("SELECT machine_name FROM tile_placement WHERE tile_id = $1")
                .bind(hours.item)
                .fetch_one(&app.db)
                .await
                .unwrap();
        for path in [
            hours.edited_at.clone(),
            format!("/admin/structure/tiles?q={name}"),
        ] {
            let html = builder.page(&path).await;
            assert!(html.contains(&tab(hours.item)), "tile: {path}");
        }

        // Menu links: the form and the page of the menu.
        let menus = Browser::holding(app, &borrowed(&orchard.edits)).await;
        let menu = orchard
            .edited_at
            .trim_end_matches(&format!("/{}/edit", orchard.item));
        for path in [orchard.edited_at.as_str(), menu] {
            let html = menus.page(path).await;
            assert!(html.contains(&tab(orchard.item)), "menu link: {path}");
        }
    });
}

/// What is not words is the same in every language: the form has no box for it
/// and says so, and what a translation is told of it is not shown.
#[test]
fn the_form_asks_for_words_alone_and_names_what_is_shared() {
    run_test(async {
        let app = site().await;
        let browser = Browser::administrator(app).await;
        let boxed = |html: &str, name: &str| {
            let form = common::form_in(html, "content_translation_form").unwrap();
            form.contains(&format!("name=\"{name}\""))
        };
        let shared = |html: &str| {
            let at = html.find("translation-shared").expect("what is shared");
            html[at..].split("</p>").next().unwrap().to_string()
        };

        let menu = menu(app).await;
        let orchard = link(app, &menu, "Orchard", None).await;
        let html = browser.page(&italian(orchard)).await;
        assert!(boxed(&html, "title") && boxed(&html, "description"));
        for name in ["link", "link_title", "parent", "weight", "expanded"] {
            assert!(!boxed(&html, name), "{name}");
        }
        for label in ["Link (address)", "Parent link", "Weight"] {
            assert!(shared(&html).contains(label), "{}", shared(&html));
        }

        let (photo, _) = image(app, "The barn", "A red barn").await;
        say(app, photo, "Il fienile", json!({})).await;
        let html = browser.page(&italian(photo)).await;
        // The button names the language, as the page it leads to does.
        let removes = common::form_in(&html, "content_translation_delete_form").unwrap();
        assert!(
            removes.contains(">Remove the Italian translation<")
                || removes.contains("value=\"Remove the Italian translation\""),
            "{removes}"
        );
        assert!(boxed(&html, "title") && boxed(&html, "alt") && !boxed(&html, "file"));
        // What the kernel reads off the file is no word, and nobody's to change.
        assert!(!boxed(&html, "mime") && !shared(&html).contains("Width"));
        assert!(shared(&html).contains("File"), "{}", shared(&html));
        assert!(html.contains("Original: A red barn"));

        // Each tile type asks for its words, and for none of its settings.
        for (item_type, fields, words, settings) in [
            (
                "gather_query",
                json!({ "gather": "bg167g_none", "items": 3 }),
                &[][..],
                &["gather", "spread", "row", "items", "offset"][..],
            ),
            ("menu", json!({ "menu": "main" }), &[], &["menu", "display"]),
            (
                "language_switcher",
                json!({ "languages": ["en", "it"] }),
                &[],
                &["languages"],
            ),
            (
                "search_form",
                json!({ "search_label": "Find", "search_placeholder": "Word" }),
                &["search_label", "search_placeholder"],
                &["title_heading"],
            ),
        ] {
            let made = item(app, item_type, "Aside", fields.clone()).await;
            let html = browser.page(&italian(made)).await;
            for name in words {
                assert!(boxed(&html, name), "{item_type}: {name}");
            }
            for name in settings {
                assert!(!boxed(&html, name), "{item_type}: {name}");
            }
            let shared = shared(&html);
            for label in ["Region", "Weight", "Visibility"] {
                assert!(shared.contains(label), "{item_type}: {shared}");
            }
            // A setting somebody sends for one language is not kept as words,
            // and one that changes on the tile is not news to a translator.
            let setting = settings[0];
            if fields.get(setting).is_some() {
                say(app, made, "A lato", json!({ setting: fields[setting] })).await;
                let (_, kept) = shown(app, made).await.unwrap();
                assert!(kept.get(setting).is_none(), "{item_type}: {kept}");
            }
        }
    });
}

/// A visitor reads a picture's name and alternative text in the page's
/// language, from a Media field, a File field and a gather's rows; not a draft,
/// and not a language that was taken off the site. Every change shows at once.
#[test]
fn a_visitor_reads_a_picture_in_the_pages_language() {
    run_test(async {
        let app = site().await;
        let farm = content_type(
            app,
            json!([
                { "field_name": "photo", "label": "Photo", "field_type": "Media" },
                { "field_name": "scan", "label": "Scan", "field_type": "File" }
            ]),
        )
        .await;
        let (photo, _) = image(app, "The barn", "A red barn").await;
        let (scan, file) = image(app, "The deed", "An old deed").await;
        let fields = json!({ "photo": [photo.to_string()], "scan": file.to_string() });
        let page = item(app, &farm, "The farm", fields).await;
        let visitor = async |path: String| {
            let request = Request::get(&path).body(Body::empty()).unwrap();
            let response = app.request(request).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024).await;
            String::from_utf8_lossy(&bytes.unwrap()).into_owned()
        };
        let both = async |photo: &str, scan: &str, when: &str| {
            let italian = visitor(format!("/it/item/{page}")).await;
            for alt in [photo, scan] {
                assert!(
                    italian.contains(&format!("alt=\"{alt}\"")),
                    "{when}: {alt}: {italian}"
                );
            }
            let english = visitor(format!("/item/{page}")).await;
            for alt in ["A red barn", "An old deed"] {
                assert!(english.contains(&format!("alt=\"{alt}\"")), "{when}");
            }
        };
        both("A red barn", "An old deed", "before").await;

        let browser = Browser::administrator(app).await;
        browser
            .save(
                photo,
                &[("title", "Il fienile"), ("alt", "Un fienile rosso")],
            )
            .await;
        both("A red barn", "An old deed", "a draft").await;
        for (item, title, alt) in [
            (photo, "Il fienile", "Un fienile rosso"),
            (scan, "Atto", "Un vecchio atto"),
        ] {
            let values = [("title", title), ("alt", alt), ("_published", "1")];
            browser.save(item, &values).await;
        }
        both("Un fienile rosso", "Un vecchio atto", "published").await;

        // The rows of a gather, by the statements a listing reads them with.
        let items = app.state.items();
        let url = |uri: &str| uri.to_string();
        let visitor = UserContext::anonymous();
        let rows = items
            .media_for_rows(&[photo], &[page], &[], &visitor, Some("it"), url)
            .await
            .unwrap();
        assert_eq!(rows[&photo]["name"], "Il fienile");
        assert_eq!(rows[&photo]["alt"], "Un fienile rosso");
        let rows = items
            .files_for_rows(&[file], &[page], Some("it"), url)
            .await
            .unwrap();
        assert_eq!(rows[&file].entry["alt"], "Un vecchio atto");

        // Back to other words, off the site, and deleted for good.
        browser
            .save(
                photo,
                &[
                    ("title", "Il granaio"),
                    ("alt", "Un granaio"),
                    ("_published", "1"),
                ],
            )
            .await;
        both("Un granaio", "Un vecchio atto", "other words").await;
        let at = italian(photo);
        let first = versions(app, photo).await;
        let first = first.iter().rfind(|(_, t)| t == "Il fienile").unwrap().0;
        browser
            .submit(
                &format!("{at}/revisions"),
                "revision_revert_form",
                &format!("{at}/revert/{first}"),
                &[],
            )
            .await;
        both("Un fienile rosso", "Un vecchio atto", "gone back").await;
        browser
            .submit(
                &at,
                "content_translation_delete_form",
                &format!("{at}/delete"),
                &[],
            )
            .await;
        both("A red barn", "Un vecchio atto", "off the site").await;
        let gone = format!("{}/delete-for-good", italian(scan));
        browser
            .submit(&gone, "translation_delete_for_good_form", &gone, &[])
            .await;
        both("A red barn", "An old deed", "deleted for good").await;
    });
}

/// A visitor reads a tile in the page's language as soon as it is saved, and the
/// original's as soon as the language is off the site.
#[test]
fn a_visitor_reads_a_tile_in_the_pages_language() {
    run_test(async {
        let app = site().await;
        let farm = content_type(app, json!([])).await;
        let page = item(app, &farm, "The farm", json!({})).await;
        let own_page = format!("/item/{page}");
        let (hours, _) = tile(app, "Hours", "<p>Nine to five</p>", &own_page).await;
        let reads = async |words: [&str; 2], when: &str| {
            let request = Request::get(format!("/it{own_page}"))
                .body(Body::empty())
                .unwrap();
            let response = app.request(request).await;
            let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024).await;
            let html = String::from_utf8_lossy(&bytes.unwrap()).into_owned();
            for word in words {
                assert!(html.contains(word), "{when}: {word}: {html}");
            }
        };
        reads(["Hours", "Nine to five"], "before").await;
        let builder = Browser::holding(app, &["access content", "administer site"]).await;
        let words = [
            ("title", "Orari"),
            ("body", "<p>Dalle nove alle cinque</p>"),
        ];
        builder.save(hours, &[words[0], words[1]]).await;
        reads(["Hours", "Nine to five"], "a draft").await;
        builder
            .save(hours, &[words[0], words[1], ("_published", "1")])
            .await;
        reads(["Orari", "Dalle nove alle cinque"], "published").await;
        let at = italian(hours);
        builder
            .submit(
                &at,
                "content_translation_delete_form",
                &format!("{at}/delete"),
                &[],
            )
            .await;
        reads(["Hours", "Nine to five"], "off the site").await;
    });
}

/// A tile of a moderated type has the states of its workflow on the form, as
/// content has, and the list of what waits leads who may edit tiles to it.
#[test]
fn a_moderated_tile_waits_in_the_list_with_its_form() {
    run_test(async {
        let app = site().await;
        let settings = json!({
            "fields": [{ "field_name": "body", "label": "Body", "field_type": "TextLong" }],
            "tile": { "renderer": "text" },
            "moderation": true,
        });
        let notice = a_type(app, "tile", settings).await;
        let words =
            json!({ "body": { "value": "<p>Mind the dog</p>", "format": "filtered_html" } });
        let tile = item(app, &notice, "Notice", words).await;
        let builder = Browser::holding(
            app,
            &[
                "access content",
                "access administration pages",
                "administer site",
                "view latest version",
                "use editorial transition create_new_draft",
            ],
        )
        .await;
        let title = own("Avviso ");
        let at = italian(tile);
        let form = builder.page(&at).await;
        assert!(form.contains("name=\"_moderation_state\"") && !form.contains("_published_box"));
        builder
            .submit(
                &at,
                "content_translation_form",
                &at,
                &[
                    ("title", &title),
                    ("body", "<p>Attenti al cane</p>"),
                    ("_moderation_state", "draft"),
                ],
            )
            .await;
        assert_eq!(shown(app, tile).await, None, "readers have no draft");
        // A translation has no address of its own, and its version says none.
        let addresses: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT v.alias FROM item_revision v JOIN item i ON i.id = v.item_id \
             WHERE i.host_id = $1 AND i.kind = 8",
        )
        .bind(tile)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(addresses, [None]);
        let list = builder.page("/admin/content/moderated").await;
        let found = list.find(&title).expect("what waits is listed");
        let row = &list[list[..found].rfind("<tr").unwrap()..];
        let row = &row[..row.find("</tr>").unwrap()];
        assert!(row.contains(&format!("href=\"{at}\"")), "{row}");
    });
}

/// What the kernel writes of a file is no choice of the site's: its field form
/// does not ask what it is in other languages, and still saves the rest.
#[test]
fn the_form_of_a_system_field_offers_no_languages() {
    run_test(async {
        let app = site().await;
        let text = json!({ "Text": { "max_length": null } });
        let farm = content_type(
            app,
            json!([
                { "field_name": "mime", "label": "MIME type", "field_type": text,
                  "settings": { "system": true } },
                { "field_name": "motto", "label": "Motto", "field_type": text }
            ]),
        )
        .await;
        let owner = Browser::administrator(app).await;
        let at = |field: &str| format!("/admin/structure/types/{farm}/fields/{field}/edit");
        assert!(
            owner
                .page(&at("motto"))
                .await
                .contains("name=\"translated\"")
        );
        let html = owner.page(&at("mime")).await;
        assert!(!html.contains("name=\"translated\""), "{html}");
        assert!(!html.contains("In other languages"), "{html}");
        let to = at("mime");
        owner
            .submit(&to, "field_edit_form", &to, &[("label", "Kind of file")])
            .await;
        let kept: Value =
            sqlx::query_scalar("SELECT settings->'fields'->0 FROM item_type WHERE type = $1")
                .bind(&farm)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(kept["settings"].get("translatable").is_none(), "{kept}");
    });
}

/// A tile type's settings are shared without its owner saying so, and saving
/// one field of the type stores no such choice for the others. What the owner
/// did say stays as it is: `null`, too, which says that each language has its
/// own.
#[test]
fn saving_one_field_of_a_tile_type_makes_no_choice_for_the_others() {
    run_test(async {
        use trovato_kernel::content::translation::Part;
        let app = site().await;
        let text = json!({ "Text": { "max_length": null } });
        let field = |name: &str, settings: Value| {
            json!({ "field_name": name, "label": name, "field_type": text,
                    "required": false, "cardinality": 1, "settings": settings })
        };
        let settings = json!({
            "has_page": false,
            "tile": { "renderer": "gather" },
            "fields": [
                field("gather", json!({})),
                field("spread", json!({ "tile_value": "spread" })),
                field("row", json!({ "translatable": null })),
                field("items", json!({ "translatable": true })),
                field("offset", json!({ "translatable": false })),
            ],
        });
        let name = a_type(app, "tile", settings.clone()).await;
        let types = app.state.content_types();
        let parts = || {
            let made = types.get(&name).expect("the type");
            made.fields.iter().map(Part::of).collect::<Vec<_>>()
        };
        let as_said = [
            Part::Shared,
            Part::Shared,
            Part::Whole,
            Part::Whole,
            Part::Shared,
        ];
        assert_eq!(parts(), as_said);
        types
            .update_field(&name, "gather", "Which gather", false, 1)
            .await
            .unwrap();
        let mut wanted = settings["fields"].clone();
        wanted[0]["label"] = json!("Which gather");
        let stored: Value =
            sqlx::query_scalar("SELECT settings->'fields' FROM item_type WHERE type = $1")
                .bind(&name)
                .fetch_one(&app.db)
                .await
                .unwrap();
        for (stored, wanted) in stored
            .as_array()
            .unwrap()
            .iter()
            .zip(wanted.as_array().unwrap())
        {
            assert_eq!(stored["label"], wanted["label"]);
            assert_eq!(
                stored["settings"], wanted["settings"],
                "{}",
                wanted["label"]
            );
        }
        assert_eq!(parts(), as_said, "and reads as before");
    });
}

/// A menu made of link items shows the Italian text of a link, keeps its place,
/// and shows no draft. The menus of a page are
/// `menu_translation_test`'s; this is the reading of one menu by itself (`menu::item_links`).
#[test]
fn a_menu_of_links_is_drawn_in_the_pages_language() {
    run_test(async {
        let app = site().await;
        let menu = menu(app).await;
        let orchard = link(app, &menu, "Orchard", None).await;
        let builder = Browser::holding(app, &["access content", "administer menus"]).await;
        let title = async || {
            let menus = item_links::load(&app.state, &[menu.as_str()], "it")
                .await
                .expect("load the menu");
            let tree = menus.tree(&app.state, &admin(), &menu, "/").await;
            let link = tree.first().expect("the link").clone();
            assert!(link.path.ends_with("/orchard"), "{link:?}");
            link.title
        };
        assert_eq!(title().await, "Orchard");
        builder.save(orchard, &[("title", "Frutteto")]).await;
        assert_eq!(title().await, "Orchard", "a draft");
        builder
            .save(orchard, &[("title", "Frutteto"), ("_published", "1")])
            .await;
        assert_eq!(title().await, "Frutteto");
    });
}

/// No save, move or replacement of an original changes a word of its
/// translations, and a link deleted takes none of those under it along.
#[test]
fn a_change_of_the_original_leaves_every_language() {
    run_test(async {
        let app = site().await;
        let items = app.state.items();
        let change = async |item: Uuid, changes: Value| {
            let changes: UpdateItem = serde_json::from_value(changes).unwrap();
            items.update(item, changes, &admin()).await.unwrap();
        };
        let words = async |item: Uuid| (shown(app, item).await.unwrap(), versions(app, item).await);

        // A media item whose file is replaced.
        let (photo, _) = image(app, "The barn", "A red barn").await;
        say(app, photo, "Il fienile", json!({ "alt": "Un fienile" })).await;
        let before = words(photo).await;
        let other = upload(app).await;
        let fields = json!({ "file": other.to_string(), "alt": "A blue barn" });
        change(photo, json!({ "fields": fields })).await;
        assert_eq!(words(photo).await, before);
        assert_eq!(before.0.1, json!({ "alt": "Un fienile" }));

        // A tile saved on its own screen, moved to another region.
        let (hours, placement) = tile(app, "Hours", "<p>Nine</p>", "/bg167g-nowhere").await;
        let body = json!({ "body": { "value": "<p>Nove</p>", "format": "filtered_html" } });
        say(app, hours, "Orari", body).await;
        let before = words(hours).await;
        let builder = Browser::administrator(app).await;
        let at = format!("/admin/structure/tiles/{placement}/edit");
        let values = [
            ("label", "Opening hours"),
            ("region", "footer"),
            ("tile_type", "custom_html"),
            ("body", "<p>Ten</p>"),
            ("format", "filtered_html"),
            ("title_heading", "h2"),
            ("weight", "4"),
            ("status", "1"),
        ];
        builder.submit(&at, "tile_form", &at, &values).await;
        let title = items.load(hours).await.unwrap().unwrap().title;
        assert_eq!(title, "Opening hours");
        assert_eq!(words(hours).await, before);

        // A menu link that moves, and one whose parent is deleted.
        let menu = menu(app).await;
        let farm = link(app, &menu, "Farm", None).await;
        let orchard = link(app, &menu, "Orchard", None).await;
        say(app, orchard, "Frutteto", json!({})).await;
        let before = words(orchard).await;
        let fields = json!({ "link": { "uri": "/orchard" }, "parent": farm, "weight": 7 });
        change(orchard, json!({ "fields": fields })).await;
        assert_eq!(words(orchard).await, before);
        assert!(items.delete(farm, &admin()).await.unwrap());
        assert_eq!(words(orchard).await, before);
    });
}
