// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Drafts and review of translations (BG167,
//! `docs/design/translations-as-items.md`, T5): readers keep the published
//! words of a language while a draft of it waits, a moderated type's
//! translations go through the type's own workflow, each language by itself,
//! and no writer makes a draft public or loses its words.
//!
//! Each test makes a type and items of its own, and drives the real router.
//!
//! Requires Postgres and Redis.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::config_storage::{
    ConfigEntity, ConfigItemTranslation, ConfigStorage, DirectConfigStorage,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// What somebody who writes drafts and may not publish holds.
const TRANSLATOR: [&str; 3] = [
    "access content",
    "translate content",
    "use editorial transition create_new_draft",
];

/// What somebody who reviews and publishes holds.
const EDITOR: [&str; 9] = [
    "access content",
    "access administration pages",
    "translate content",
    "edit any content",
    "view any content",
    "use editorial transition create_new_draft",
    "use editorial transition publish",
    "use editorial transition archive",
    "use editorial transition archived_published",
];

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[18..].to_string()
}

/// The settings of the type of a [`house`].
fn settings(moderated: bool) -> Value {
    json!({"moderation": moderated, "fields": [
        {"field_name": "tagline", "label": "Tagline", "field_type": {"Text": {"max_length": null}}},
        {"field_name": "price", "label": "Price", "field_type": "Integer"}
    ]})
}

/// A type, moderated or not, and its items, gone when the test ends, on a site
/// with Italian and French.
async fn house(app: &'static TestApp, moderated: bool) -> String {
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
    app.state
        .content_types()
        .replace(&name, "House", None, settings(moderated))
        .await
        .expect("save the type");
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
        fields: Some(json!({"tagline": "Quiet", "price": 100})),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    app.state.items().create(input, &admin()).await.unwrap().id
}

/// Put published words of `item` in `language` on the site, as the rows that
/// were there before the upgrade are: by the database, with no state.
async fn published(app: &TestApp, item: Uuid, language: &str, title: &str, tagline: &str) {
    common::translate(&app.db, item, language, title, json!({"tagline": tagline})).await;
}

/// A version of a translation.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct Version {
    id: Uuid,
    title: String,
    fields: Value,
    status: i16,
    state: Option<String>,
    source: Option<Uuid>,
    current: bool,
}

/// The versions of `item` in `language`, oldest first.
async fn versions(app: &TestApp, item: Uuid, language: &str) -> Vec<Version> {
    sqlx::query_as(
        "SELECT r.id, r.title, r.fields, r.status, r.moderation_state AS state, \
                r.source_revision_id AS source, r.id = i.current_revision_id AS current \
         FROM item_revision r JOIN item i ON i.id = r.item_id \
         WHERE i.kind = 8 AND i.host_id = $1 AND i.language = $2 ORDER BY r.created, r.id",
    )
    .bind(item)
    .bind(language)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// The title and the state of each of `versions`.
fn states(versions: &[Version]) -> Vec<(&str, Option<&str>)> {
    versions
        .iter()
        .map(|v| (v.title.as_str(), v.state.as_deref()))
        .collect()
}

/// The title readers are shown of `item` in `language`.
async fn shown(app: &TestApp, item: Uuid, language: &str) -> Option<String> {
    sqlx::query_scalar("SELECT title FROM item_translation WHERE item_id = $1 AND language = $2")
        .bind(item)
        .bind(language)
        .fetch_optional(&app.db)
        .await
        .unwrap()
}

/// What a visitor reads at `path`.
async fn visit(app: &TestApp, path: &str) -> String {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = app.request(request).await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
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
    async fn holding(app: &'static TestApp, permissions: &[&str]) -> Self {
        let (id, cookies) = common::user_holding(app, "review", permissions).await;
        Self {
            app,
            id,
            cookies,
            ip: test_ip_for(&id.to_string()),
        }
    }

    /// This account as a service is given it.
    fn as_user(&self, permissions: &[&str]) -> UserContext {
        let permissions = permissions.iter().map(|p| (*p).to_string()).collect();
        UserContext::authenticated(self.id, permissions)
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

    async fn page(&self, path: &str) -> String {
        let (status, html) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {html}");
        html
    }

    async fn post(&self, path: &str, body: String) -> (StatusCode, String) {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &self.ip)
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }

    /// What the form `id` on `html` sends by itself: its token and its hidden
    /// fields.
    fn form(html: &str, id: &str) -> String {
        let mut body = common::form_fields(html, id);
        let form = common::form_in(html, id).unwrap();
        for name in ["_source_revision", "_version", "_published_box"] {
            if let Some(value) = common::input_value_in(form, name) {
                body.push_str(&format!("&{name}={}", urlencoding::encode(&value)));
            }
        }
        body
    }

    /// Send the Italian form `html` shows, with `values`.
    async fn send_form(
        &self,
        item: Uuid,
        html: &str,
        values: &[(&str, &str)],
    ) -> (StatusCode, String) {
        let mut body = Self::form(html, "content_translation_form");
        for (name, value) in values {
            body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
        }
        self.post(&screens(item), body).await
    }

    /// Open the Italian form of `item` and save it with `values`.
    async fn save(&self, item: Uuid, values: &[(&str, &str)]) -> (StatusCode, String) {
        let html = self.page(&screens(item)).await;
        self.send_form(item, &html, values).await
    }

    /// Save the Italian of `item` in `state`.
    async fn saved(&self, item: Uuid, title: &str, tagline: &str, state: &str) {
        let values = [
            ("title", title),
            ("tagline", tagline),
            ("_moderation_state", state),
        ];
        let (status, body) = self.save(item, &values).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{title}: {body}");
    }

    /// Go back to `version` of `item` in Italian, from its list.
    async fn go_back(&self, item: Uuid, version: Uuid) -> (StatusCode, String) {
        let html = self.page(&format!("{}/revisions", screens(item))).await;
        let body = Self::form(&html, "revision_revert_form");
        self.post(&format!("{}/revert/{version}", screens(item)), body)
            .await
    }
}

/// The states the form offers, as its select names them.
fn offered(html: &str) -> Vec<String> {
    let Some(at) = html.find(r#"name="_moderation_state""#) else {
        return Vec::new();
    };
    let select = &html[at..at + html[at..].find("</select>").unwrap()];
    select
        .split("<option value=\"")
        .skip(1)
        .map(|o| o[..o.find('"').unwrap()].to_string())
        .collect()
}

/// Whether the published box is on the form, and whether it is ticked.
fn box_ticked(html: &str) -> Option<bool> {
    let form = common::form_in(html, "content_translation_form")?;
    let at = form.find(r#"name="_published""#)?;
    let start = form[..at].rfind('<')?;
    let end = at + form[at..].find('>')?;
    Some(form[start..end].contains("checked"))
}

/// A translator who may not publish writes a language readers have not got: it
/// is a draft, and no reader, listing or plugin is told that there is one.
#[test]
fn a_translators_first_draft_is_not_public() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        let translator = Browser::holding(app, &TRANSLATOR).await;
        assert_eq!(offered(&translator.page(&screens(item)).await), ["draft"]);
        translator.saved(item, "Il casale", "Quieto", "draft").await;

        let made = versions(app, item, "it").await;
        assert_eq!(states(&made), [("Il casale", Some("draft"))]);
        assert_eq!(made[0].status, 0);
        assert_eq!(shown(app, item, "it").await, None);
        let items = app.state.items();
        assert_eq!(items.list_translations(item).await.unwrap(), []);
        assert_eq!(
            items.translated_languages(item).await.unwrap(),
            Vec::<String>::new()
        );
        assert!(
            items
                .translations_for_view(&[item], &admin())
                .await
                .unwrap()
                .is_empty()
        );
        for path in [format!("/item/{item}"), format!("/it/item/{item}")] {
            let html = visit(app, &path).await;
            assert!(html.contains("The farmhouse"), "{path}");
            for hidden in ["Il casale", "Quieto", "hreflang=\"it\""] {
                assert!(!html.contains(hidden), "{path} shows {hidden}");
            }
        }
        // The list of languages says that it is a draft, not that it is there.
        let list = translator
            .page(&format!("/admin/content/{item}/translate"))
            .await;
        assert!(list.contains("Draft, not on the site"), "{list}");

        // Whoever may publish does, from the same form.
        let editor = Browser::holding(app, &EDITOR).await;
        let form = editor.page(&screens(item)).await;
        assert!(form.contains("Il casale"), "the draft is on the form");
        assert_eq!(offered(&form), ["draft", "published"]);
        editor.saved(item, "Il casale", "Quieto", "published").await;
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let html = visit(app, &format!("/it/item/{item}")).await;
        assert!(html.contains("Il casale"), "{html}");
    });
}

