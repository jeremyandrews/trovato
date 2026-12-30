// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What happens to a translation's words now that they are an item (BG167,
//! `docs/design/translations-as-items.md`, T3): a save keeps those before it,
//! Remove keeps them and a save brings them back, deleting the item takes them,
//! erasing the translator does not; a value that is the same in every language
//! is the item's own; and nobody meets a translation as an item of its own.
//!
//! Each test makes a type and items of its own. `translation_write_test.rs`
//! has the screens' permissions, `translation_move_test.rs` the upgrade.
//!
//! Requires Postgres and Redis.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// An edit of what `changes` names.
fn edit(changes: Value) -> UpdateItem {
    serde_json::from_value(changes).unwrap()
}

/// A type with a field of each sort, and its items, gone when the test ends.
async fn house(app: &'static TestApp) -> String {
    common::ensure_translation_table(app);
    app.ensure_plugin_enabled("trovato_content_translation")
        .await;
    for (id, label) in [("it", "Italian"), ("fr", "French")] {
        sqlx::query("INSERT INTO language (id, label) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(label)
            .execute(&app.db)
            .await
            .unwrap();
    }
    app.state.reload_languages().await.unwrap();
    let name = format!("house_{}", &Uuid::now_v7().simple().to_string()[18..]);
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
    app.state
        .content_types()
        .replace(
            &name,
            "House",
            None,
            json!({"fields": [
                {"field_name": "tagline", "label": "Tagline", "field_type": {"Text": {"max_length": null}}},
                {"field_name": "price", "label": "Price", "field_type": "Integer"},
                {"field_name": "colour", "label": "Colour", "field_type": "Integer",
                 "settings": {"translatable": true}},
                {"field_name": "booking", "label": "Booking", "field_type": "Link"},
                {"field_name": "map", "label": "Map", "field_type": "Link",
                 "settings": {"translatable": true}}
            ]}),
        )
        .await
        .expect("make the type");
    name
}

/// A published house in English.
async fn casale(app: &TestApp, item_type: &str) -> Uuid {
    let input = CreateItem {
        item_type: item_type.to_string(),
        title: "The farmhouse".to_string(),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(json!({
            "tagline": "Quiet", "price": 100, "colour": 1,
            "booking": {"uri": "/book", "title": "Book"}
        })),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    app.state.items().create(input, &admin()).await.unwrap().id
}

/// The rows a translation of `item` in `language` is: its id and status, and
/// the title, tagline and status of each version, oldest first.
type Kept = (Vec<(Uuid, i16)>, Vec<(String, Option<String>, i16)>);

async fn kept(app: &TestApp, item: Uuid, language: &str) -> Kept {
    let items = sqlx::query_as(
        "SELECT id, status FROM item WHERE kind = 8 AND host_id = $1 AND language = $2",
    )
    .bind(item)
    .bind(language)
    .fetch_all(&app.db)
    .await
    .unwrap();
    let versions = sqlx::query_as(
        "SELECT r.title, r.fields ->> 'tagline', r.status FROM item_revision r \
         JOIN item i ON i.id = r.item_id \
         WHERE i.kind = 8 AND i.host_id = $1 AND i.language = $2 ORDER BY r.created, r.id",
    )
    .bind(item)
    .bind(language)
    .fetch_all(&app.db)
    .await
    .unwrap();
    (items, versions)
}

fn version(title: &str, tagline: &str, status: i16) -> (String, Option<String>, i16) {
    (title.to_string(), Some(tagline.to_string()), status)
}

struct Browser {
    app: &'static TestApp,
    cookies: String,
    ip: String,
}

impl Browser {
    async fn administrator(app: &'static TestApp) -> Self {
        let name = format!("words_{}", Uuid::now_v7().simple());
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let owned = name.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&owned)
                .execute(&app.db)
                .await;
        });
        Self {
            app,
            cookies,
            ip: test_ip_for(&name),
        }
    }

    fn visitor(app: &'static TestApp) -> Self {
        Self {
            app,
            cookies: String::new(),
            ip: test_ip_for(&Uuid::now_v7().to_string()),
        }
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, String, String) {
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|l| l.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            location,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn get(&self, path: &str) -> (StatusCode, String, String) {
        let request = Request::get(path).header("x-forwarded-for", &self.ip);
        self.send(request.body(Body::empty()).unwrap()).await
    }

    /// Post the form `id` of the page at `path` with `values` beside its own
    /// hidden fields, to `to`.
    async fn submit(
        &self,
        (path, id): (&str, &str),
        to: &str,
        values: &[(&str, &str)],
    ) -> (StatusCode, String, String) {
        let (status, _, html) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let mut body = common::form_fields(&html, id);
        if let Some(form) = common::form_in(&html, id)
            && let Some(shown) = common::input_value_in(form, "_source_revision")
        {
            body.push_str(&format!("&_source_revision={shown}"));
        }
        for (name, value) in values {
            body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
        }
        let request = Request::post(to)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &self.ip)
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }
}

