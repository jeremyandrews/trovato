// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The history of one language of an item (BG167,
//! `docs/design/translations-as-items.md`, T4): the list of its versions, the
//! comparison and going back, which changes no other language; Delete for good,
//! the one thing that deletes words; and what a translator is told when the
//! original changed since.
//!
//! Each test makes a type and items of its own, and drives the real router.
//!
//! Requires Postgres and Redis.

mod common;

use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tools::{Channel, Mode, Principal, ToolError, invoke, proposals};
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[18..].to_string()
}

fn fields() -> Value {
    json!([
        {"field_name": "tagline", "label": "Tagline", "field_type": {"Text": {"max_length": null}}},
        {"field_name": "history", "label": "The past", "field_type": {"Text": {"max_length": null}}},
        {"field_name": "price", "label": "Price", "field_type": "Integer"},
        {"field_name": "booking", "label": "Booking", "field_type": "Link"}
    ])
}

async fn set_fields(app: &TestApp, name: &str, fields: Value) {
    app.state
        .content_types()
        .replace(name, "House", None, json!({ "fields": fields }))
        .await
        .expect("save the type");
}

/// A type with texts, a price and a link, and its items, gone when the test
/// ends, on a site with Italian, French and German.
async fn house(app: &'static TestApp) -> String {
    common::ensure_translation_table(app);
    app.ensure_plugin_enabled("trovato_content_translation")
        .await;
    for (id, label) in [("it", "Italian"), ("fr", "French"), ("de", "German")] {
        sqlx::query("INSERT INTO language (id, label) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(label)
            .execute(&app.db)
            .await
            .unwrap();
    }
    app.state.reload_languages().await.unwrap();
    let name = format!("house_{}", suffix());
    let owned = name.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = $1",
            "DELETE FROM item_type WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&app.db).await;
        }
        app.state.content_types().invalidate(&owned);
    });
    set_fields(app, &name, fields()).await;
    name
}

/// A house in English, published or not.
async fn casale(app: &TestApp, item_type: &str, status: i16) -> Uuid {
    let input = CreateItem {
        item_type: item_type.to_string(),
        title: "The farmhouse".to_string(),
        author_id: Uuid::nil(),
        status: Some(status),
        promote: None,
        sticky: None,
        fields: Some(json!({
            "tagline": "Quiet", "history": "Built in 1820", "price": 100,
            "booking": {"uri": "/book", "title": "Book"}
        })),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    app.state.items().create(input, &admin()).await.unwrap().id
}

/// Save `item` with `changes`; its new version.
async fn edit(app: &TestApp, item: Uuid, changes: Value) -> Uuid {
    let changes: UpdateItem = serde_json::from_value(changes).unwrap();
    let saved = app.state.items().update(item, changes, &admin()).await;
    saved.unwrap().unwrap().current_revision_id.unwrap()
}

/// Save the words of `item` in `language`.
async fn say(app: &TestApp, item: Uuid, language: &str, title: &str, fields: Value) {
    app.state
        .items()
        .translate(item, language, title, &fields, &admin())
        .await
        .unwrap();
}

/// Limit who may view and who may edit `field` of the type `house`.
async fn limit(app: &TestApp, house: &str, field: &str, view: bool, edit: bool) {
    let limits = [(field.to_string(), FieldLimits { view, edit })];
    let types = app.state.content_types();
    types.set_field_limits(house, &limits).await.unwrap();
}

/// The languages of `item` whose original changed since, as an administrator is
/// told.
async fn behind(app: &TestApp, item: Uuid) -> Vec<String> {
    let items = app.state.items();
    items.invalidate(item);
    let original = items.load(item).await.unwrap().unwrap();
    let changes = items.original_changes(&original, &admin()).await.unwrap();
    let mut languages: Vec<String> = changes.into_keys().collect();
    languages.sort();
    languages
}

/// A version of a translation.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct Version {
    id: Uuid,
    title: String,
    fields: Value,
    status: i16,
    source: Option<Uuid>,
}