/// With words on the site a draft is a version beside them: readers keep the
/// published ones, a save while it waits continues it, and publishing puts it
/// in their place.
#[test]
fn published_words_stay_up_while_a_draft_waits() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        published(app, item, "fr", "La ferme", "Calme").await;
        let french = versions(app, item, "fr").await;

        let translator = Browser::holding(app, &TRANSLATOR).await;
        translator
            .saved(item, "Casale nuovo", "Muto", "draft")
            .await;
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let html = visit(app, &format!("/it/item/{item}")).await;
        assert!(html.contains("Il casale") && html.contains("Quieto"));
        assert!(!html.contains("Casale nuovo") && !html.contains("Muto"));

        // The next save goes on from the draft: the form has it, and what was
        // not sent is the draft's.
        let form = translator.page(&screens(item)).await;
        assert!(form.contains("Casale nuovo") && form.contains("Muto"));
        assert!(form.contains("readers keep the published"), "{form}");
        translator
            .saved(item, "Casale antico", "Muto", "draft")
            .await;
        let waiting = versions(app, item, "it").await;
        assert_eq!(
            states(&waiting),
            [
                ("Il casale", None),
                ("Casale nuovo", Some("draft")),
                ("Casale antico", Some("draft"))
            ]
        );
        assert!(waiting[0].current, "the published version is current");
        // The same again is no version.
        translator
            .saved(item, "Casale antico", "Muto", "draft")
            .await;
        assert_eq!(versions(app, item, "it").await, waiting);

        // A save that names no state, as a plugin's, goes on from it too.
        let user = translator.as_user(&TRANSLATOR);
        let items = app.state.items();
        let words = json!({"tagline": "Silenzioso"});
        let saved = items
            .translate(item, "it", "Casale antico", &words, &user)
            .await
            .unwrap();
        assert_eq!(saved.fields, words, "what it saved is what it is told");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));

        let editor = Browser::holding(app, &EDITOR).await;
        editor
            .saved(item, "Casale antico", "Silenzioso", "published")
            .await;
        assert_eq!(
            shown(app, item, "it").await.as_deref(),
            Some("Casale antico")
        );
        let after = versions(app, item, "it").await;
        assert_eq!(after.len(), 5);
        assert!(after[4].current);
        assert_eq!(after[4].state.as_deref(), Some("published"));
        assert_eq!(versions(app, item, "fr").await, french, "no other language");
    });
}