const TRANSLATE: &str = "content_translation_form";

/// Each save of the translate screen is a version, and the words before it stay.
#[test]
fn a_second_save_keeps_the_first_words() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let browser = Browser::administrator(app).await;
        let path = format!("/admin/content/{item}/translate/it");
        for (title, tagline) in [("Il casale", "Quieto"), ("Il vecchio casale", "Silenzioso")] {
            let values = [("title", title), ("tagline", tagline)];
            let (status, _, body) = browser.submit((&path, TRANSLATE), &path, &values).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        }
        // The same words again are no version.
        let values = [("title", "Il vecchio casale"), ("tagline", "Silenzioso")];
        browser.submit((&path, TRANSLATE), &path, &values).await;

        let (items, versions) = kept(app, item, "it").await;
        assert_eq!(items.len(), 1);
        assert_eq!(
            versions,
            [
                version("Il casale", "Quieto", 1),
                version("Il vecchio casale", "Silenzioso", 1)
            ]
        );
    });
}

/// A version records the version of the original that was on the translator's
/// screen, also when the original was saved while they wrote.
#[test]
fn a_version_records_what_it_was_translated_from() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let browser = Browser::administrator(app).await;
        let path = format!("/admin/content/{item}/translate/it");
        let shown = app.state.items().load(item).await.unwrap().unwrap();
        let (_, _, html) = browser.get(&path).await;
        let input = edit(json!({"title": "The old farmhouse"}));
        let changed = app.state.items().update(item, input, &admin()).await;
        let changed = changed.unwrap().unwrap();
        assert_ne!(changed.current_revision_id, shown.current_revision_id);

        let form = common::form_in(&html, TRANSLATE).expect("the form");
        let source = common::input_value_in(form, "_source_revision").expect("the version shown");
        let body = format!(
            "{}&title=Il+casale&_source_revision={source}",
            common::form_fields(&html, TRANSLATE)
        );
        let request = Request::post(&path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &browser.ip)
            .body(Body::from(body))
            .unwrap();
        assert_eq!(browser.send(request).await.0, StatusCode::SEE_OTHER);
        // A writer that says nothing translated what is there now.
        let service = app.state.items();
        service
            .translate(item, "fr", "La ferme", &json!({}), &admin())
            .await
            .unwrap();
        let sources: Vec<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT i.language::text, r.source_revision_id FROM item i \
             JOIN item_revision r ON r.id = i.current_revision_id \
             WHERE i.kind = 8 AND i.host_id = $1 ORDER BY i.language",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(
            sources,
            [
                ("fr".to_string(), changed.current_revision_id),
                ("it".to_string(), shown.current_revision_id)
            ]
        );
    });
}

/// People who start one language at the same moment write versions of one
/// translation, and every text is kept.
#[test]
fn first_saves_at_once_are_versions_of_one_translation() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        // Held, so that every save has started before one of them goes on.
        let mut hold = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
            .bind(item)
            .execute(&mut *hold)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *hold)
            .await
            .unwrap();
        let mut saves = tokio::task::JoinSet::new();
        for n in 0..5 {
            let items = app.state.items().clone();
            saves.spawn(async move {
                let words = json!({"tagline": format!("Parole {n}")});
                items
                    .translate(item, "it", &format!("Casale {n}"), &words, &admin())
                    .await
                    .map(|_| ())
            });
        }
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                           WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))";
            while !sqlx::query_scalar::<_, bool>(waiting)
                .bind(holder)
                .fetch_one(&app.db)
                .await
                .unwrap()
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a save waits for the item");
        hold.rollback().await.unwrap();
        while let Some(saved) = saves.join_next().await {
            saved.unwrap().expect("every save is taken");
        }
        let (items, mut versions) = kept(app, item, "it").await;
        assert_eq!(items.len(), 1, "one translation");
        versions.sort();
        let all: Vec<_> = (0..5)
            .map(|n| version(&format!("Casale {n}"), &format!("Parole {n}"), 1))
            .collect();
        assert_eq!(versions, all, "with every text");
    });
}

/// The fields the translation of `item` into `language` stores.
async fn stored_words(app: &TestApp, item: Uuid, language: &str) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE kind = 8 AND host_id = $1 AND language = $2")
        .bind(item)
        .bind(language)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Remove takes the language off the site and keeps its words: readers get the