/// The versions of `item` in `language`, oldest first.
async fn versions(app: &TestApp, item: Uuid, language: &str) -> Vec<Version> {
    sqlx::query_as(
        "SELECT r.id, r.title, r.fields, r.status, r.source_revision_id AS source \
         FROM item_revision r JOIN item i ON i.id = r.item_id \
         WHERE i.kind = 8 AND i.host_id = $1 AND i.language = $2 ORDER BY r.created, r.id",
    )
    .bind(item)
    .bind(language)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

fn titles(versions: &[Version]) -> Vec<&str> {
    versions.iter().map(|v| v.title.as_str()).collect()
}

/// The id of the translation item of `item` in `language`.
async fn translation(app: &TestApp, item: Uuid, language: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM item WHERE kind = 8 AND host_id = $1 AND language = $2")
        .bind(item)
        .bind(language)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// What readers are shown of `item` in `language`.
async fn shown(app: &TestApp, item: Uuid, language: &str) -> Option<(String, Value)> {
    sqlx::query_as(
        "SELECT title, fields FROM item_translation WHERE item_id = $1 AND language = $2",
    )
    .bind(item)
    .bind(language)
    .fetch_optional(&app.db)
    .await
    .unwrap()
}

/// The address of the screens of `item` in Italian.
fn screens(item: Uuid) -> String {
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
        let name = common::username("history_admin");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        Self {
            app,
            id: common::user_id_of(app, &name).await,
            cookies,
            ip: test_ip_for(&name),
        }
    }

    async fn holding(app: &'static TestApp, permissions: &[&str]) -> Self {
        let (id, cookies) = common::user_holding(app, "history", permissions).await;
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

    async fn send(&self, request: Request<Body>) -> (StatusCode, String) {
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        let request = Request::get(path).header("x-forwarded-for", &self.ip);
        self.send(request.body(Body::empty()).unwrap()).await
    }

    async fn post(&self, path: &str, body: String) -> (StatusCode, String) {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &self.ip)
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }

    /// The fields the form `id` of the page at `path` sends by itself, the
    /// hidden `more` too.
    async fn form(&self, path: &str, id: &str, more: &[&str]) -> String {
        let (status, html) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let mut body = common::form_fields(&html, id);
        for name in more {
            let form = common::form_in(&html, id).unwrap();
            let value = common::input_value_in(form, name).unwrap_or_default();
            body.push_str(&format!("&{name}={}", urlencoding::encode(&value)));
        }
        body
    }

    /// Go back to `version` of `item` in Italian, from its list.
    async fn go_back(&self, item: Uuid, version: Uuid) -> (StatusCode, String) {
        let at = screens(item);
        let list = format!("{at}/revisions");
        let body = self.form(&list, "revision_revert_form", &[]).await;
        self.post(&format!("{at}/revert/{version}"), body).await
    }

    /// Save the Italian form of `item` with `values`.
    async fn save(&self, item: Uuid, values: &[(&str, &str)]) -> (StatusCode, String) {
        let path = screens(item);
        let mut body = self
            .form(&path, "content_translation_form", &["_source_revision"])
            .await;
        for (name, value) in values {
            body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
        }
        self.post(&path, body).await
    }
}

/// Going back in Italian makes a new version with the old words, says what they
/// were made from, and leaves every other language, the original and the facts
/// that are the same in all of them alone.
#[test]
fn going_back_in_italian_changes_no_other_language() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        let link = |title| json!({"uri": "/book", "title": title});
        say(app, item, "fr", "La ferme", json!({"tagline": "Calme"})).await;
        say(
            app,
            item,
            "de",
            "Das Bauernhaus",
            json!({"tagline": "Ruhig"}),
        )
        .await;
        for (title, tagline, booking) in [
            ("Il casale", "Quieto", "Prenota"),
            ("Il vecchio casale", "Silenzioso", "Riserva"),
        ] {
            let words = json!({"tagline": tagline, "booking": link(booking)});
            say(app, item, "it", title, words).await;
        }
        edit(app, item, json!({"fields": {
            "tagline": "Quiet", "history": "Built in 1820", "price": 120, "booking": link("Book")
        }}))
        .await;
        say(app, item, "it", "Casale antico", json!({"tagline": "Muto"})).await;
        let others = (
            versions(app, item, "fr").await,
            versions(app, item, "de").await,
            app.state.items().load(item).await.unwrap().unwrap(),
        );
        let before = versions(app, item, "it").await;
        assert_eq!(before.len(), 3);
        assert_ne!(before[0].source, before[2].source);

        let browser = Browser::administrator(app).await;
        let (status, list) = browser.get(&format!("{}/revisions", screens(item))).await;
        assert_eq!(status, StatusCode::OK, "the list");
        for title in ["Il casale", "Il vecchio casale", "Casale antico"] {
            assert!(list.contains(title), "{title}");
        }
        assert!(list.contains("Italian"), "the language by its name");
        assert!(!list.contains("La ferme"), "one language's versions alone");
        // The page's one address under `/item/` is the original's own page.
        let id = translation(app, item, "it").await;
        for other in [format!("/item/{item}/"), format!("/item/{id}")] {
            assert!(
                !list.contains(&other),
                "no address of an item's history: {other}"
            );
        }

        let (status, body) = browser.go_back(item, before[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let after = versions(app, item, "it").await;
        assert_eq!(after[..3], before[..], "what was there stays");
        assert_eq!(after.len(), 4);
        assert_eq!(after[3].title, "Il casale");
        assert_eq!(after[3].fields, before[0].fields);
        assert_eq!(after[3].source, before[0].source, "made from what I1 was");
        assert_eq!(versions(app, item, "fr").await, others.0);
        assert_eq!(versions(app, item, "de").await, others.1);
        let original = app.state.items().load(item).await.unwrap().unwrap();
        assert_eq!(original.current_revision_id, others.2.current_revision_id);
        assert_eq!(original.fields["price"], 120);
        let (title, fields) = shown(app, item, "it").await.unwrap();
        assert_eq!(
            (title.as_str(), &fields["tagline"]),
            ("Il casale", &json!("Quieto"))
        );

        // Back to where it is already: no version more.
        browser.go_back(item, before[0].id).await;
        assert_eq!(versions(app, item, "it").await.len(), 4);
    });
}

/// The comparison and the preview show one language's words, a link's title with
/// its address, and a fact that is shared only as part of the page.
#[test]
fn versions_of_a_language_are_compared_and_read() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        for (title, tagline, booking) in [
            ("Il casale", "Quieto", "Prenota"),
            ("Il casale", "Silenzioso", "Riserva"),
        ] {
            let booking = json!({"uri": "/book", "title": booking});
            let words = json!({"tagline": tagline, "booking": booking});
            say(app, item, "it", title, words).await;
        }
        let of = versions(app, item, "it").await;
        let browser = Browser::administrator(app).await;
        let at = format!("{}/revisions", screens(item));
        // The newer first in the address, the older first on the page.
        let (status, page) = browser
            .get(&format!("{at}/compare?from={}&to={}", of[1].id, of[0].id))
            .await;
        assert_eq!(status, StatusCode::OK);
        for piece in [
            "<del class=\"diff-removed\">Quieto</del>",
            "<ins class=\"diff-added\">Silenzioso</ins>",
            "Prenota",
            "Riserva",
            "Booking",
        ] {
            assert!(page.contains(piece), "{piece}: {page}");
        }
        assert!(!page.contains("_words"), "no key of the storage");
        assert!(
            !page.contains("Price"),
            "the item's own facts are not compared"
        );

        let (status, page) = browser.get(&format!("{at}/{}", of[0].id)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            page.contains("Quieto") && page.contains("Prenota"),
            "{page}"
        );
        assert!(
            page.contains("Built in 1820"),
            "what is not translated is the original's"
        );

        // Another language's version, and another item's, is not found here.
        say(app, item, "fr", "La ferme", json!({})).await;
        let other = versions(app, item, "fr").await[0].id;
        let (status, _) = browser.get(&format!("{at}/{other}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = browser
            .get(&format!("{at}/compare?from={other}&to={}", of[0].id))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = browser.go_back(item, other).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(versions(app, item, "it").await, of);
    });
}

/// A language taken off the site has its history, and comes back from it.
#[test]
fn a_removed_language_comes_back() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        let items = app.state.items();
        assert!(
            items
                .withdraw_translation(item, "it", &admin())
                .await
                .unwrap()
        );
        assert_eq!(shown(app, item, "it").await, None);
        let before = versions(app, item, "it").await;
        assert_eq!(before.len(), 2);

        let browser = Browser::administrator(app).await;
        let (_, list) = browser.get(&format!("{}/revisions", screens(item))).await;
        assert!(list.contains("Not on the site"), "{list}");
        let (status, body) = browser.go_back(item, before[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let (title, fields) = shown(app, item, "it").await.expect("back on the site");
        assert_eq!(
            (title.as_str(), &fields["tagline"]),
            ("Il casale", &json!("Quieto"))
        );
        assert_eq!(versions(app, item, "it").await.len(), 3);
    });
}