/// An English draft and an Italian fix do not touch each other, in either
/// order, nor do their notes: the original is the published one.
#[test]
fn an_english_draft_and_an_italian_fix_are_apart() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let editor = Browser::holding(app, &EDITOR).await;
        let items = app.state.items();
        let draft_in_english = async |item: Uuid, state: &str| {
            let input: UpdateItem =
                serde_json::from_value(json!({"title": "The big farmhouse"})).unwrap();
            items
                .update_moderated(item, input, Some(state), &admin())
                .await
                .unwrap();
        };
        for english_first in [true, false] {
            let item = casale(app, &house).await;
            published(app, item, "it", "Il casale", "Quieto").await;
            let original = items.load(item).await.unwrap().unwrap();
            let steps = [english_first, !english_first];
            for english in steps {
                if english {
                    draft_in_english(item, "draft").await;
                } else {
                    let form = editor.page(&screens(item)).await;
                    assert!(form.contains("The farmhouse"), "the published original");
                    assert!(!form.contains("big farmhouse"), "not its draft");
                    editor.saved(item, "Il casale", "Muto", "published").await;
                }
                assert!(
                    items
                        .original_changes(&original, &admin())
                        .await
                        .unwrap()
                        .is_empty(),
                    "nothing published changed"
                );
            }
            let latest = Item::latest_revision(&app.db, item).await.unwrap().unwrap();
            assert_eq!(latest.title, "The big farmhouse", "the draft still waits");
            items.invalidate(item);
            let now = items.load(item).await.unwrap().unwrap();
            assert_eq!(now.current_revision_id, original.current_revision_id);
            let of = versions(app, item, "it").await;
            let last = of.last().unwrap();
            assert_eq!(last.source, original.current_revision_id);
            assert_eq!(
                (last.current, last.state.as_deref()),
                (true, Some("published"))
            );

            // An Italian draft is as far from the English one.
            editor.saved(item, "Casale nuovo", "Muto", "draft").await;
            draft_in_english(item, "published").await;
            assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
            items.invalidate(item);
            let now = items.load(item).await.unwrap().unwrap();
            let changes = items.original_changes(&now, &admin()).await.unwrap();
            assert!(changes["it"].title, "now the original did change");
            let of = versions(app, item, "it").await;
            assert_eq!(of.last().unwrap().title, "Casale nuovo", "still waiting");
        }
    });
}

/// A translator who may not publish neither puts words on the site nor takes
/// them off it, by any route.
#[test]
fn who_may_not_publish_does_so_by_no_route() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        let before = versions(app, item, "it").await;
        let translator = Browser::holding(app, &TRANSLATOR).await;

        // The form, with a state it did not offer.
        for state in ["published", "archived", "nonsense"] {
            let values = [("title", "Preso"), ("_moderation_state", state)];
            let (status, html) = translator.save(item, &values).await;
            assert_ne!(status, StatusCode::SEE_OTHER, "{state}");
            assert!(html.contains("Preso"), "the words are still on the screen");
        }
        // The other box, of a type without a workflow.
        let values = [("title", "Preso"), ("_published", "1")];
        translator.save(item, &values).await;
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));

        // Remove: not offered, and refused.
        let form = translator.page(&screens(item)).await;
        assert!(common::form_in(&form, "content_translation_delete_form").is_none());
        let user = translator.as_user(&TRANSLATOR);
        let items = app.state.items();
        assert!(items.withdraw_translation(item, "it", &user).await.is_err());

        // The tools, and a plugin's call, which is the service's.
        for (tool, input) in [
            (
                "item_translation_save",
                json!({"id": item, "language": "it", "title": "Preso", "fields": {},
                       "moderation_state": "published"}),
            ),
            (
                "item_translation_remove",
                json!({"id": item, "language": "it"}),
            ),
        ] {
            let (status, body) = translator.tool(tool, input).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{tool}: {body}");
        }
        items
            .translate(item, "it", "Preso", &json!({}), &user)
            .await
            .unwrap();
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));

        // Going back to published words makes a draft of them at most.
        let (_, _) = translator.go_back(item, before[0].id).await;
        let after = versions(app, item, "it").await;
        assert!(after[0].current, "what readers have is untouched");
        assert!(
            after[1..]
                .iter()
                .all(|v| v.status == 0 && v.state.as_deref() == Some("draft"))
        );
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));

        // Somebody who may not even make a draft saves nothing.
        let reader = Browser::holding(app, &["access content", "translate content"]).await;
        let (status, _) = reader.save(item, &[("title", "Preso")]).await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert_eq!(versions(app, item, "it").await, after);
    });
}

/// On a type without a workflow a save publishes as before, and the box that is
/// not ticked keeps the words as a draft beside the published ones.
#[test]
fn the_published_box_keeps_a_draft() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, false).await;
        let item = casale(app, &house).await;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        let form = translator.page(&screens(item)).await;
        assert_eq!(box_ticked(&form), Some(true), "{form}");
        assert!(offered(&form).is_empty(), "no states");

        // A first translation as a draft, which is nowhere.
        let (status, body) = translator.save(item, &[("title", "Il casale")]).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(shown(app, item, "it").await, None);
        assert_eq!(
            box_ticked(&translator.page(&screens(item)).await),
            Some(false)
        );
        // One who names nothing goes on with the draft.
        let items = app.state.items();
        items
            .translate(
                item,
                "it",
                "Il casale",
                &json!({"tagline": "Quieto"}),
                &admin(),
            )
            .await
            .unwrap();
        assert_eq!(shown(app, item, "it").await, None);

        let values = [
            ("title", "Il casale"),
            ("tagline", "Quieto"),
            ("_published", "1"),
        ];
        translator.save(item, &values).await;
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));

        // A draft beside them.
        translator.save(item, &[("title", "Casale nuovo")]).await;
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let form = translator.page(&screens(item)).await;
        assert!(form.contains("Casale nuovo"));
        assert_eq!(box_ticked(&form), Some(false));
        translator
            .save(item, &[("title", "Casale nuovo"), ("_published", "1")])
            .await;
        assert_eq!(
            shown(app, item, "it").await.as_deref(),
            Some("Casale nuovo")
        );

        // And a form that never had the box, or a plugin, publishes.
        items
            .translate(item, "it", "Casale antico", &json!({}), &admin())
            .await
            .unwrap();
        assert_eq!(
            shown(app, item, "it").await.as_deref(),
            Some("Casale antico")
        );
    });
}