/// original, the form shows the words, and saving them brings them back, with
/// the values the form has no box for.
#[test]
fn a_removed_translation_keeps_its_words_and_comes_back() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let browser = Browser::administrator(app).await;
        let visitor = Browser::visitor(app);
        let path = format!("/admin/content/{item}/translate/it");
        let page = format!("/it/item/{item}");
        let values = [
            ("title", "Il casale"),
            ("tagline", "Quieto"),
            ("map_title", "Mappa"),
        ];
        // A number and an address of its own, which the form does not ask for.
        let own = json!({"colour": 2, "tagline": "Quieto",
                         "map": {"uri": "/mappa", "title": "Mappa"}});
        app.state
            .items()
            .translate(item, "it", "Il casale", &own, &admin())
            .await
            .unwrap();
        assert!(visitor.get(&page).await.2.contains("Il casale"));

        let delete = (path.as_str(), "content_translation_delete_form");
        let (status, to, _) = browser.submit(delete, &format!("{path}/delete"), &[]).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let (_, _, told) = browser.get(&to).await;
        assert!(told.contains("Its words are kept"), "{told}");
        assert!(told.contains("Removed, words kept"), "{told}");
        let shown = visitor.get(&page).await.2;
        assert!(shown.contains("The farmhouse") && !shown.contains("Il casale"));
        assert!(
            app.state
                .items()
                .list_translations(item)
                .await
                .unwrap()
                .is_empty()
        );
        let (_, versions) = kept(app, item, "it").await;
        assert_eq!(
            versions,
            [
                version("Il casale", "Quieto", 1),
                version("Il casale", "Quieto", 0)
            ]
        );

        let (_, _, form) = browser.get(&path).await;
        assert!(form.contains(r#"value="Il casale""#), "{form}");
        assert!(form.contains("was removed from the site"), "{form}");
        browser.submit((&path, TRANSLATE), &path, &values).await;
        assert!(visitor.get(&page).await.2.contains("Il casale"));
        assert_eq!(
            kept(app, item, "it").await.0.len(),
            1,
            "the same translation"
        );
        assert_eq!(stored_words(app, item, "it").await, own);
    });
}

/// A form saved as it was opened saves what was there: a link that says it has
/// no title in this language, one with its own address and no title, one
/// nobody translated, and a text that is empty here. Emptying the box of a
/// title takes the title away, and leaves the address.
#[test]
fn an_untouched_form_saves_what_was_there() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let browser = Browser::administrator(app).await;
        let visitor = Browser::visitor(app);
        let untitled = json!({"tagline": "", "map": {"uri": "/mappa"},
                              "_words": {"booking": {"title": ""}}});
        for (words, booking) in [(untitled, false), (json!({}), true)] {
            let item = casale(app, &house).await;
            app.state
                .items()
                .translate(item, "it", "Il casale", &words, &admin())
                .await
                .unwrap();
            assert_eq!(stored_words(app, item, "it").await, words);
            let path = format!("/admin/content/{item}/translate/it");
            let untouched = [
                ("title", "Il casale"),
                ("tagline", ""),
                ("booking_title", ""),
                ("map_title", ""),
            ];
            let (status, _, body) = browser.submit((&path, TRANSLATE), &path, &untouched).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
            assert_eq!(stored_words(app, item, "it").await, words);
            let shown = visitor.get(&format!("/it/item/{item}")).await.2;
            assert_eq!(shown.contains(">Book<"), booking, "{shown}");
        }

        let item = casale(app, &house).await;
        let path = format!("/admin/content/{item}/translate/it");
        let titled = json!({"map": {"uri": "/mappa", "title": "Mappa"},
                            "booking": {"uri": "/book", "title": "Prenota"}});
        app.state
            .items()
            .translate(item, "it", "Il casale", &titled, &admin())
            .await
            .unwrap();
        let emptied = [
            ("title", "Il casale"),
            ("booking_title", ""),
            ("map_title", ""),
        ];
        browser.submit((&path, TRANSLATE), &path, &emptied).await;
        assert_eq!(
            stored_words(app, item, "it").await,
            json!({"map": {"uri": "/mappa"}})
        );
    });
}

/// Give the type `house` the setting of its field `map`: every language has an
/// address of its own, or one address and a title in each.
async fn translate_the_map(app: &TestApp, house: &str, whole: bool) {
    let mut fields = app.state.content_types().get(house).unwrap().fields;
    let map = fields.iter_mut().find(|f| f.field_name == "map").unwrap();
    map.settings = if whole {
        json!({"translatable": true})
    } else {
        json!({})
    };
    app.state
        .content_types()
        .replace(house, "House", None, json!({ "fields": fields }))
        .await
        .expect("change the type");
}