const HISTORY: [&str; 3] = [
    "revisions",
    "revisions/{0}",
    "revisions/compare?from={0}&to={1}",
];

/// The history is the translator's: who may translate the original reads it and
/// goes back, without the right to edit it. Who may only view it may not, with
/// `view revisions` either: an old version may never have been public.
#[test]
fn a_translator_who_may_not_edit_the_original_goes_back() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        for title in ["Il casale", "Il vecchio casale"] {
            say(app, item, "it", title, json!({})).await;
        }
        let of = versions(app, item, "it").await;
        let ask = async |browser: &Browser, item: Uuid| {
            let mut answers = Vec::new();
            for path in HISTORY {
                let path = path
                    .replace("{0}", &of[0].id.to_string())
                    .replace("{1}", &of[1].id.to_string());
                answers.push(browser.get(&format!("{}/{path}", screens(item))).await.0);
            }
            answers
        };

        let reader = Browser::holding(app, &["access content", "view revisions"]).await;
        assert_eq!(ask(&reader, item).await, [StatusCode::FORBIDDEN; 3]);
        let input = json!({"id": item, "language": "it", "revision_id": of[0].id});
        let (status, body) = reader.tool("item_translation_revert", input).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(versions(app, item, "it").await, of);

        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        let (status, _) = translator.get(&format!("/item/{item}/revisions")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "not the original's history");
        assert_eq!(ask(&translator, item).await, [StatusCode::OK; 3]);
        let (status, body) = translator.go_back(item, of[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            titles(&versions(app, item, "it").await),
            ["Il casale", "Il vecchio casale", "Il casale"]
        );

        // An original the translator may not see has no history for them, nor
        // has an item that is not there, in the same words.
        edit(app, item, json!({"status": 0})).await;
        assert_eq!(ask(&translator, item).await, [StatusCode::NOT_FOUND; 3]);
        assert_eq!(
            ask(&translator, Uuid::now_v7()).await,
            [StatusCode::NOT_FOUND; 3]
        );
        assert_eq!(ask(&reader, item).await, [StatusCode::NOT_FOUND; 3]);
    });
}

/// A media item is translated by who may edit it: `translate content` alone
/// opens none of its history.
#[test]
fn the_history_of_a_media_items_words_is_its_editors() {
    run_test(async {
        let app = shared_app().await;
        house(app).await;
        common::ensure_plugin_tables(app, "trovato_media");
        app.ensure_plugin_enabled("trovato_media").await;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language, item_group_id) \
             VALUES ($1, 'image', 'The door', $2, 1, 1, 1, '{}', $3, 'en', $1)",
        )
        .bind(id)
        .bind(Uuid::nil())
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .unwrap();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&app.db)
                .await;
        });
        for title in ["La porta", "Il portone"] {
            say(app, id, "it", title, json!({})).await;
        }
        let first = versions(app, id, "it").await[0].id;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        let (status, _) = translator.get(&format!("{}/revisions", screens(id))).await;
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{status}"
        );
        let browser = Browser::administrator(app).await;
        let (status, body) = browser.go_back(id, first).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            titles(&versions(app, id, "it").await),
            ["La porta", "Il portone", "La porta"]
        );
    });
}

/// A field a translator may not see is in no list, comparison or old version,
/// and one they may not change does not go back.
#[test]
fn a_limited_field_is_in_no_old_version() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        for (title, past) in [("Il casale", "Segreto"), ("Il vecchio casale", "Riservato")] {
            say(app, item, "it", title, json!({"history": past})).await;
        }
        let limit = async |view, edit| {
            let limits = FieldLimits { view, edit };
            let types = app.state.content_types();
            types
                .set_field_limits(&house, &[("history".into(), limits)])
                .await
                .unwrap();
        };
        limit(true, true).await;
        let of = versions(app, item, "it").await;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        for path in HISTORY {
            let path = path
                .replace("{0}", &of[0].id.to_string())
                .replace("{1}", &of[1].id.to_string());
            let (status, page) = translator.get(&format!("{}/{path}", screens(item))).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            for hidden in ["Segreto", "Riservato", "Built in 1820", "The past"] {
                assert!(!page.contains(hidden), "{path}: {hidden}");
            }
        }
        let (status, _) = translator.go_back(item, of[0].id).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(versions(app, item, "it").await, of);
        limit(false, false).await;
    });
}

/// The id of a translation opens none of the item's version screens and none of
/// its tools: its history has one address, under its original.
#[test]
fn a_translations_id_opens_no_version_screen() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        for title in ["Il casale", "Il vecchio casale"] {
            say(app, item, "it", title, json!({"tagline": "Quieto"})).await;
        }
        let id = translation(app, item, "it").await;
        let of = versions(app, item, "it").await;
        let (first, second) = (of[0].id, of[1].id);
        let browser = Browser::administrator(app).await;
        for path in [
            format!("/item/{id}/revisions"),
            format!("/item/{id}/revisions/{first}"),
            format!("/item/{id}/revisions/compare?from={first}&to={second}"),
            format!("/item/{id}/revisions/{first}/delete"),
            format!("/item/{id}/latest"),
            format!("/item/{id}/edit"),
            format!("/item/{id}/delete"),
            // Nor is it an original.
            format!("/admin/content/{id}/translate/fr/revisions"),
        ] {
            assert_eq!(browser.get(&path).await.0, StatusCode::NOT_FOUND, "{path}");
        }
        for tool in ["item_revert", "item_revision_delete"] {
            let input = json!({"id": id, "revision_id": first});
            let (status, body) = browser.tool(tool, input).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{tool}: {body}");
        }
        assert_eq!(versions(app, item, "it").await, of);

        // The tool of its own goes by the original and the language.
        let input = json!({"id": item, "language": "it", "revision_id": first});
        let (status, body) = browser.tool("item_translation_revert", input).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(versions(app, item, "it").await.len(), 3);
    });
}