/// Somebody saves a draft while another has the form open: the other's save says
/// so rather than going over words nobody showed them.
#[test]
fn a_save_does_not_go_over_a_draft_it_did_not_show() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        let editor = Browser::holding(app, &EDITOR).await;
        let translator = Browser::holding(app, &TRANSLATOR).await;
        let open = editor.page(&screens(item)).await;
        translator
            .saved(item, "Casale nuovo", "Muto", "draft")
            .await;

        let values = [
            ("title", "Il casale!"),
            ("tagline", "Quieto"),
            ("_moderation_state", "published"),
        ];
        let (status, html) = editor.send_form(item, &open, &values).await;
        assert_ne!(status, StatusCode::SEE_OTHER);
        assert!(html.contains("saved a draft"), "{html}");
        assert!(html.contains("Il casale!"), "the words are still there");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        assert_eq!(
            versions(app, item, "it").await.last().unwrap().title,
            "Casale nuovo"
        );
        // Told of it, they may.
        let (status, body) = editor.send_form(item, &html, &values).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale!"));
    });
}

/// A first draft is one too: whoever opened the form when there was nothing, or an
/// earlier version of it, is told before their save goes over it, and nothing of it
/// is published unread.
#[test]
fn a_save_does_not_go_over_a_first_draft_it_did_not_show() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let anna = Browser::holding(app, &EDITOR).await;
        let bruno = Browser::holding(app, &TRANSLATOR).await;
        let values = |state: &'static str| {
            [
                ("title", "Di Anna"),
                ("tagline", "Quieto"),
                ("_moderation_state", state),
            ]
        };

        // Opened when nothing was there: Bruno's first draft came meanwhile.
        let item = casale(app, &house).await;
        let opened = [
            ("draft", anna.page(&screens(item)).await),
            ("published", anna.page(&screens(item)).await),
        ];
        bruno.saved(item, "Di Bruno", "Muto", "draft").await;
        for (state, open) in opened {
            let (status, html) = anna.send_form(item, &open, &values(state)).await;
            assert_ne!(status, StatusCode::SEE_OTHER, "as {state}");
            assert!(html.contains("saved a draft"), "{html}");
            assert!(html.contains("Di Anna"), "the words are still there");
        }
        let of = versions(app, item, "it").await;
        assert_eq!(states(&of), [("Di Bruno", Some("draft"))]);

        // Opened on the first draft, which has a second version by now.
        let open = anna.page(&screens(item)).await;
        assert!(open.contains("Di Bruno"));
        bruno.saved(item, "Di Bruno, poi", "Muto", "draft").await;
        let (status, html) = anna.send_form(item, &open, &values("published")).await;
        assert_ne!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(shown(app, item, "it").await, None, "nothing is published");
        // Told of it, she may.
        let (status, body) = anna.send_form(item, &html, &values("published")).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Di Anna"));

        // Opened when nothing was there; now a draft waits beside published words.
        let item = casale(app, &house).await;
        let open = anna.page(&screens(item)).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        bruno.saved(item, "Di Bruno", "Muto", "draft").await;
        let (status, html) = anna.send_form(item, &open, &values("published")).await;
        assert_ne!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let last = versions(app, item, "it").await.pop().unwrap();
        assert_eq!(last.title, "Di Bruno", "the draft still waits");

        // A plugin or a tool that does not say what it was shown is not asked.
        let input = json!({"id": item, "language": "it", "title": "Di un altro",
                           "fields": {}, "moderation_state": "draft"});
        let (status, body) = bruno.tool("item_translation_save", input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // One that says there was nothing is.
        let mut input = input;
        input["seen_nothing"] = true.into();
        let (status, body) = bruno.tool("item_translation_save", input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    });
}

/// A form that is shown again, for a mistake in it, says what it was opened with:
/// a draft that came meanwhile is not taken for one the page named.
#[test]
fn a_form_shown_again_has_seen_no_more_than_before() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let anna = Browser::holding(app, &EDITOR).await;
        let bruno = Browser::holding(app, &TRANSLATOR).await;
        for first in [true, false] {
            let item = casale(app, &house).await;
            if !first {
                published(app, item, "it", "Il casale", "Quieto").await;
            }
            let open = anna.page(&screens(item)).await;
            let other = anna.page(&screens(item)).await;
            bruno.saved(item, "Di Bruno", "Muto", "draft").await;
            // No title.
            let empty = [("title", ""), ("_moderation_state", "published")];
            let (status, again) = anna.send_form(item, &open, &empty).await;
            assert_ne!(status, StatusCode::SEE_OTHER);
            assert!(again.contains("needs a title"), "{again}");
            let values = [("title", "Di Anna"), ("_moderation_state", "published")];
            let (status, html) = anna.send_form(item, &again, &values).await;
            assert_ne!(status, StatusCode::SEE_OTHER, "first: {first}");
            assert!(html.contains("saved a draft"), "{html}");
            // A mistake after the refusal does not forget that it was told.
            let (_, again) = anna.send_form(item, &html, &empty).await;
            // A page that says nothing of what it had is not given the draft either.
            let bare = Browser::form(&other, "content_translation_form")
                .split('&')
                .filter(|pair| !pair.starts_with("_version="))
                .collect::<Vec<_>>()
                .join("&");
            let (_, bare) = anna.post(&screens(item), format!("{bare}&title=")).await;
            let form = common::form_in(&bare, "content_translation_form").unwrap();
            assert_eq!(common::input_value_in(form, "_version"), None);
            let (status, body) = anna.send_form(item, &again, &values).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
            assert_eq!(shown(app, item, "it").await.as_deref(), Some("Di Anna"));
        }
    });
}