/// The map of `item` in Italian: what the page, a listing's whole fields, a
/// listing's columns and a plugin each say, which is one thing.
async fn the_map(app: &TestApp, house: &str, item: Uuid) -> Value {
    let items = app.state.items();
    let definitions = app.state.content_types().get(house).unwrap().fields;
    let mut shown = items.load(item).await.unwrap().unwrap();
    let words = items.load_translation(item, "it").await.unwrap().unwrap();
    trovato_kernel::content::translation::overlay(&mut shown, &words, &definitions);
    let shown = shown.fields["map"].clone();

    let context = trovato_kernel::gather::QueryContext {
        viewer: Some(admin()),
        language: Some("it".to_string()),
        ..Default::default()
    };
    let columns = json!([{"field_name": "fields.map.uri", "label": "address"},
                         {"field_name": "fields.map.title", "label": "title"}]);
    // A listing of the type, and one of every type.
    for (item_type, fields) in [
        (json!(house), json!([])),
        (Value::Null, json!([])),
        (json!(house), columns.clone()),
        (Value::Null, columns),
    ] {
        let projected = fields != json!([]);
        let definition = serde_json::from_value(json!({
            "base_table": "item", "item_type": item_type, "stage_aware": true, "fields": fields,
            "filters": [{"field": "id", "operator": "equals", "value": item.to_string()}]
        }))
        .unwrap();
        let rows = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &serde_json::from_value(json!({})).unwrap(),
                1,
                Default::default(),
                LIVE_STAGE_ID,
                &context,
            )
            .await
            .unwrap();
        assert_eq!(rows.items.len(), 1);
        let row = &rows.items[0];
        if projected {
            assert_eq!(row["address"], shown["uri"], "{shown}: {row}");
            assert_eq!(row["title"], shown["title"], "{shown}: {row}");
        } else {
            assert_eq!(row["fields"]["map"], shown, "a listing and the page");
        }
    }

    let given = items
        .translations_for_view(&[item], &admin())
        .await
        .unwrap();
    let given = &given[0].fields["map"];
    if given.is_object() {
        let title = shown["title"].as_str().unwrap_or_default();
        let given_title = given["title"].as_str().unwrap_or_default();
        assert_eq!(given_title, title, "a plugin and the page");
        assert_eq!(given["uri"], shown["uri"]);
    }
    shown
}

/// A link translated with its address, whose title alone is translated from
/// then on, keeps its title in each language wherever it was stored: on the
/// page, in a listing, in the form and for a plugin, and through a save. The
/// address goes, which the question about the setting names, and comes back
/// with the setting beside the newest title.
#[test]
fn a_link_keeps_its_title_when_only_that_is_translated() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let browser = Browser::administrator(app).await;
        let mut made = Vec::new();
        for (map, title) in [
            (json!({"uri": "/map", "title": "Mappa"}), Some("Mappa")),
            (json!({"uri": "/mappa", "title": "Pianta"}), Some("Pianta")),
            // No title in this language.
            (json!({"uri": "/mappa"}), None),
        ] {
            let item = casale(app, &house).await;
            let input = edit(json!({"fields": {"tagline": "Quiet",
                                               "map": {"uri": "/map", "title": "Map"}}}));
            app.state
                .items()
                .update(item, input, &admin())
                .await
                .unwrap();
            app.state
                .items()
                .translate(item, "it", "Il casale", &json!({ "map": map }), &admin())
                .await
                .unwrap();
            assert_eq!(the_map(app, &house, item).await, map);
            made.push((item, map, title));
        }

        translate_the_map(app, &house, true).await;
        let path = format!("/admin/structure/types/{house}/fields/map/edit");
        let form = (path.as_str(), "field_edit_form");
        let title_only = [("label", "Map"), ("translated", "title")];
        let (status, _, asked) = browser.submit(form, &path, &title_only).await;
        assert_eq!(status, StatusCode::OK);
        for (item, map, _) in &made {
            let named = asked.contains(&format!("/admin/content/{item}/translate/it"));
            assert_eq!(named, map["uri"] == "/mappa", "{map}: {asked}");
        }

        translate_the_map(app, &house, false).await;
        for (item, map, title) in &made {
            let item = *item;
            let link = match title {
                Some(title) => json!({"uri": "/map", "title": title}),
                None => json!({"uri": "/map"}),
            };
            assert_eq!(the_map(app, &house, item).await, link);
            let path = format!("/admin/content/{item}/translate/it");
            let shown = browser.get(&path).await.2;
            let form = common::form_in(&shown, TRANSLATE).unwrap();
            let in_box = common::input_value_in(form, "map_title").unwrap_or_default();
            assert_eq!(in_box, title.unwrap_or_default());

            // A save of the form as it is, and then of another title.
            let words = [("title", "Il casale"), ("map_title", in_box.as_str())];
            browser.submit((&path, TRANSLATE), &path, &words).await;
            assert_eq!(the_map(app, &house, item).await, link);
            let words = [("title", "Il casale"), ("map_title", "Carta")];
            browser.submit((&path, TRANSLATE), &path, &words).await;
            let carta = json!({"uri": "/map", "title": "Carta"});
            assert_eq!(the_map(app, &house, item).await, carta);
            // Emptied, it is not translated, and the old title does not
            // show in its place.
            let words = [("title", "Il casale"), ("map_title", "")];
            browser.submit((&path, TRANSLATE), &path, &words).await;
            let original = json!({"uri": "/map", "title": "Map"});
            assert_eq!(the_map(app, &house, item).await, original);

            let words = [("title", "Il casale"), ("map_title", "Carta")];
            browser.submit((&path, TRANSLATE), &path, &words).await;
            translate_the_map(app, &house, true).await;
            assert_eq!(
                the_map(app, &house, item).await,
                json!({"uri": map["uri"], "title": "Carta"})
            );
            translate_the_map(app, &house, false).await;
        }
    });
}