/// Words of a field that has gone since, or that is the same in every language
/// now, stay in the old version: the screen names them, and going back brings
/// neither them back nor loses what the newest version keeps of the field.
#[test]
fn words_of_a_field_that_is_gone_stay_in_their_version() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        for (title, tagline, past) in [
            ("Il casale", "Quieto", "Del 1820"),
            ("Il vecchio casale", "Silenzioso", "Del 1821"),
        ] {
            let words = json!({"tagline": tagline, "history": past});
            say(app, item, "it", title, words).await;
        }
        let browser = Browser::administrator(app).await;
        let before = versions(app, item, "it").await;
        let list = format!("{}/revisions", screens(item));
        let (_, html) = browser.get(&list).await;
        assert!(!html.contains("would stay"), "nothing is left behind yet");

        let mut now = fields();
        now.as_array_mut().unwrap().remove(1);
        now[0]["settings"] = json!({"translatable": false});
        set_fields(app, &house, now).await;
        for path in [list.clone(), format!("{list}/{}", before[0].id)] {
            let (_, html) = browser.get(&path).await;
            assert!(html.contains("would stay"), "{path}: {html}");
            assert!(
                html.contains("Tagline") && html.contains("history"),
                "{html}"
            );
        }
        let (status, body) = browser.go_back(item, before[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let after = versions(app, item, "it").await;
        assert_eq!(after[..2], before[..], "the old versions have their words");
        assert_eq!(after[2].title, "Il casale");
        assert_eq!(after[2].fields, before[1].fields, "as the newest kept them");
    });
}

/// Going back on the original changes what is the same in every language: its
/// history says which languages a version would change, and in what.
#[test]
fn the_originals_history_names_the_languages_it_would_change() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        let fields = |tagline: &str, price: i64| {
            json!({"fields": {
                "tagline": tagline, "history": "Built in 1820", "price": price,
                "booking": {"uri": "/book", "title": "Book"}
            }})
        };
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        say(app, item, "fr", "La ferme", json!({})).await;
        say(app, item, "de", "Das Bauernhaus", json!({})).await;
        let items = app.state.items();
        items
            .withdraw_translation(item, "de", &admin())
            .await
            .unwrap();
        let browser = Browser::administrator(app).await;
        let list = format!("/item/{item}/revisions");
        assert!(!browser.get(&list).await.1.contains("Also changes"));

        // The price is everybody's. The tagline is the original's in French,
        // which does not translate it.
        edit(app, item, fields("Quiet", 120)).await;
        let (_, html) = browser.get(&list).await;
        assert!(
            html.contains("Also changes French, Italian: Price."),
            "{html}"
        );
        assert_eq!(
            html.matches("Also changes").count(),
            1,
            "one version differs"
        );
        edit(app, item, fields("Very quiet", 100)).await;
        let (_, html) = browser.get(&list).await;
        assert!(html.contains("Also changes French: Tagline."), "{html}");
        assert!(html.contains("Also changes Italian: Price."), "{html}");
        assert!(
            html.contains("Also changes French: Tagline, Price."),
            "{html}"
        );
        for said in html.split("Also changes").skip(1) {
            let said = said.split("</p>").next().unwrap();
            assert!(!said.contains("German"), "no reader has it: {said}");
        }
        assert!(html.contains("Also changes"), "{html}");
    });
}

/// A translator is told that the original's words changed since theirs were
/// written, and which; a save of the words as they are says that they still fit.
/// A changed price is no translator's work.
#[test]
fn a_translator_is_told_that_the_original_changed() {
    run_test(async {
        const NOTE: &str = "The original changed since this translation was written";
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        let browser = Browser::administrator(app).await;
        let list = format!("/admin/content/{item}/translate");
        let fields = |tagline: &str, price: i64| {
            json!({"fields": {
                "tagline": tagline, "history": "Built in 1820", "price": price,
                "booking": {"uri": "/book", "title": "Book"}
            }})
        };
        edit(app, item, fields("Quiet", 120)).await;
        assert!(
            !browser.get(&screens(item)).await.1.contains(NOTE),
            "a price"
        );
        let keep = [("title", "Il casale"), ("tagline", "Quieto")];
        browser.save(item, &keep).await;
        assert_eq!(versions(app, item, "it").await.len(), 1, "nothing to say");

        let current = edit(app, item, fields("Silent", 120)).await;
        for path in [screens(item), format!("{}/revisions", screens(item))] {
            let (_, html) = browser.get(&path).await;
            assert!(html.contains(NOTE), "{path}: {html}");
            assert!(html.contains("Tagline"), "{path}");
        }
        assert!(
            browser
                .get(&list)
                .await
                .1
                .contains("The original changed since")
        );

        let changed: i64 =
            sqlx::query_scalar("UPDATE item SET changed = 5 WHERE id = $1 RETURNING changed")
                .bind(translation(app, item, "it").await)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let (status, body) = browser.save(item, &keep).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let of = versions(app, item, "it").await;
        assert_eq!(
            of.len(),
            2,
            "the save is a version, made from the new original"
        );
        assert_eq!(of[1].source, Some(current));
        assert_eq!((&of[1].title, &of[1].fields), (&of[0].title, &of[0].fields));
        let dated: i64 = sqlx::query_scalar("SELECT changed FROM item WHERE id = $1")
            .bind(translation(app, item, "it").await)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(dated, changed, "no word changed");
        assert!(!browser.get(&screens(item)).await.1.contains(NOTE));
        assert!(
            !browser
                .get(&list)
                .await
                .1
                .contains("The original changed since")
        );
        browser.save(item, &keep).await;
        assert_eq!(versions(app, item, "it").await.len(), 2, "said once");

        // Back to the words of before: what they were made from is old again.
        let (status, body) = browser.go_back(item, of[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    });
}

/// Make the current version of item `id` again, dated `created` and made from
/// `source`, both SQL, and make that the current one; its id.
async fn again(app: &TestApp, id: Uuid, created: &str, source: &str) -> Uuid {
    let version = Uuid::now_v7();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "WITH v AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                               created, source_revision_id) \
                    SELECT $1, item_id, author_id, title, status, fields, {created}, {source} \
                    FROM item_revision \
                    WHERE id = (SELECT current_revision_id FROM item WHERE id = $2) \
                    RETURNING id, item_id) \
         UPDATE item i SET current_revision_id = v.id FROM v WHERE i.id = v.item_id"
    )))
    .bind(version)
    .bind(id)
    .execute(&app.db)
    .await
    .unwrap();
    app.state.items().invalidate(id);
    version
}