/// Words that were archived are not a draft: the form says that they are not on
/// the site, and so do the list and the history when the type stops being
/// moderated.
#[test]
fn archived_words_are_not_called_a_draft() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        let editor = Browser::holding(app, &EDITOR).await;
        editor.saved(item, "Il casale", "Quieto", "published").await;
        editor.saved(item, "Il casale", "Quieto", "archived").await;
        let form = editor.page(&screens(item)).await;
        assert!(!form.contains("translation is a draft"), "{form}");
        assert!(form.contains("is not on the site"), "{form}");
        let list = format!("/admin/content/{item}/translate");
        let html = editor.page(&list).await;
        assert!(html.contains("Archived, not on the site"), "{html}");
        // A draft of them is one.
        editor
            .saved(item, "Casale nuovo", "Quieto", "published")
            .await;
        let drafted = casale(app, &house).await;
        editor.saved(drafted, "Bozza", "Quieto", "draft").await;
        let form = editor.page(&screens(drafted)).await;
        assert!(form.contains("translation is a draft"), "{form}");

        editor
            .saved(item, "Casale nuovo", "Quieto", "archived")
            .await;
        app.state
            .content_types()
            .replace(&house, "House", None, settings(false))
            .await
            .unwrap();
        let form = editor.page(&screens(item)).await;
        assert!(!form.contains("translation is a draft"), "{form}");
        assert!(form.contains("was removed from the site"), "{form}");
        assert_eq!(box_ticked(&form), Some(true), "saving it brings it back");
        let html = editor.page(&list).await;
        assert!(html.contains("Removed, words kept"), "{html}");
        let history = editor.page(&format!("{}/revisions", screens(item))).await;
        assert!(!history.contains(">Draft<"), "{history}");
        // The draft from then is still one, and is not published by a save that
        // names nothing.
        let form = editor.page(&screens(drafted)).await;
        assert!(form.contains("translation is a draft"), "{form}");
        assert_eq!(box_ticked(&form), Some(false));
        app.state
            .items()
            .translate(drafted, "it", "Bozza", &json!({}), &admin())
            .await
            .unwrap();
        assert_eq!(shown(app, drafted, "it").await, None);
    });
}

/// The moderated list has its newest items however many languages wait: these
/// push none of them out.
#[test]
fn translations_push_no_item_off_the_moderated_list() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        // Newer than any row of another test, and older than the translations.
        let at: i64 = 7_000_000_000;
        let draft = casale(app, &house).await;
        let title = format!("Waiting {}", suffix());
        let version = Uuid::now_v7();
        for sql in [
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        log, tenant_id, moderation_state) \
             SELECT $2, id, author_id, $3, 0, fields, $4, 'Draft', tenant_id, 'draft' \
             FROM item WHERE id = $1",
            "UPDATE item SET current_revision_id = $2, title = $3, created = $4, changed = $4, \
                    status = 0 WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(draft)
                .bind(version)
                .bind(&title)
                .bind(at)
                .execute(&app.db)
                .await
                .unwrap();
        }
        for _ in 0..100 {
            let item = casale(app, &house).await;
            for language in ["it", "fr"] {
                published(app, item, language, "Prima", "Quieto").await;
            }
        }
        // Each of the two hundred has a draft that waits.
        let waiting = sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
                                        log, tenant_id, moderation_state) \
             SELECT gen_random_uuid(), t.id, t.author_id, 'Dopo', 0, '{}', $2, 'Draft', \
                    t.tenant_id, 'draft' \
             FROM item t JOIN item o ON o.id = t.host_id WHERE o.type = $1 AND t.kind = 8",
        )
        .bind(&house)
        .bind(at + 1)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(waiting.rows_affected(), 200);
        let editor = Browser::holding(app, &EDITOR).await;
        let html = editor.page("/admin/content/moderated").await;
        assert!(html.contains("Dopo"), "the translations are listed");
        assert!(html.contains(&title), "and so is the item");
    });
}