/// The title of a link is on no screen while the original has no link. A save of
/// the form then, and a plugin that sends back what it was given, keep it: with
/// the link back, the title is.
#[test]
fn a_links_title_outlives_a_time_without_the_link() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let browser = Browser::administrator(app).await;
        let items = app.state.items();
        for by_form in [true, false] {
            let item = casale(app, &house).await;
            let sent =
                json!({"tagline": "Quieto", "booking": {"uri": "/book", "title": "Prenota"}});
            items
                .translate(item, "it", "Il casale", &sent, &admin())
                .await
                .unwrap();
            let original = |booking: Value| {
                let mut fields = json!({"tagline": "Quiet", "price": 100, "colour": 1});
                if !booking.is_null() {
                    fields["booking"] = booking;
                }
                edit(json!({ "fields": fields }))
            };
            items
                .update(item, original(Value::Null), &admin())
                .await
                .unwrap();
            if by_form {
                let path = format!("/admin/content/{item}/translate/it");
                let words = [("title", "Il casale bello"), ("tagline", "Quieto")];
                let (status, _, body) = browser.submit((&path, TRANSLATE), &path, &words).await;
                assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
            } else {
                let given = items
                    .translations_for_view(&[item], &admin())
                    .await
                    .unwrap();
                let fields = &given[0].fields;
                assert!(fields.get("booking").is_none(), "{fields}");
                items
                    .save_translation(item, "it", "Il casale bello", fields, &admin())
                    .await
                    .unwrap();
            }
            let link = json!({"uri": "/book", "title": "Book"});
            items.update(item, original(link), &admin()).await.unwrap();
            let shown = Browser::visitor(app)
                .get(&format!("/it/item/{item}"))
                .await
                .2;
            assert!(shown.contains("Il casale bello"), "{shown}");
            assert!(shown.contains(">Prenota<"), "by form: {by_form}: {shown}");
        }
    });
}

/// The same for a link that a translation holds whole from when all of it was
/// translated, with a newer title beside it and without: a save while the
/// original has no link keeps the title that was shown. Emptied when the link
/// is back, the title is not translated any more.
#[test]
fn a_held_links_title_outlives_a_time_without_the_link() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let browser = Browser::administrator(app).await;
        let items = app.state.items();
        let original = |map: Value| {
            let mut fields = json!({"tagline": "Quiet"});
            if !map.is_null() {
                fields["map"] = map;
            }
            edit(json!({ "fields": fields }))
        };
        let link = json!({"uri": "/map", "title": "Map"});
        for (by_form, newer) in [(true, false), (true, true), (false, false), (false, true)] {
            let case = format!("by form: {by_form}, a newer title: {newer}");
            translate_the_map(app, &house, true).await;
            let item = casale(app, &house).await;
            items
                .update(item, original(link.clone()), &admin())
                .await
                .unwrap();
            let sent = json!({"map": {"uri": "/mappa", "title": "Mappa"}});
            items
                .translate(item, "it", "Il casale", &sent, &admin())
                .await
                .unwrap();
            translate_the_map(app, &house, false).await;
            let path = format!("/admin/content/{item}/translate/it");
            if newer {
                let words = [("title", "Il casale"), ("map_title", "Carta")];
                browser.submit((&path, TRANSLATE), &path, &words).await;
            }

            items
                .update(item, original(Value::Null), &admin())
                .await
                .unwrap();
            // Twice: what the first save stored is what the second one reads.
            for title in ["Il casale bello", "Il casale grande"] {
                if by_form {
                    let words = [("title", title)];
                    let (status, _, body) = browser.submit((&path, TRANSLATE), &path, &words).await;
                    assert_eq!(status, StatusCode::SEE_OTHER, "{case}: {body}");
                } else {
                    let given = items
                        .translations_for_view(&[item], &admin())
                        .await
                        .unwrap();
                    items
                        .save_translation(item, "it", title, &given[0].fields, &admin())
                        .await
                        .unwrap();
                }
            }
            items
                .update(item, original(link.clone()), &admin())
                .await
                .unwrap();
            let title = if newer { "Carta" } else { "Mappa" };
            assert_eq!(
                the_map(app, &house, item).await,
                json!({"uri": "/map", "title": title}),
                "{case}"
            );
            let words = [("title", "Il casale"), ("map_title", "")];
            browser.submit((&path, TRANSLATE), &path, &words).await;
            assert_eq!(the_map(app, &house, item).await, link, "{case}: emptied");
        }
    });
}