/// What the words were made from can be unknown, gone, or saved after the version
/// that is current, as when a stage's older version is published. Going back
/// keeps what the old version says, and a save of the words as they are says that
/// they fit in each case.
#[test]
fn words_of_an_unknown_or_a_gone_original_can_be_said_to_fit() {
    run_test(async {
        const NOTE: &str = "The original changed since";
        const GONE: &str = "is no longer kept, so it is not known whether the original changed";
        let app = shared_app().await;
        let house = house(app).await;
        let browser = Browser::administrator(app).await;
        let keep = [("title", "Il casale"), ("tagline", "Quieto")];
        for (case, told) in [
            ("unknown", None),
            ("gone", Some(GONE)),
            ("later", Some(NOTE)),
        ] {
            let item = casale(app, &house, 1).await;
            say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
            // A version is never changed, so each case adds the one it needs.
            let current = edit(app, item, json!({"title": "The mill"})).await;
            let current = match case {
                // As a version from before versions said it.
                "unknown" => {
                    let id = translation(app, item, "it").await;
                    again(app, id, "created", "NULL").await;
                    current
                }
                "gone" => {
                    sqlx::query("DELETE FROM item_revision WHERE item_id = $1 AND id <> $2")
                        .bind(item)
                        .bind(current)
                        .execute(&app.db)
                        .await
                        .unwrap();
                    current
                }
                _ => again(app, item, "created - 60", "NULL").await,
            };
            let before = versions(app, item, "it").await;
            let first = before.last().unwrap().clone();
            let source = first.source;
            let (_, html) = browser.get(&screens(item)).await;
            let (_, overview) = browser
                .get(&format!("/admin/content/{item}/translate"))
                .await;
            for note in [NOTE, GONE] {
                assert_eq!(html.contains(note), told == Some(note), "{case}: {note}");
            }
            assert_eq!(overview.contains(NOTE), told == Some(NOTE), "{case}");

            browser.save(item, &keep).await;
            let of = versions(app, item, "it").await;
            assert_eq!(of.len(), before.len() + 1, "{case}");
            assert_eq!(of.last().unwrap().source, Some(current), "{case}");
            let (_, html) = browser.get(&screens(item)).await;
            assert!(!html.contains(NOTE) && !html.contains(GONE), "{case}");

            say(app, item, "it", "Il mulino", json!({})).await;
            browser.go_back(item, first.id).await;
            let of = versions(app, item, "it").await;
            assert_eq!(
                titles(&of)[before.len() + 1..],
                ["Il mulino", "Il casale"],
                "{case}"
            );
            assert_eq!(of.last().unwrap().source, source, "{case}: as it says");
        }
    });
}

const FOR_GOOD: &str = "translation_delete_for_good_form";

/// Delete for good says how many versions go and which stages hold one, needs
/// the right to delete the original, and takes one language alone.
#[test]
fn delete_for_good_asks_and_takes_one_language() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "fr", "La ferme", json!({})).await;
        for title in ["Il casale", "Il vecchio casale"] {
            say(app, item, "it", title, json!({})).await;
        }
        let id = translation(app, item, "it").await;
        // A stage's own version, as a part to come makes them.
        let stage = common::create_test_stage(app, "bg167d").await;
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item_revision WHERE stage_id = $1",
                "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&app.db).await;
            }
        });
        sqlx::query(
            "WITH v AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                                   created, stage_id) \
                        SELECT $1, id, author_id, 'Il casale in primavera', 1, '{}', changed + 1, $3 \
                        FROM item WHERE id = $2 RETURNING id, item_id) \
             INSERT INTO stage_item_revision (stage_id, item_id, revision_id, staged_at) \
             SELECT $3, item_id, id, 1 FROM v",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(stage)
        .execute(&app.db)
        .await
        .unwrap();
        let label: String = sqlx::query_scalar("SELECT label FROM category_tag WHERE id = $1")
            .bind(stage)
            .fetch_one(&app.db)
            .await
            .unwrap();

        let path = format!("{}/delete-for-good", screens(item));
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        assert_eq!(translator.get(&path).await.0, StatusCode::FORBIDDEN);
        let (_, form) = translator.get(&screens(item)).await;
        assert!(!form.contains("delete-for-good"), "not offered");
        assert_eq!(
            translator.post(&path, String::new()).await.0,
            StatusCode::FORBIDDEN
        );
        let input = json!({"id": item, "language": "it"});
        let (status, body) = translator.tool("item_translation_delete", input).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        let browser = Browser::administrator(app).await;
        assert!(
            browser
                .get(&screens(item))
                .await
                .1
                .contains("delete-for-good")
        );
        let (status, page) = browser.get(&path).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            page.contains("Italian") && page.contains("3 versions"),
            "{page}"
        );
        assert!(page.contains(&label), "the stage that holds one: {page}");
        assert_eq!(versions(app, item, "it").await.len(), 3, "asked, not done");

        let body = browser
            .form(&path, FOR_GOOD, &["_newest", "_versions"])
            .await;
        let (status, body) = browser.post(&path, body).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(versions(app, item, "it").await.is_empty());
        assert!(
            app.state.items().load(id).await.unwrap().is_none(),
            "no copy is kept"
        );
        assert_eq!(titles(&versions(app, item, "fr").await), ["La ferme"]);
        assert!(app.state.items().load(item).await.unwrap().is_some());
        assert_eq!(browser.get(&path).await.0, StatusCode::NOT_FOUND);
        // The language starts afresh.
        say(app, item, "it", "La cascina", json!({})).await;
        assert_eq!(titles(&versions(app, item, "it").await), ["La cascina"]);
    });
}

/// Words saved after the page was read are not deleted with those it named,
/// whether the save is done or under way.
#[test]
fn delete_for_good_does_not_take_words_nobody_read() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({})).await;
        let path = format!("{}/delete-for-good", screens(item));
        let browser = Browser::administrator(app).await;
        let body = browser
            .form(&path, FOR_GOOD, &["_newest", "_versions"])
            .await;
        say(app, item, "it", "Il vecchio casale", json!({})).await;
        let (status, page) = browser.post(&path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{page}");
        assert!(page.contains("2 versions"), "the page asks again: {page}");
        assert_eq!(versions(app, item, "it").await.len(), 2);

        // A save that holds the original, as each does, and is not done.
        let body = browser
            .form(&path, FOR_GOOD, &["_newest", "_versions"])
            .await;
        let id = translation(app, item, "it").await;
        let mut saving = app.db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM item WHERE id = $1 FOR NO KEY UPDATE OF item",
        )
        .bind(item)
        .fetch_one(&mut *saving)
        .await
        .unwrap();
        let deleting = tokio::spawn(async move { browser.post(&path, body).await });
        tokio::time::timeout(Duration::from_secs(60), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&app.db)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the deletion waits for the save");
        sqlx::query(
            "WITH v AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                                   created) \
                        SELECT $1, id, author_id, 'Casale antico', 1, '{}', changed + 1 \
                        FROM item WHERE id = $2 RETURNING id, item_id, title) \
             UPDATE item i SET current_revision_id = v.id, title = v.title FROM v \
             WHERE i.id = v.item_id",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .execute(&mut *saving)
        .await
        .unwrap();
        saving.commit().await.unwrap();
        assert_eq!(deleting.await.unwrap().0, StatusCode::CONFLICT);
        assert_eq!(
            titles(&versions(app, item, "it").await),
            ["Il casale", "Il vecchio casale", "Casale antico"]
        );
    });
}