/// The moderated list has a row for each language that waits, by its name, for
/// who may translate the item. No other listing and no count has one.
#[test]
fn the_moderated_list_shows_a_translation_that_waits() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        published(app, item, "fr", "La ferme", "Calme").await;
        let name = format!("Casale {}", suffix());
        let translator = Browser::holding(app, &TRANSLATOR).await;
        translator.saved(item, &name, "Muto", "draft").await;
        let waiting = versions(app, item, "it").await.pop().unwrap();

        let editor = Browser::holding(app, &EDITOR).await;
        for query in ["", "?state=draft"] {
            let html = editor
                .page(&format!("/admin/content/moderated{query}"))
                .await;
            let at = html.find(&name).expect("the row");
            let row = &html[html[..at].rfind("<tr").unwrap()..];
            let row = &row[..row.find("</tr>").unwrap()];
            assert!(row.contains("Italian"), "{row}");
            assert!(row.contains("Draft"), "{row}");
            assert!(row.contains("ahead of the published version"), "{row}");
            let review = format!("{}/revisions/{}", screens(item), waiting.id);
            assert!(row.contains(&review), "{row}");
            assert!(row.contains(&format!("\"{}\"", screens(item))), "{row}");
            assert!(!html.contains("La ferme"), "nothing of the French waits");
            // It leads to the screen where it is read.
            let preview = editor.page(&review).await;
            assert!(preview.contains(&name) && preview.contains("Muto"));
            assert!(preview.contains("Draft"), "{preview}");
        }
        let html = editor.page("/admin/content/moderated?state=archived").await;
        assert!(!html.contains(&name));

        // Who may not translate the item is told of no draft.
        let viewer = Browser::holding(
            app,
            &[
                "access content",
                "access administration pages",
                "view latest version",
            ],
        )
        .await;
        let html = viewer.page("/admin/content/moderated").await;
        assert!(!html.contains(&name), "{html}");
        for path in [format!("/admin/content?type={house}"), "/admin".to_string()] {
            assert!(!editor.page(&path).await.contains(&name), "{path}");
        }

        // Published, it waits no more; a first draft waits without being ahead.
        editor.saved(item, &name, "Muto", "published").await;
        let html = editor.page("/admin/content/moderated").await;
        assert!(!html.contains(&name));
    });
}

/// The history of a language has its states, and going back follows the
/// workflow as going back on an item does.
#[test]
fn the_history_of_a_language_has_its_states() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        let editor = Browser::holding(app, &EDITOR).await;
        editor
            .saved(item, "Casale nuovo", "Muto", "published")
            .await;
        editor.saved(item, "Casale antico", "Muto", "draft").await;
        let of = versions(app, item, "it").await;
        let list = editor.page(&format!("{}/revisions", screens(item))).await;
        assert!(
            list.contains("Published") && list.contains("Draft"),
            "{list}"
        );
        assert!(!list.contains("Not on the site"), "a draft was not removed");

        // Going back while a draft waits goes on with the draft, as on an item:
        // the old words wait in its place, and what is published stays.
        let (status, body) = editor.go_back(item, of[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let now = versions(app, item, "it").await;
        assert_eq!(states(&now)[3], ("Il casale", Some("draft")));
        let title = shown(app, item, "it").await;
        assert_eq!(title.as_deref(), Some("Casale nuovo"), "{now:#?}");

        // With nothing waiting they are on the site again.
        editor
            .saved(item, "Casale nuovo", "Muto", "published")
            .await;
        editor.go_back(item, of[0].id).await;
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let last = versions(app, item, "it").await.pop().unwrap();
        assert_eq!(last.state.as_deref(), Some("published"));

        // Back to a draft from a published language archives it, on an item and
        // here: the old version was not on the site.
        editor.go_back(item, of[2].id).await;
        let last = versions(app, item, "it").await.pop().unwrap();
        assert_eq!(
            (last.title.as_str(), last.state.as_deref(), last.current),
            ("Casale antico", Some("archived"), true)
        );
        assert_eq!(shown(app, item, "it").await, None);
    });
}

/// On a type without a workflow, going back to a draft makes a draft beside the
/// words that are published.
#[test]
fn going_back_to_a_draft_takes_nothing_off_the_site() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, false).await;
        let item = casale(app, &house).await;
        let translator = Browser::holding(app, &["access content", "translate content"]).await;
        translator.save(item, &[("title", "Una bozza")]).await;
        translator
            .save(item, &[("title", "Il casale"), ("_published", "1")])
            .await;
        let of = versions(app, item, "it").await;
        assert_eq!(of.len(), 2);
        let (status, body) = translator.go_back(item, of[0].id).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let last = versions(app, item, "it").await.pop().unwrap();
        assert_eq!((last.title.as_str(), last.current), ("Una bozza", false));
    });
}

/// Remove takes the published words off the site and leaves the draft that
/// waits as it was; Delete for good counts it.
#[test]
fn removing_a_language_leaves_its_draft_waiting() {
    run_test(async {
        let app = shared_app().await;
        for moderated in [true, false] {
            let house = house(app, moderated).await;
            let item = casale(app, &house).await;
            published(app, item, "it", "Il casale", "Quieto").await;
            let editor = Browser::holding(app, &EDITOR).await;
            let values = [
                ("title", "Casale nuovo"),
                ("tagline", "Muto"),
                ("_moderation_state", "draft"),
            ];
            let (status, body) = editor.save(item, &values).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");

            let user = editor.as_user(&EDITOR);
            let items = app.state.items();
            assert!(items.withdraw_translation(item, "it", &user).await.unwrap());
            assert_eq!(shown(app, item, "it").await, None);
            let of = versions(app, item, "it").await;
            let last = of.last().unwrap();
            assert_eq!(
                (last.title.as_str(), last.state.as_deref(), last.status),
                ("Casale nuovo", Some("draft"), 0),
                "moderated: {moderated}"
            );
            let form = editor.page(&screens(item)).await;
            assert!(form.contains("Casale nuovo"), "the form goes on from it");
            // Nothing is there to remove now.
            assert!(!items.withdraw_translation(item, "it", &user).await.unwrap());
            assert_eq!(versions(app, item, "it").await, of);

            let told = items
                .translation_deletion(item, "it", &admin())
                .await
                .unwrap();
            assert_eq!(told.versions, i64::try_from(of.len()).unwrap());
            assert_eq!(told.newest, last.id);
        }
    });
}