/// A value that is the same in every language is the item's: a translation does
/// not store it, and a change of it shows in every language at once. A field
/// whose setting says so differs, and a link has its title in each language and
/// one address.
#[test]
fn a_shared_value_is_the_items_in_every_language() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let items = app.state.items();
        let sent = json!({
            "tagline": "Quieto", "price": 90, "colour": 2,
            "booking": {"uri": "/book", "title": "Prenota"}
        });
        items
            .translate(item, "it", "Il casale", &sent, &admin())
            .await
            .unwrap();
        let stored: Value =
            sqlx::query_scalar("SELECT fields FROM item WHERE kind = 8 AND host_id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            stored,
            json!({"tagline": "Quieto", "colour": 2, "_words": {"booking": {"title": "Prenota"}}})
        );

        let input = edit(json!({"fields": {
            "tagline": "Quiet", "price": 120, "colour": 1,
            "booking": {"uri": "/reserve", "title": "Book"}
        }}));
        items.update(item, input, &admin()).await.unwrap();
        let whole = items
            .translations_for_view(&[item], &admin())
            .await
            .unwrap()[0]
            .fields
            .clone();
        assert_eq!(
            whole["booking"],
            json!({"uri": "/reserve", "title": "Prenota"}),
            "a plugin gets the whole link"
        );
        // A page and a listing, each by its own way of putting words over it.
        let shown = Browser::visitor(app)
            .get(&format!("/it/item/{item}"))
            .await
            .2;
        for text in ["Il casale", "</strong> 120</div>", "/reserve", "Prenota"] {
            assert!(shown.contains(text), "{text}: {shown}");
        }
        assert!(!shown.contains("</strong> 90</div>"), "{shown}");
        let definition = serde_json::from_value(json!({
            "base_table": "item", "item_type": house, "stage_aware": true
        }))
        .unwrap();
        let context = trovato_kernel::gather::QueryContext {
            viewer: Some(admin()),
            language: Some("it".to_string()),
            ..Default::default()
        };
        let rows = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &serde_json::from_value(json!({})).unwrap(),
                1,
                Default::default(),
                LIVE_STAGE_ID,
                &context,
            )
            .await
            .unwrap();
        assert_eq!(rows.items.len(), 1, "a translation adds no row");
        assert_eq!(rows.items[0]["title"], "Il casale");
        assert_eq!(
            rows.items[0]["fields"],
            json!({"tagline": "Quieto", "price": 120, "colour": 2,
                   "booking": {"uri": "/reserve", "title": "Prenota"}})
        );
    });
}

/// The address of a translation leads to its original in that language, for who
/// may see it. Anybody else learns nothing, and no door for items opens.
#[test]
fn a_translation_is_not_an_item_of_its_own() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let items = app.state.items();
        items
            .translate(item, "it", "Il casale", &json!({}), &admin())
            .await
            .unwrap();
        let words = kept(app, item, "it").await.0[0].0;
        let visitor = Browser::visitor(app);
        let (status, to, _) = visitor.get(&format!("/item/{words}")).await;
        assert_eq!(status, StatusCode::MOVED_PERMANENTLY);
        assert_eq!(to, format!("/it/item/{item}"));
        for path in [
            format!("/api/item/{words}"),
            format!("/item/{words}/edit"),
            format!("/item/{words}/revisions"),
        ] {
            let (status, _, body) = visitor.get(&path).await;
            assert!(!status.is_success(), "{path}: {status}");
            assert!(!body.contains("Il casale"), "{path}: {body}");
        }

        let input = edit(json!({"title": "Rubato"}));
        assert!(
            items
                .update(words, input, &admin())
                .await
                .unwrap()
                .is_none()
        );
        assert!(!items.delete(words, &admin()).await.unwrap());
        assert!(
            items
                .set_retention(words, Some(1), &admin())
                .await
                .unwrap()
                .is_none()
        );
        assert!(items.clone_item(words, &admin(), true).await.is_err());
        let row = items.load(words).await.unwrap().unwrap();
        assert!(items.set_address(&row, "/rubato").await.is_err());
        assert!(
            items
                .translate(words, "fr", "La ferme", &json!({}), &admin())
                .await
                .is_err(),
            "nor is one translated"
        );
        assert_eq!(kept(app, item, "it").await.1.len(), 1);

        // The original goes out of sight, and its translation with it.
        let input = edit(json!({"status": 0}));
        items.update(item, input, &admin()).await.unwrap();
        let (hidden, to, body) = visitor.get(&format!("/item/{words}")).await;
        let (missing, _, _) = visitor.get(&format!("/item/{}", Uuid::now_v7())).await;
        assert_eq!((hidden, to.as_str()), (missing, ""), "{body}");
        assert!(!body.contains(&item.to_string()), "{body}");
    });
}