/// Call tool `name` as an agent does whose writes a person applies.
async fn ask(
    app: &TestApp,
    person: Uuid,
    name: &str,
    input: Value,
    mode: Mode,
) -> Result<Value, ToolError> {
    let caller = Principal::session(person);
    let done = invoke(&app.state, &caller, Channel::Mcp, name, input, mode).await;
    done.map(|d| d.into_value())
}

/// A deletion an agent proposes names the newest version and how many there are.
/// Applied days later, or asked for again, it takes nothing it did not count.
#[test]
fn a_proposed_deletion_takes_only_what_it_counted() {
    run_test(async {
        const TOOL: &str = "item_translation_delete";
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        for title in ["Il casale", "Il vecchio casale"] {
            say(app, item, "it", title, json!({})).await;
        }
        let person = Browser::administrator(app).await.id;
        let newest = versions(app, item, "it").await[1].id;

        let known = json!({"id": item, "language": "it", "newest": newest, "versions": 2});
        for missing in ["newest", "versions"] {
            let mut input = known.clone();
            input.as_object_mut().unwrap().remove(missing);
            let refused = ask(app, person, TOOL, input, Mode::Execute).await;
            let Err(ToolError::Conflict { message, detail }) = refused else {
                panic!("without {missing}: {refused:?}");
            };
            let detail = detail.expect("both values, to ask again");
            assert_eq!(detail["newest"], json!(newest), "{message}");
            assert_eq!(detail["versions"], 2, "{message}");
        }

        let proposed = ask(app, person, TOOL, known.clone(), Mode::Execute).await;
        let proposed = proposed.unwrap();
        let summary = proposed["summary"].as_str().unwrap();
        assert!(
            summary.contains("Italian") && summary.contains("2"),
            "{summary}"
        );
        let id: Uuid = proposed["proposal_id"].as_str().unwrap().parse().unwrap();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tool_proposal WHERE id = $1")
                .bind(id)
                .execute(&app.db)
                .await;
        });
        let details = proposals::find(&app.db, id).await.unwrap().unwrap().details;
        assert_eq!(
            (&details["newest"], &details["versions"]),
            (&json!(newest), &json!(2)),
            "{details}"
        );

        say(app, item, "it", "Casale antico", json!({})).await;
        let applied = proposals::apply(&app.state, person, id, true).await;
        assert!(
            matches!(applied, Err(proposals::DecideError::Refused(_))),
            "{applied:?}"
        );
        assert_eq!(versions(app, item, "it").await.len(), 3, "nothing went");

        // Deleted with what there is now; then the language starts afresh, and
        // the same call comes again.
        let newest = versions(app, item, "it").await[2].id;
        let input = json!({"id": item, "language": "it", "newest": newest, "versions": 3});
        let browser = Browser::administrator(app).await;
        let (status, body) = browser.tool(TOOL, input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        say(app, item, "it", "La cascina", json!({})).await;
        let (status, body) = browser.tool(TOOL, input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(titles(&versions(app, item, "it").await), ["La cascina"]);
    });
}

/// A version dated before the newest, as one that comes from elsewhere, is one
/// more than the page counted.
#[test]
fn delete_for_good_counts_an_older_version_too() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({})).await;
        let path = format!("{}/delete-for-good", screens(item));
        let browser = Browser::administrator(app).await;
        let body = browser
            .form(&path, FOR_GOOD, &["_newest", "_versions"])
            .await;
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
             SELECT $1, id, author_id, 'Di prima', 1, '{}', created - 1000 FROM item WHERE id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(translation(app, item, "it").await)
        .execute(&app.db)
        .await
        .unwrap();
        let (status, page) = browser.post(&path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{page}");
        assert!(page.contains("2 versions"), "the page asks again: {page}");
        assert_eq!(versions(app, item, "it").await.len(), 2);
    });
}

/// What a translator may not see is not settled by their save: whoever may see it
/// is still told, and they are not.
#[test]
fn a_change_a_translator_may_not_see_is_still_told() {
    run_test(async {
        const NOTE: &str = "The original changed since this translation was written";
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        let source = versions(app, item, "it").await[0].source;
        limit(app, &house, "history", true, true).await;
        let link = json!({"uri": "/book", "title": "Book"});
        let changed = edit(
            app,
            item,
            json!({"fields": {
                "tagline": "Quiet", "history": "Built in 1790", "price": 100, "booking": link
            }}),
        )
        .await;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        let browser = Browser::administrator(app).await;
        assert!(!translator.get(&screens(item)).await.1.contains(NOTE));

        let keep = [("title", "Il casale"), ("tagline", "Quieto")];
        let (status, _) = translator.save(item, &keep).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(versions(app, item, "it").await.len(), 1, "nothing to say");
        let (status, _) = translator
            .save(item, &[("title", "Il casale"), ("tagline", "Muto")])
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let of = versions(app, item, "it").await;
        assert_eq!((of.len(), of[1].source), (2, source), "as before");
        assert!(!translator.get(&screens(item)).await.1.contains(NOTE));
        let (_, html) = browser.get(&screens(item)).await;
        assert!(html.contains(NOTE) && html.contains("The past"), "{html}");

        // One more, that they see: the note is theirs too, and no save of theirs
        // takes it away, so they are not told that one does.
        edit(app, item, json!({"title": "The mill"})).await;
        let (_, html) = translator.get(&screens(item)).await;
        assert!(html.contains(NOTE) && !html.contains("The past"), "{html}");
        assert!(!html.contains("save it as it is"), "{html}");
        // As does a save that names no version of the original.
        let as_translator = UserContext::authenticated(
            translator.id,
            vec!["access content".into(), "translate content".into()],
        );
        let words = json!({"tagline": "Zitto"});
        let items = app.state.items();
        items
            .translate(item, "it", "Il mulino", &words, &as_translator)
            .await
            .unwrap();
        assert_eq!(versions(app, item, "it").await[2].source, source);

        let last = [("title", "Il mulino"), ("tagline", "Zitto")];
        browser.save(item, &last).await;
        let of = versions(app, item, "it").await;
        assert_eq!(of.len(), 4);
        assert_ne!(of[3].source, Some(changed));
        assert!(!browser.get(&screens(item)).await.1.contains(NOTE));
        limit(app, &house, "history", false, false).await;
    });
}