/// An import says what the words are. On a moderated type it is refused while
/// a draft waits, as an item's is; elsewhere the draft goes on waiting.
#[test]
fn an_import_does_not_bury_a_draft() {
    run_test(async {
        let app = shared_app().await;
        let storage = DirectConfigStorage::new(app.db.clone());
        for moderated in [true, false] {
            let house = house(app, moderated).await;
            let item = casale(app, &house).await;
            let file = |title: &str, status: i16| {
                ConfigEntity::ItemTranslation(ConfigItemTranslation {
                    item_id: item,
                    language: "it".to_string(),
                    title: title.to_string(),
                    fields: json!({"tagline": "Quieto"}),
                    status,
                })
            };
            storage.save(&file("Il casale", 1)).await.unwrap();
            assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
            let of = versions(app, item, "it").await;
            assert_eq!(
                of[0].state.as_deref(),
                moderated.then_some("published"),
                "a new one is placed where its status says"
            );
            let editor = Browser::holding(app, &EDITOR).await;
            let values = [("title", "Casale nuovo"), ("_moderation_state", "draft")];
            editor.save(item, &values).await;
            let of = versions(app, item, "it").await;
            assert_eq!(of.len(), 2);

            let imported = storage.save(&file("Il vecchio casale", 1)).await;
            let after = versions(app, item, "it").await;
            if moderated {
                let refused = format!("{:#}", imported.expect_err("refused"));
                assert!(refused.contains("draft waiting"), "{refused}");
                assert_eq!(after, of);
            } else {
                imported.unwrap();
                assert_eq!(
                    shown(app, item, "it").await.as_deref(),
                    Some("Il vecchio casale")
                );
                assert_eq!(after.last().unwrap().title, "Casale nuovo");
            }
            // What is stored already is no write, whatever waits.
            let stored = shown(app, item, "it").await.unwrap();
            storage.save(&file(&stored, 1)).await.unwrap();
            assert_eq!(versions(app, item, "it").await, after);
        }
    });
}

/// A clone is new content: on a moderated type its languages start where it
/// does, and a draft of the source is not copied.
#[test]
fn a_clone_starts_its_languages_as_drafts() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        published(app, item, "it", "Il casale", "Quieto").await;
        let editor = Browser::holding(app, &EDITOR).await;
        editor.saved(item, "Casale nuovo", "Muto", "draft").await;
        let copy = app
            .state
            .items()
            .clone_item(item, &admin(), true)
            .await
            .unwrap();
        let of = versions(app, copy.id, "it").await;
        assert_eq!(of.len(), 1);
        assert_eq!(of[0].state.as_deref(), Some("draft"));
        assert_eq!(of[0].fields, json!({"tagline": "Quieto"}));
        assert_eq!(shown(app, copy.id, "it").await, None);
    });
}

/// A new address for the site is written into the published words and into the
/// draft that waits, which goes on waiting, for an item as for a language.
#[test]
fn a_moved_site_keeps_the_drafts_waiting() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        let host = format!("{}.example", suffix());
        let link = |path: &str| format!("See http://{host}/{path}");
        published(app, item, "it", "Il casale", &link("a")).await;
        let editor = Browser::holding(app, &EDITOR).await;
        editor
            .saved(item, "Casale nuovo", &link("b"), "draft")
            .await;
        let input: UpdateItem =
            serde_json::from_value(json!({"fields": {"tagline": link("c"), "price": 1}})).unwrap();
        let items = app.state.items();
        items
            .update_moderated(item, input, Some("published"), &admin())
            .await
            .unwrap();
        let input: UpdateItem = serde_json::from_value(json!({"title": "Soon"})).unwrap();
        items
            .update_moderated(item, input, Some("draft"), &admin())
            .await
            .unwrap();
        items.invalidate(item);

        let (from, to) = (format!("http://{host}"), "https://new.example");
        trovato_kernel::services::domain_rewrite::run(&app.db, &from, to, true)
            .await
            .unwrap();
        let of = versions(app, item, "it").await;
        let last = of.last().unwrap();
        assert_eq!(
            (last.title.as_str(), last.state.as_deref(), last.current),
            ("Casale nuovo", Some("draft"), false)
        );
        assert_eq!(last.fields["tagline"], "See https://new.example/b");
        let current = of.iter().find(|v| v.current).unwrap();
        assert_eq!(current.fields["tagline"], "See https://new.example/a");
        let latest = Item::latest_revision(&app.db, item).await.unwrap().unwrap();
        assert_eq!(latest.title, "Soon", "the item's draft still waits");
        assert_eq!(latest.fields["tagline"], "See https://new.example/c");
        assert_eq!(latest.moderation_state.as_deref(), Some("draft"));
    });
}