/// Deleting an item deletes its words in every language, with their versions.
#[test]
fn deleting_an_item_takes_its_words_in_every_language() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let items = app.state.items();
        for language in ["it", "fr"] {
            items
                .translate(item, language, "Parole", &json!({}), &admin())
                .await
                .unwrap();
        }
        assert!(items.delete(item, &admin()).await.unwrap());
        // By either way of keeping them.
        for left in [
            "SELECT count(*) FROM item_translation WHERE item_id = $1",
            "SELECT count(*) FROM item WHERE host_id = $1",
            "SELECT count(*) FROM item_revision WHERE title = 'Parole' AND item_id NOT IN \
             (SELECT id FROM item) AND $1::uuid IS NOT NULL",
        ] {
            let count: i64 = sqlx::query_scalar(left)
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(count, 0, "{left}");
        }
    });
}

/// Erasing the account of a translator keeps what they translated of other
/// people's items, by nobody, with its versions; what they translated of their
/// own items goes with those.
#[test]
fn erasing_a_translator_keeps_the_translations() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let name = format!("translator_{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let translator: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let me = UserContext::administrator(translator, vec!["administer site".to_string()]);
        let theirs = casale(app, &house).await;
        let own = casale(app, &house).await;
        sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
            .bind(own)
            .bind(translator)
            .execute(&app.db)
            .await
            .unwrap();
        let items = app.state.items();
        for item in [theirs, own] {
            for tagline in ["Quieto", "Silenzioso"] {
                items
                    .translate(item, "it", "Il casale", &json!({"tagline": tagline}), &me)
                    .await
                    .unwrap();
            }
        }
        app.state
            .users()
            .delete(translator, &admin(), app.state.session_registry())
            .await
            .expect("erase the account");
        let (items, versions) = kept(app, theirs, "it").await;
        assert_eq!(items.len(), 1);
        assert_eq!(
            versions,
            [
                version("Il casale", "Quieto", 1),
                version("Il casale", "Silenzioso", 1)
            ]
        );
        let named: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE author_id = $1) \
                  + (SELECT count(*) FROM item_revision WHERE author_id = $1)",
        )
        .bind(translator)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(named, 0, "nothing names the account");
        assert!(
            kept(app, own, "it").await.0.is_empty(),
            "with their own item"
        );
    });
}

/// Making a field the same in every language, while a translation has a value of
/// its own there, asks first and names the translation. The value stays, and is
/// shown again when the field is changed back.
#[test]
fn a_field_that_would_hide_a_translated_value_asks_first() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        app.state
            .items()
            .translate(
                item,
                "it",
                "Il casale",
                &json!({"tagline": "Quieto"}),
                &admin(),
            )
            .await
            .unwrap();
        let browser = Browser::administrator(app).await;
        let visitor = Browser::visitor(app);
        let page = format!("/it/item/{item}");
        let path = format!("/admin/structure/types/{house}/fields/tagline/edit");
        let form = (path.as_str(), "field_edit_form");
        let same = [("label", "Tagline"), ("translated", "same")];
        let (status, _, body) = browser.submit(form, &path, &same).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("1 translation has its own value"), "{body}");
        let link = format!("/admin/content/{item}/translate/it");
        assert!(body.contains(&link) && body.contains("Il casale"), "{body}");
        assert!(
            visitor.get(&page).await.2.contains("Quieto"),
            "nothing changed"
        );

        let confirmed = [&same[..], &[("translated_confirm", "1")]].concat();
        let (status, _, body) = browser.submit(form, &path, &confirmed).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let shown = visitor.get(&page).await.2;
        assert!(
            shown.contains("Quiet<") && !shown.contains("Quieto"),
            "{shown}"
        );

        let each = [("label", "Tagline"), ("translated", "each")];
        let (status, _, body) = browser.submit(form, &path, &each).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert!(
            visitor.get(&page).await.2.contains("Quieto"),
            "it comes back"
        );
    });
}