/// A new domain in the original's text is nothing to translate: who was up to
/// date is, whether or not their own text had the address, and who was behind is.
#[test]
fn moving_the_domain_asks_nothing_of_translators() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let host = format!("https://old-{}.example", Uuid::now_v7().simple());
        let with = |tagline: String, price: i64, uri: String| {
            json!({"fields": {"tagline": tagline, "history": "Built in 1820", "price": price,
                              "booking": {"uri": uri, "title": "Book"}}})
        };
        let item = casale(app, &house, 1).await;
        let book = || "/book".to_string();
        edit(app, item, with(format!("See {host}/a"), 100, book())).await;
        say(app, item, "de", "Das Bauernhaus", json!({})).await;
        edit(app, item, json!({"title": "The mill"})).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Vedi"})).await;
        let own = json!({"tagline": format!("Voir {host}/a")});
        say(app, item, "fr", "La ferme", own).await;
        // A new price is nothing to translate either.
        edit(app, item, with(format!("See {host}/a"), 120, book())).await;
        assert_eq!(behind(app, item).await, ["de"]);
        sqlx::query("UPDATE item SET changed = 5 WHERE id = $1")
            .bind(translation(app, item, "it").await)
            .execute(&app.db)
            .await
            .unwrap();
        // Its address alone is on the old domain, which no translator translates.
        let linked = casale(app, &house, 1).await;
        edit(
            app,
            linked,
            with("Quiet".into(), 100, format!("{host}/book")),
        )
        .await;
        say(app, linked, "it", "Il casale", json!({"tagline": "Quieto"})).await;

        let before = versions(app, item, "it").await;
        trovato_kernel::services::domain_rewrite::run(&app.db, &host, "https://new.example", true)
            .await
            .unwrap();
        assert_eq!(behind(app, item).await, ["de"]);
        let now = app.state.items().load(item).await.unwrap().unwrap();
        assert_eq!(now.fields["tagline"], "See https://new.example/a");
        let after = versions(app, item, "it").await;
        assert_eq!(after[..1], before[..], "no version is changed in place");
        assert_eq!(after.len(), 2);
        assert_eq!(after[1].fields, before[0].fields);
        assert_eq!(after[1].source, now.current_revision_id);
        let dated: i64 = sqlx::query_scalar("SELECT changed FROM item WHERE id = $1")
            .bind(translation(app, item, "it").await)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(dated, 5, "no word changed");
        let french = shown(app, item, "fr").await.unwrap().1;
        assert_eq!(french["tagline"], "Voir https://new.example/a");
        assert!(behind(app, linked).await.is_empty());
        assert_eq!(versions(app, linked, "it").await.len(), 1, "nothing to say");
    });
}

/// While the original has no such link, an old version's title of it comes back
/// all the same, and so does its having none.
#[test]
fn going_back_brings_the_title_of_a_link_the_original_lacks() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        let link = |title: &str| json!({"uri": "/book", "title": title});
        for words in [
            json!({"booking": link("Prenota")}),
            json!({}),
            json!({"booking": link("Riserva")}),
        ] {
            say(app, item, "it", "Il casale", words).await;
        }
        let bare = json!({"tagline": "Quiet", "history": "Built in 1820", "price": 100});
        edit(app, item, json!({"fields": bare})).await;
        let browser = Browser::administrator(app).await;
        let of = versions(app, item, "it").await;
        assert_eq!(of.len(), 3);

        // Whoever may not change the link may not take it back either.
        limit(app, &house, "booking", false, true).await;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        let (status, _) = translator.go_back(item, of[0].id).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Nor is what a version did not have taken away, and that is not called
        // having these words already.
        let (status, _) = translator.go_back(item, of[1].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let revisions = format!("{}/revisions", screens(item));
        let (_, html) = translator.get(&revisions).await;
        assert!(!html.contains("has these words already"), "{html}");
        assert!(html.contains("stays as it is"), "{html}");
        assert_eq!(versions(app, item, "it").await, of);
        limit(app, &house, "booking", false, false).await;

        for (back, title) in [
            (0, json!({"title": "Prenota"})),
            (1, json!({})),
            (0, json!({"title": "Prenota"})),
        ] {
            let (status, body) = browser.go_back(item, of[back].id).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
            let (_, html) = browser.get(&revisions).await;
            assert!(!html.contains("has these words already"), "{back}: {html}");
            let now = versions(app, item, "it").await;
            assert_eq!(now.last().unwrap().fields["_words"]["booking"], title);
            browser.go_back(item, of[back].id).await;
            assert_eq!(
                versions(app, item, "it").await.len(),
                now.len(),
                "{back}: once"
            );
            let (_, html) = browser.get(&revisions).await;
            assert!(html.contains("has these words already"), "{back}: {html}");
        }
        // With the link, readers have the title.
        edit(app, item, json!({"fields": {"booking": link("Book")}})).await;
        let item = app.state.items().load(item).await.unwrap().unwrap();
        let words = app.state.items().load_translation(item.id, "it").await;
        let mut page = item.clone();
        let definitions: Vec<trovato_sdk::types::FieldDefinition> =
            serde_json::from_value(fields()).unwrap();
        trovato_kernel::content::translation::overlay(
            &mut page,
            &words.unwrap().unwrap(),
            &definitions,
        );
        assert_eq!(page.fields["booking"], link("Prenota"));
    });
}

/// The original's history says nothing of a version that going back to would only
/// draft, and names a language that shows the original's title when that changes.
#[test]
fn the_originals_history_says_only_what_going_back_does() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        say(app, item, "fr", "La ferme", json!({})).await;
        // A copied translation can be without a title.
        sqlx::query("UPDATE item SET title = '' WHERE id = $1")
            .bind(translation(app, item, "fr").await)
            .execute(&app.db)
            .await
            .unwrap();
        edit(app, item, json!({"title": "The mill"})).await;
        let browser = Browser::administrator(app).await;
        let list = format!("/item/{item}/revisions");
        let (_, html) = browser.get(&list).await;
        assert!(html.contains("Also changes French: Title."), "{html}");
        assert_eq!(
            html.matches("Also changes").count(),
            1,
            "Italian has its own"
        );

        // On a moderated type going back to a draft makes a draft.
        let settings = json!({"fields": fields(), "moderation": true});
        let types = app.state.content_types();
        types
            .replace(&house, "House", None, settings)
            .await
            .unwrap();
        let draft = UpdateItem {
            title: Some("A draft".into()),
            ..serde_json::from_value(json!({})).unwrap()
        };
        let items = app.state.items();
        items
            .update_moderated(item, draft, Some("draft"), &admin())
            .await
            .unwrap();
        items.invalidate(item);
        let (_, html) = browser.get(&list).await;
        assert!(html.contains("A draft"), "{html}");
        // With a draft ahead, each of them continues the draft.
        assert!(!html.contains("Also changes"), "{html}");
    });
}