/// An address that only a draft holds is found, counted and rewritten in the draft
/// alone: what readers have gets no version and is as old as it was. So for an item
/// and for a language, also one that is behind its original.
#[test]
fn a_moved_site_finds_an_address_only_a_draft_holds() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let host = format!("{}.example", suffix());
        let link = |path: &str| format!("See http://{host}/{path}");
        let editor = Browser::holding(app, &EDITOR).await;
        let items = app.state.items();
        let update = async |item: Uuid, input: Value, state: &str| {
            let input: UpdateItem = serde_json::from_value(input).unwrap();
            items
                .update_moderated(item, input, Some(state), &admin())
                .await
                .unwrap();
            items.invalidate(item);
        };
        // An item, and the language of another, whose draft alone has it.
        let of_item = casale(app, &house).await;
        let fields = json!({"tagline": link("item"), "price": 1});
        update(of_item, json!({"title": "Soon", "fields": fields}), "draft").await;
        let of_words = casale(app, &house).await;
        published(app, of_words, "it", "Il casale", "Quieto").await;
        editor
            .saved(of_words, "Casale nuovo", &link("words"), "draft")
            .await;
        // One whose original has it too, and has changed since the published words
        // were written: they are as far behind as they were.
        let behind = casale(app, &house).await;
        editor
            .saved(behind, "Il casale", "Quieto", "published")
            .await;
        let fields = json!({"tagline": link("original"), "price": 1});
        update(
            behind,
            json!({"title": "Another", "fields": fields}),
            "published",
        )
        .await;
        editor
            .saved(behind, "Casale nuovo", &link("behind"), "draft")
            .await;

        type Row = (Uuid, i64, Value);
        let row = async |item: Uuid, language: Option<&str>| {
            sqlx::query_as::<_, Row>(
                "SELECT current_revision_id, changed, fields FROM item \
                 WHERE CASE WHEN $2::text IS NULL THEN id = $1 \
                       ELSE host_id = $1 AND kind = 8 AND language = $2 END",
            )
            .bind(item)
            .bind(language)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        let before = [
            row(of_item, None).await,
            row(of_words, None).await,
            row(of_words, Some("it")).await,
            row(behind, Some("it")).await,
        ];

        let (from, to) = (format!("http://{host}"), "https://new.example");
        let run = async |apply: bool| {
            let report = trovato_kernel::services::domain_rewrite::run(&app.db, &from, to, apply)
                .await
                .unwrap();
            let found = report.targets.iter().find(|t| t.table == "item").unwrap();
            (found.rows, found.examples.clone())
        };
        let (rows, examples) = run(false).await;
        assert_eq!(rows, 4, "{examples:?}");
        for path in ["item", "words", "original", "behind"] {
            let named = format!("{host}/{path}");
            assert!(examples.iter().any(|e| e.contains(&named)), "{examples:?}");
        }
        assert_eq!(run(true).await.0, 4);

        assert_eq!(row(of_item, None).await, before[0]);
        assert_eq!(row(of_words, None).await, before[1]);
        assert_eq!(row(of_words, Some("it")).await, before[2]);
        assert_eq!(row(behind, Some("it")).await, before[3]);
        let latest = Item::latest_revision(&app.db, of_item)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.title, "Soon");
        assert_eq!(latest.moderation_state.as_deref(), Some("draft"));
        assert_eq!(latest.fields["tagline"], "See https://new.example/item");
        for (item, path) in [(of_words, "words"), (behind, "behind")] {
            let of = versions(app, item, "it").await;
            let last = of.last().unwrap();
            assert_eq!(
                (last.title.as_str(), last.state.as_deref(), last.current),
                ("Casale nuovo", Some("draft"), false)
            );
            let new = format!("See https://new.example/{path}");
            assert_eq!(last.fields["tagline"], new);
            assert_eq!(of.len(), 3, "one version more, of the draft");
        }
        assert_eq!(run(true).await.0, 0, "nothing is left");
    });
}

/// A draft that waits is not an old version: its retention window does not take
/// it, for a language or an item. The version it was made from goes.
#[test]
fn a_waiting_draft_does_not_expire() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        sqlx::query("UPDATE item SET retention_days = 1 WHERE id = $1")
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();
        published(app, item, "it", "Il casale", "Quieto").await;
        let editor = Browser::holding(app, &EDITOR).await;
        for title in ["Una bozza", "Casale nuovo"] {
            editor.saved(item, title, "Muto", "draft").await;
        }
        for title in ["Once", "Soon"] {
            let input: UpdateItem = serde_json::from_value(json!({"title": title})).unwrap();
            app.state
                .items()
                .update_moderated(item, input, Some("draft"), &admin())
                .await
                .unwrap();
        }
        // Ten days on.
        let now: i64 = sqlx::query_scalar("SELECT extract(epoch FROM now())::bigint + 864000")
            .fetch_one(&app.db)
            .await
            .unwrap();
        let expired: Vec<Uuid> = Item::expired_revisions(&app.db, now, 100_000, &[])
            .await
            .unwrap()
            .into_iter()
            .map(|(_, revision, _)| revision)
            .collect();
        let of = versions(app, item, "it").await;
        let listed: Vec<bool> = of.iter().map(|v| expired.contains(&v.id)).collect();
        assert_eq!(listed, [false, true, false], "current, old draft, waiting");
        let of: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, title FROM item_revision WHERE item_id = $1 ORDER BY created, id",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let listed: Vec<bool> = of.iter().map(|(id, _)| expired.contains(id)).collect();
        assert_eq!(listed, [false, true, false], "{of:?}");
    });
}

/// The tools of a save and a removal, by who may do them.
#[test]
fn a_language_is_saved_and_removed_by_tools() {
    run_test(async {
        let app = shared_app().await;
        let house = house(app, true).await;
        let item = casale(app, &house).await;
        let editor = Browser::holding(app, &EDITOR).await;
        let save = |title: &str, more: Value| {
            let mut input = json!({"id": item, "language": "it", "title": title,
                                   "fields": {"tagline": "Quieto"}});
            for (key, value) in more.as_object().unwrap() {
                input[key] = value.clone();
            }
            input
        };
        // Without a state: a draft, as an item's first save is.
        let (status, body) = editor
            .tool("item_translation_save", save("Il casale", json!({})))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(shown(app, item, "it").await, None);
        let input = save("Il casale", json!({"moderation_state": "published"}));
        let (status, body) = editor.tool("item_translation_save", input).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(shown(app, item, "it").await.as_deref(), Some("Il casale"));
        let input = json!({"id": item, "language": "it"});
        let (status, body) = editor.tool("item_translation_remove", input).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(shown(app, item, "it").await, None);
        let last = versions(app, item, "it").await.pop().unwrap();
        assert_eq!(last.state.as_deref(), Some("archived"));
    });
}