/// `trovato domain rewrite-links` changes a translation's links as a version of
/// its own, which is still of the version of the item it was translated from.
#[test]
fn moving_the_domain_changes_a_translations_links() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let host = format!("old-{}.example", Uuid::now_v7().simple());
        let text = format!("https://{host}/libro");
        app.state
            .items()
            .translate(item, "it", "Il casale", &json!({"tagline": text}), &admin())
            .await
            .unwrap();
        let from = format!("https://{host}");
        let to = "https://new.example";
        trovato_kernel::services::domain_rewrite::run(&app.db, &from, to, true)
            .await
            .unwrap();
        let new = "https://new.example/libro";
        assert_eq!(
            kept(app, item, "it").await.1,
            [version("Il casale", &text, 1), version("Il casale", new, 1)]
        );
        let sources: Vec<Option<Uuid>> = sqlx::query_scalar(
            "SELECT DISTINCT r.source_revision_id FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.host_id = $1 AND i.kind = 8",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let original = app.state.items().load(item).await.unwrap().unwrap();
        assert_eq!(sources, [original.current_revision_id]);
    });
}

/// An item's retention is its translations': they go with it, and not before.
/// What is kept of the versions of a translation follows the item's window too,
/// and the words readers see are never among those that go.
#[test]
fn a_translation_is_kept_as_long_as_its_item() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app).await;
        let item = casale(app, &house).await;
        let items = app.state.items();
        items.set_retention(item, Some(30), &admin()).await.unwrap();
        items
            .translate(item, "it", "Il casale", &json!({}), &admin())
            .await
            .unwrap();
        // Two versions of long ago, the second of them shown.
        let words = kept(app, item, "it").await.0[0].0;
        for (created, title) in [(1000, "Primo"), (1001, "Secondo")] {
            sqlx::query(
                "WITH v AS (INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                                       created, log, retention_days) \
                            VALUES (gen_random_uuid(), $1, $2, $3, 1, '{}', $4, 'seed', 30) RETURNING id) \
                 UPDATE item SET title = $3, current_revision_id = v.id FROM v WHERE item.id = $1",
            )
            .bind(words)
            .bind(Uuid::nil())
            .bind(title)
            .bind(created)
            .execute(&app.db)
            .await
            .unwrap();
        }
        items
            .enforce_retention(chrono::Utc::now().timestamp())
            .await
            .unwrap();
        let titles: Vec<String> = kept(app, item, "it")
            .await
            .1
            .into_iter()
            .map(|v| v.0)
            .collect();
        assert_eq!(
            titles,
            ["Secondo", "Il casale"],
            "the words that are shown stay"
        );
        sqlx::query("UPDATE item SET created = 1000 WHERE id = $1")
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();
        items
            .enforce_retention(chrono::Utc::now().timestamp())
            .await
            .unwrap();
        assert!(items.load(item).await.unwrap().is_none(), "the item is due");
        assert!(kept(app, item, "it").await.0.is_empty());
    });
}

/// Uninstalling the translation plugin takes its screens. The words, and the
/// name plugins read them by, are the kernel's.
#[test]
fn uninstalling_the_plugin_keeps_the_words() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_file_copy("words_uninstall").await;
        let url = db.url();
        let app = TestApp::with_config(|config| {
            config.database_url = url;
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        })
        .await;
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        common::ensure_translation_table(&app);
        let item: Uuid = sqlx::query_scalar(
            "INSERT INTO item (type, title, author_id, status, created, changed, fields, language, id) \
             SELECT type, 'Farmhouse', $1, 1, 1, 1, '{}', 'en', gen_random_uuid() \
             FROM item_type WHERE kind = 'content' LIMIT 1 RETURNING id",
        )
        .bind(Uuid::nil())
        .fetch_one(&app.db)
        .await
        .unwrap();
        common::translate(&app.db, item, "it", "Casale", json!({"tagline": "Quieto"})).await;
        let plugin = "trovato_content_translation";
        trovato_kernel::plugin::lifecycle::disable(&app.state, plugin)
            .await
            .expect("disable it");
        trovato_kernel::plugin::lifecycle::uninstall(&app.state, plugin)
            .await
            .expect("uninstall it");
        let read: Vec<(String, Value)> =
            sqlx::query_as("SELECT title, fields FROM item_translation WHERE item_id = $1")
                .bind(item)
                .fetch_all(&app.db)
                .await
                .expect("the name is still read");
        assert_eq!(read, [("Casale".to_string(), json!({"tagline": "Quieto"}))]);
        db.drop_at_exit();
    });
}