/// What is proposed of going back names the languages it changes, as the list
/// does.
#[test]
fn a_proposed_revert_names_the_languages_it_changes() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        say(app, item, "fr", "La ferme", json!({})).await;
        let first = app.state.items().load(item).await.unwrap().unwrap();
        let first = first.current_revision_id.unwrap();
        edit(
            app,
            item,
            json!({"fields": {
                "tagline": "Silent", "history": "Built in 1820", "price": 120,
                "booking": {"uri": "/book", "title": "Book"}
            }}),
        )
        .await;
        let person = Browser::administrator(app).await.id;
        let input = json!({"id": item, "revision_id": first});
        let said = ask(app, person, "item_revert", input, Mode::Describe).await;
        let said = said.unwrap();
        let summary = said["summary"].as_str().unwrap();
        assert!(
            summary.contains("French: Tagline, Price") && summary.contains("Italian: Price"),
            "{summary}"
        );
        let also = said["details"]["also_changes"].to_string();
        assert!(
            also.contains("French") && also.contains("Italian"),
            "{also}"
        );

        // And of a language, what would stay behind.
        let of = versions(app, item, "it").await;
        let mut now = fields();
        now[0]["settings"] = json!({"translatable": false});
        set_fields(app, &house, now).await;
        say(app, item, "it", "Il vecchio casale", json!({})).await;
        sqlx::query("UPDATE item SET fields = '{}' WHERE id = $1")
            .bind(translation(app, item, "it").await)
            .execute(&app.db)
            .await
            .unwrap();
        let input = json!({"id": item, "language": "it", "revision_id": of[0].id});
        let said = ask(
            app,
            person,
            "item_translation_revert",
            input,
            Mode::Describe,
        )
        .await;
        let said = said.unwrap();
        let summary = said["summary"].as_str().unwrap();
        assert!(
            summary.contains("Italian") && summary.contains("Tagline"),
            "{summary}"
        );
        assert_eq!(said["details"]["left_behind"], json!(["tagline"]));
    });
}

/// Who may read the history of a language but not open its form is not told to
/// save the form.
#[test]
fn nobody_is_told_to_save_a_form_they_cannot_open() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        say(app, item, "it", "Il casale", json!({"tagline": "Quieto"})).await;
        edit(app, item, json!({"title": "The mill"})).await;
        let revisions = format!("{}/revisions", screens(item));
        let edit_any = format!("edit any {house}");
        let editor = Browser::holding(app, &["access content", &edit_any]).await;
        assert_eq!(editor.get(&screens(item)).await.0, StatusCode::FORBIDDEN);
        let (status, html) = editor.get(&revisions).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("The original changed since"), "{html}");
        assert!(!html.contains("save it as it is"), "{html}");
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        let (_, html) = translator.get(&revisions).await;
        assert!(html.contains("save it as it is"), "{html}");
    });
}

/// The form never shows the words of a field its translator may not view, not
/// after an error nor of a removed translation, and a save keeps them.
#[test]
fn the_form_shows_no_words_of_a_limited_field() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        for edit_too in [true, false] {
            let item = casale(app, &house, 1).await;
            let words = json!({
                "tagline": "Quieto", "history": "Segreto",
                "booking": {"uri": "/book", "title": "Riservato"}
            });
            say(app, item, "it", "Il casale", words).await;
            for field in ["history", "booking"] {
                limit(app, &house, field, true, edit_too).await;
            }
            let hides = |page: &str, case: &str| {
                for hidden in [
                    "Segreto",
                    "Riservato",
                    "The past",
                    "Booking",
                    "Built in 1820",
                ] {
                    assert!(
                        !page.contains(hidden),
                        "{case}, {edit_too}: {hidden}: {page}"
                    );
                }
            };
            let kept = versions(app, item, "it").await[0].clone();
            hides(&translator.get(&screens(item)).await.1, "the form");
            let (status, page) = translator
                .save(item, &[("title", ""), ("tagline", "Muto")])
                .await;
            assert_ne!(status, StatusCode::SEE_OTHER);
            hides(&page, "after an error");

            let of = [("title", "Il casale"), ("tagline", "Muto")];
            let (status, page) = translator.save(item, &of).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{page}");
            let now = versions(app, item, "it").await.pop().unwrap();
            assert_eq!(now.fields["tagline"], "Muto");
            for name in ["history", "_words"] {
                assert_eq!(
                    now.fields[name], kept.fields[name],
                    "{edit_too}: {name} is kept"
                );
            }

            let items = app.state.items();
            items
                .withdraw_translation(item, "it", &admin())
                .await
                .unwrap();
            hides(&translator.get(&screens(item)).await.1, "a removed one");
            let (status, page) = translator.save(item, &of).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{page}");
            let now = versions(app, item, "it").await.pop().unwrap();
            assert_eq!(
                (now.status, &now.fields["history"]),
                (1, &kept.fields["history"])
            );
            for field in ["history", "booking"] {
                limit(app, &house, field, false, false).await;
            }
        }
    });
}

/// A link that has no title in the original has no box in the form, and the title
/// a language has of it is kept by a save.
#[test]
fn a_save_keeps_a_link_title_the_form_does_not_ask_for() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house, 1).await;
        let booking = json!({"booking": {"uri": "/book", "title": "Prenota"}});
        say(app, item, "it", "Il casale", booking).await;
        let untitled = json!({"tagline": "Quiet", "booking": {"uri": "/book"}});
        edit(app, item, json!({"fields": untitled})).await;
        let browser = Browser::administrator(app).await;
        let (_, form) = browser.get(&screens(item)).await;
        assert!(!form.contains("booking_title"), "{form}");
        browser
            .save(item, &[("title", "Il casale"), ("tagline", "Quieto")])
            .await;
        let now = versions(app, item, "it").await.pop().unwrap();
        assert_eq!(now.fields["tagline"], "Quieto");
        assert_eq!(now.fields["_words"]["booking"]["title"], "Prenota");
    });
}
