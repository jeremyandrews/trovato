#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `text.translate` slot and the "Prefill with machine translation" action
//! (B319, `docs/design/slots.md`).
//!
//! One contract suite, [`contract`], run against both providers of the slot:
//! the built in provider (the site's AI provider, answered by a mock on
//! `127.0.0.1`, reached through `allow_loopback_provider_for_tests`) and the
//! `test_text_translate` fixture plugin. The same outcomes must come out of
//! both: texts back in order, markup kept and filtered on save, a failure
//! shown on the form with nothing changed, and the permissions, form token and
//! visibility rules of the action.
//!
//! Needs PostgreSQL and Redis, and the plugins built by
//! `scripts/ci-build-plugins.sh`.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::plugin::status;
use trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests;
use trovato_kernel::slots::SlotChoices;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const FIXTURE: &str = "test_text_translate";
const PREFILL: &str = "Prefill with machine translation";
const PROVIDER_LABEL: &str = "B319 stub";
const MODEL: &str = "b319-model";
const ACTION: &str = "_prefill=Prefill+with+machine+translation";

/// Site wide AI providers and the fixture plugin's status are shared, so the
/// tests of this file take turns, held across processes, and shared by every
/// test file that changes the AI settings (`SiteLock` "ai_settings").
static TURN: common::SiteLock = common::SiteLock::new("ai_settings");

/// The turn with `person`, which every test that puts the type back takes:
/// where there was no such type, putting it back removes it. Always after
/// [`TURN`].
static PERSON_TURN: common::SiteLock = common::SiteLock::new("item_type:person");

/// Take the turn and keep it until this test's cleanups have run, so the next
/// test never starts before a plugin status is put back.
async fn take_turn() {
    TURN.hold().await;
}

// ---------------------------------------------------------------------------
// A mock AI provider that translates the way the fixture plugin does
// ---------------------------------------------------------------------------

/// What the mock does with a request, by marker in the texts: `FAIL` answers
/// 500, `SHORT` answers one text short, `GARBAGE` answers prose; `SCRIPTME`
/// appends a script element to the translation of that text.
#[derive(Clone)]
struct Mock {
    seen: Arc<Mutex<Vec<serde_json::Value>>>,
    url: String,
}

impl Mock {
    async fn start() -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .route("/chat/completions", post(Self::answer))
            .with_state(Arc::clone(&seen));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}");
        allow_loopback_provider_for_tests(&url);
        Self { seen, url }
    }

    async fn answer(
        State(seen): State<Arc<Mutex<Vec<serde_json::Value>>>>,
        axum::Json(body): axum::Json<serde_json::Value>,
    ) -> (StatusCode, axum::Json<serde_json::Value>) {
        seen.lock().unwrap().push(body.clone());
        let user = body["messages"]
            .as_array()
            .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
            .and_then(|m| m["content"].as_str())
            .unwrap_or("[]")
            .to_string();
        let texts: Vec<serde_json::Value> = serde_json::from_str(&user).unwrap_or_default();
        let any = |needle: &str| {
            texts
                .iter()
                .any(|t| t["text"].as_str().is_some_and(|s| s.contains(needle)))
        };
        if any("FAIL") {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({"error": {"message": "mock down"}})),
            );
        }
        let content = if any("GARBAGE") {
            "Sure! Here is the translation.".to_string()
        } else {
            let mut out: Vec<String> = texts
                .iter()
                .map(|t| {
                    let text = t["text"].as_str().unwrap_or_default();
                    let extra = if text.contains("SCRIPTME") {
                        "<script>steal()</script>"
                    } else {
                        ""
                    };
                    format!("[it] {text}{extra}")
                })
                .collect();
            if any("SHORT") {
                out.pop();
            }
            serde_json::to_string(&out).unwrap()
        };
        (
            StatusCode::OK,
            axum::Json(serde_json::json!({
                "model": MODEL,
                "choices": [{"message": {"role": "assistant", "content": content},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
            })),
        )
    }

    fn requests(&self) -> Vec<serde_json::Value> {
        self.seen.lock().unwrap().clone()
    }
}

/// The two keys the AI provider settings live in.
const AI_KEYS: [&str; 2] = ["ai_providers", "ai_defaults"];

/// Remember the AI settings as they are now and put them back, value or
/// absence, when the test's cleanup runs.
async fn restore_ai_config_later(db: &sqlx::PgPool) {
    let mut before = Vec::new();
    for key in AI_KEYS {
        before.push((key, SiteConfig::get(db, key).await.expect("read AI config")));
    }
    let db = db.clone();
    defer_cleanup(move || async move {
        for (key, value) in before {
            match value {
                Some(value) => SiteConfig::set(&db, key, value).await.ok(),
                None => SiteConfig::delete(&db, key).await.ok().map(|_| ()),
            };
        }
    });
}

/// Remove the AI settings for this test; cleanup puts back what was there.
async fn clear_ai_config(db: &sqlx::PgPool) {
    restore_ai_config_later(db).await;
    for key in AI_KEYS {
        SiteConfig::delete(db, key).await.expect("clear AI config");
    }
}

/// Point the Chat operation at the mock; cleanup puts back what was there.
async fn point_ai_at(app: &TestApp, mock: &Mock) {
    restore_ai_config_later(&app.db).await;
    SiteConfig::set(
        &app.db,
        "ai_providers",
        serde_json::json!([{
            "id": "b319-stub",
            "label": PROVIDER_LABEL,
            "protocol": "open_ai_compatible",
            "base_url": mock.url,
            "api_key_env": "",
            "models": [{"operation": "chat", "model": MODEL}],
            "rate_limit_rpm": 0,
            "enabled": true,
        }]),
    )
    .await
    .expect("write ai_providers");
    SiteConfig::set(
        &app.db,
        "ai_defaults",
        serde_json::json!({"chat": "b319-stub"}),
    )
    .await
    .expect("write ai_defaults");
}

// ---------------------------------------------------------------------------
// The site: items, editors, requests
// ---------------------------------------------------------------------------

/// Remove item `id` when the test ends: a published conference item left
/// behind shows on the front end in the next run on this database.
fn delete_item_later(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

/// A published conference item in English with real text in each field.
async fn make_item(app: &TestApp, title: &str, status: i16, author: Uuid) -> Uuid {
    app.ensure_conference_type().await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({
                    "field_start_date": "2026-05-01",
                    "field_end_date": "2026-05-02",
                    "field_city": "Barga",
                    "field_country": "Italy",
                    "field_editor_notes": {
                        "value": "<p>Doors open <b>early</b>. SCRIPTME</p>",
                        "format": "filtered_html"
                    }
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("text translate test".to_string()),
            },
            &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
        )
        .await
        .expect("create item")
        .id;
    delete_item_later(app, id);
    id
}

struct Editor {
    cookies: String,
    id: Uuid,
    ip: String,
}

async fn editor(app: &TestApp, permissions: &[&str]) -> Editor {
    let name = common::username("b319ed");
    let cookies = app
        .create_and_login_user(&name, "Password123!", &format!("{name}@test.local"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    common::grant_via_role(app, id, permissions).await;
    Editor {
        cookies,
        id,
        ip: test_ip_for(&name),
    }
}

async fn page(app: &TestApp, who: &Editor, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", &who.ip)
                .body(Body::empty())
                .unwrap(),
            &who.cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Post the translation form of `item` in Italian: a fresh token, the typed
/// values, and `extra` (the action, or the hidden flag).
async fn submit(
    app: &TestApp,
    who: &Editor,
    item: Uuid,
    typed: &[(&str, &str)],
    extra: &str,
    token: Option<&str>,
) -> (StatusCode, String) {
    let path = format!("/admin/content/{item}/translate/it");
    let (status, html) = page(app, who, &path).await;
    assert_eq!(status, StatusCode::OK, "the form page: {html}");
    let mut body = token
        .map(str::to_string)
        .unwrap_or_else(|| common::form_fields(&html, "content_translation_form"));
    for (name, value) in typed {
        body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
    }
    body.push('&');
    body.push_str(extra);
    let response = app
        .request_with_cookies(
            Request::post(&path)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("x-forwarded-for", &who.ip)
                .body(Body::from(body))
                .unwrap(),
            &who.cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The value of the form input or textarea named `name`, as the HTML escapes it.
fn field_value(html: &str, name: &str) -> String {
    let at = html
        .find(&format!("name=\"{name}\""))
        .unwrap_or_else(|| panic!("no field {name} in {html}"));
    let tag_start = html[..at].rfind('<').unwrap();
    let tag_end = at + html[at..].find('>').unwrap();
    let tag = &html[tag_start..=tag_end];
    if tag.starts_with("<textarea") {
        let rest = &html[tag_end + 1..];
        return rest[..rest.find("</textarea>").unwrap()].to_string();
    }
    let v = tag.find("value=\"").map(|p| p + 7);
    match v {
        Some(start) => tag[start..start + tag[start..].find('"').unwrap()].to_string(),
        None => String::new(),
    }
}

/// The text of an HTML-escaped value.
fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#x2F;", "/")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

async fn stored(app: &TestApp, item: Uuid) -> Option<(String, serde_json::Value, bool)> {
    sqlx::query_as::<_, (String, serde_json::Value, bool)>(
        "SELECT title, fields, machine_draft FROM item_translation \
         WHERE item_id = $1 AND language = 'it'",
    )
    .bind(item)
    .fetch_optional(&app.db)
    .await
    .unwrap()
}

async fn remove_translation(app: &TestApp, item: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        common::remove_translations(&db, item).await;
    });
}

/// A default install gives roles that may search `use ai` (migration
/// `grant_use_ai_to_searchers`). Take those grants away for this test, so an
/// editor without it is one without it, and put them back afterwards.
async fn without_default_use_ai(app: &TestApp) {
    let removed: Vec<(Uuid,)> = sqlx::query_as(
        "DELETE FROM role_permissions WHERE permission = 'use ai' RETURNING role_id",
    )
    .fetch_all(&app.db)
    .await
    .unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for (role,) in removed {
            sqlx::query(
                "INSERT INTO role_permissions (role_id, permission) VALUES ($1, 'use ai') 
                 ON CONFLICT DO NOTHING",
            )
            .bind(role)
            .execute(&db)
            .await
            .ok();
        }
    });
}

// ---------------------------------------------------------------------------
// The contract suite
// ---------------------------------------------------------------------------

/// What the suite is run against.
struct Backend<'a> {
    app: &'a TestApp,
    /// The text the prefilled form's note must name.
    names: &'static str,
    /// The mock behind the built in provider; `None` for a plugin.
    mock: Option<&'a Mock>,
}

impl Backend<'_> {
    /// How many requests have reached the provider; plugins are not counted.
    fn calls(&self) -> usize {
        self.mock.map_or(0, |m| m.requests().len())
    }

    async fn setup(&self) {
        common::ensure_translation_table(self.app);
        self.app
            .ensure_plugin_enabled("trovato_content_translation")
            .await;
    }

    async fn item(&self, title: &str) -> Uuid {
        // A type another test changed and put back bumps every app's content
        // type cache to empty until it reloads; be sure this app has reloaded.
        self.app
            .state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload the content types");
        let id = make_item(self.app, title, 1, Uuid::nil()).await;
        remove_translation(self.app, id).await;
        id
    }

    async fn editor(&self) -> Editor {
        editor(self.app, &["access content", "translate content", "use ai"]).await
    }
}

/// Texts come back in order and in the right boxes; markup is kept; the note
/// names the provider; nothing is saved by the action.
async fn contract_order_markup_and_note(b: &Backend<'_>) {
    let tag = Uuid::now_v7().simple().to_string();
    let item = b.item(&format!("Conference {tag}")).await;
    let who = b.editor().await;

    let (status, html) = submit(b.app, &who, item, &[("title", "typed title")], ACTION, None).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    assert_eq!(
        field_value(&html, "title"),
        format!("[it] Conference {tag}")
    );
    assert_eq!(field_value(&html, "field_city"), "[it] Barga");
    assert_eq!(field_value(&html, "field_country"), "[it] Italy");
    let notes = unescape(&field_value(&html, "field_editor_notes"));
    assert!(
        notes.starts_with("[it] <p>Doors open <b>early</b>."),
        "the markup travels as given: {notes}"
    );
    assert!(
        html.contains("machine draft from") && html.contains(b.names),
        "the note names the provider ({}): {html}",
        b.names
    );
    assert!(
        stored(b.app, item).await.is_none(),
        "the action saves nothing"
    );
}

/// The prefilled form saved by the editor: the long text keeps its text format
/// and its filter runs, and the translation records it began as a machine draft.
async fn contract_save_filters_and_flags(b: &Backend<'_>) {
    let tag = Uuid::now_v7().simple().to_string();
    let item = b.item(&format!("Conference {tag}")).await;
    let who = b.editor().await;

    let (_, html) = submit(b.app, &who, item, &[("title", "x")], ACTION, None).await;
    let typed = [
        ("title", field_value(&html, "title")),
        ("field_city", field_value(&html, "field_city")),
        (
            "field_editor_notes",
            unescape(&field_value(&html, "field_editor_notes")),
        ),
    ];
    let typed: Vec<(&str, &str)> = typed.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let (status, body) = submit(b.app, &who, item, &typed, "_machine_draft=1&op=Save", None).await;
    assert!(
        status == StatusCode::SEE_OTHER || status == StatusCode::OK,
        "{status}: {body}"
    );
    let (title, fields, machine) = stored(b.app, item).await.expect("the editor saved it");
    assert_eq!(title, format!("[it] Conference {tag}"));
    assert!(machine, "the translation records its machine draft");
    assert_eq!(
        fields["field_editor_notes"]["format"], "filtered_html",
        "saved with the text format of the original: {fields}"
    );

    // Shown on the screen again.
    let (_, html) = page(b.app, &who, &format!("/admin/content/{item}/translate/it")).await;
    assert!(html.contains("started from a machine draft"), "{html}");

    // The format's filter runs when the translation is shown, as for any edit.
    let (status, view) = page(b.app, &who, &format!("/it/item/{item}")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(
        fields["field_editor_notes"]["value"]
            .as_str()
            .is_some_and(|v| v.contains("<script>steal()</script>")),
        "the saved value still holds what the provider answered: {fields}"
    );
    assert!(
        view.contains("[it] <p>Doors open"),
        "the page shows the translated body, not the original: {view}"
    );
    assert!(
        !view.contains("steal()"),
        "the filtered_html filter removed the script: {view}"
    );
}

/// A provider failure, a malformed answer and a wrong length answer each show
/// an error on the form and leave what the editor typed in place.
async fn contract_failures_leave_the_form_alone(b: &Backend<'_>) {
    for marker in ["FAIL", "SHORT", "GARBAGE"] {
        let item = b.item(&format!("Conference {marker}")).await;
        let who = b.editor().await;
        let (status, html) = submit(
            b.app,
            &who,
            item,
            &[("title", "my own title"), ("field_city", "la mia citta")],
            ACTION,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{marker}: {html}");
        assert!(
            html.contains("could not translate"),
            "{marker}: the form shows an error: {html}"
        );
        assert_eq!(field_value(&html, "title"), "my own title", "{marker}");
        assert_eq!(field_value(&html, "field_city"), "la mia citta", "{marker}");
        assert!(
            !html.contains("[it] "),
            "{marker}: no partial fill from a bad answer"
        );
        assert!(!html.contains("machine draft from"), "{marker}");
        assert!(
            stored(b.app, item).await.is_none(),
            "{marker}: nothing saved"
        );
    }
}

/// The action needs `translate content`, and a valid form token; and an item
/// the editor may not see is never sent anywhere.
async fn contract_access(b: &Backend<'_>) {
    let item = b.item("Conference access").await;

    // No `translate content`.
    let plain = editor(b.app, &["access content", "use ai"]).await;
    let before = b.calls();
    let (status, html) = page(
        b.app,
        &plain,
        &format!("/admin/content/{item}/translate/it"),
    )
    .await;
    assert!(
        status == StatusCode::FORBIDDEN || status == StatusCode::SEE_OTHER,
        "{status}"
    );
    assert!(!html.contains("[it] "));
    let response = b
        .app
        .request_with_cookies(
            Request::post(format!("/admin/content/{item}/translate/it"))
                .header("content-type", "application/x-www-form-urlencoded")
                .header("x-forwarded-for", &plain.ip)
                .body(Body::from(format!("_token=x&title=t&{ACTION}")))
                .unwrap(),
            &plain.cookies,
        )
        .await;
    assert!(
        response.status() == StatusCode::FORBIDDEN || response.status() == StatusCode::SEE_OTHER,
        "{}",
        response.status()
    );
    assert_eq!(b.calls(), before, "nothing reached the provider");

    // A bad form token.
    let who = b.editor().await;
    let (_, html) = submit(
        b.app,
        &who,
        item,
        &[("title", "t")],
        ACTION,
        Some("_token=forged&_form_build_id=forged"),
    )
    .await;
    assert!(
        !html.contains("[it] "),
        "a forged token fills nothing: {html}"
    );
    assert_eq!(b.calls(), before, "a forged token reaches no provider");

    // An item the editor may not view: unpublished, someone else's.
    let author = b.editor().await;
    let hidden = make_item(b.app, "Hidden draft", 0, author.id).await;
    remove_translation(b.app, hidden).await;
    let (status, html) = submit_unseen(b.app, &who, hidden).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{html}");
    assert_eq!(b.calls(), before, "text the editor may not see is not sent");
}

/// POST the action for an item whose form page the editor cannot load, so the
/// token comes from another item's form.
async fn submit_unseen(app: &TestApp, who: &Editor, hidden: Uuid) -> (StatusCode, String) {
    let own = make_item(app, "Own page", 1, Uuid::nil()).await;
    remove_translation(app, own).await;
    let (_, html) = page(app, who, &format!("/admin/content/{own}/translate/it")).await;
    let fields = common::form_fields(&html, "content_translation_form");
    let response = app
        .request_with_cookies(
            Request::post(format!("/admin/content/{hidden}/translate/it"))
                .header("content-type", "application/x-www-form-urlencoded")
                .header("x-forwarded-for", &who.ip)
                .body(Body::from(format!("{fields}&title=t&{ACTION}")))
                .unwrap(),
            &who.cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[test]
fn the_built_in_provider_meets_the_contract() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        let mock = Mock::start().await;
        point_ai_at(app, &mock).await;
        let b = Backend {
            app,
            names: PROVIDER_LABEL,
            mock: Some(&mock),
        };
        b.setup().await;
        contract_order_markup_and_note(&b).await;
        contract_save_filters_and_flags(&b).await;
        contract_failures_leave_the_form_alone(&b).await;
        contract_access(&b).await;
    });
}

/// Start an app that has the fixture plugin chosen for the slot.
async fn app_with_the_fixture() -> TestApp {
    let shared = shared_app().await;
    status::install_plugin(&shared.db, FIXTURE, "0.106.0")
        .await
        .unwrap();
    status::set_status(&shared.db, FIXTURE, status::STATUS_ENABLED)
        .await
        .unwrap();
    let db = shared.db.clone();
    defer_cleanup(move || async move {
        status::set_status(&db, FIXTURE, status::STATUS_DISABLED)
            .await
            .ok();
    });
    TestApp::with_config(|c| {
        c.plugins_dirs = vec![common::project_root().join("plugins")];
        c.slots = SlotChoices::from_settings(|k| {
            (k == "SLOT_TEXT_TRANSLATE").then(|| format!("plugin:{FIXTURE}"))
        })
        .unwrap();
    })
    .await
}

#[test]
fn the_fixture_plugin_meets_the_contract() {
    run_test(async {
        take_turn().await;
        let app = app_with_the_fixture().await;
        let b = Backend {
            app: &app,
            names: "plugin test_text_translate",
            mock: None,
        };
        b.setup().await;
        contract_order_markup_and_note(&b).await;
        contract_save_filters_and_flags(&b).await;
        contract_failures_leave_the_form_alone(&b).await;
        contract_access(&b).await;
    });
}

// ---------------------------------------------------------------------------
// What belongs to one provider
// ---------------------------------------------------------------------------

/// The built in provider asks for `use ai`, charges the editor's budget, sends
/// only the item's texts, and sets no temperature.
#[test]
fn the_built_in_provider_is_held_to_use_ai_and_charges_the_editor() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        let mock = Mock::start().await;
        point_ai_at(app, &mock).await;
        let b = Backend {
            app,
            names: PROVIDER_LABEL,
            mock: Some(&mock),
        };
        b.setup().await;
        without_default_use_ai(app).await;
        let tag = Uuid::now_v7().simple().to_string();
        let item = b.item(&format!("Conference {tag}")).await;

        // Without `use ai` the action is not offered and a post is refused.
        let no_ai = editor(app, &["access content", "translate content"]).await;
        let (status, html) =
            page(app, &no_ai, &format!("/admin/content/{item}/translate/it")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(!html.contains(PREFILL), "no use ai, no action");
        let (status, _) = submit(app, &no_ai, item, &[("title", "t")], ACTION, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(mock.requests().is_empty(), "the provider was not called");

        // With it, the action is offered and the call is charged to the editor.
        let who = b.editor().await;
        let (_, html) = page(app, &who, &format!("/admin/content/{item}/translate/it")).await;
        assert!(html.contains(PREFILL), "{html}");
        let (status, _) = submit(app, &who, item, &[("title", "t")], ACTION, None).await;
        assert_eq!(status, StatusCode::OK);
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ai_usage_log \
             WHERE user_id = $1 AND plugin_name = 'translate' AND operation = 'Chat'",
        )
        .bind(who.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(rows, 1, "one usage row, attributed to the editor");

        // What was sent.
        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "one request for one batch");
        let request = &requests[0];
        assert!(request.get("temperature").is_none(), "{request}");
        let messages = request["messages"].as_array().unwrap();
        let system = messages[0]["content"].as_str().unwrap();
        assert!(system.contains("from en to it"), "{system}");
        assert!(system.contains("only a JSON array of strings"), "{system}");
        let sent: Vec<serde_json::Value> =
            serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
        let texts: Vec<&str> = sent.iter().filter_map(|t| t["text"].as_str()).collect();
        assert_eq!(texts[0], format!("Conference {tag}"), "{texts:?}");
        assert!(
            texts.contains(&"Barga") && texts.contains(&"Italy"),
            "{texts:?}"
        );
        assert_eq!(
            texts.len(),
            4,
            "the title and the three text fields: {texts:?}"
        );
        let html_text = sent
            .iter()
            .find(|t| t["format"] == "html")
            .expect("the long text is sent as html");
        assert!(html_text["text"].as_str().unwrap().contains("<b>early</b>"));
    });
}

/// With no AI provider configured and the slot on `builtin`, the action is not
/// shown, and a post to it is refused.
#[test]
fn without_an_ai_provider_the_action_is_not_shown() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        clear_ai_config(&app.db).await;
        let b = Backend {
            app,
            names: "",
            mock: None,
        };
        b.setup().await;
        let item = b.item("Conference none").await;
        let who = b.editor().await;
        let (status, html) = page(app, &who, &format!("/admin/content/{item}/translate/it")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("Save translation"), "the form is there");
        assert!(!html.contains(PREFILL), "but not the action: {html}");
        let (status, html) = submit(app, &who, item, &[("title", "t")], ACTION, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{html}");
        assert!(html.contains("not set up"), "{html}");
        assert!(!html.contains("[it] "), "a post fills nothing");
        assert!(stored(app, item).await.is_none());
    });
}

/// A plugin provider is not the AI provider: it needs no `use ai`, and the
/// action shows without an AI provider configured.
#[test]
fn a_plugin_provider_needs_no_use_ai_and_no_ai_provider() {
    run_test(async {
        take_turn().await;
        clear_ai_config(&shared_app().await.db).await;
        let app = app_with_the_fixture().await;
        let b = Backend {
            app: &app,
            names: "plugin test_text_translate",
            mock: None,
        };
        b.setup().await;
        let item = b.item("Conference plugin only").await;
        without_default_use_ai(&app).await;
        let who = editor(&app, &["access content", "translate content"]).await;
        let user = trovato_kernel::models::User::find_by_id(&app.db, who.id)
            .await
            .unwrap()
            .expect("the editor exists");
        assert!(
            !app.state
                .permissions()
                .user_has_permission(&user, "use ai")
                .await
                .unwrap(),
            "this editor really lacks use ai"
        );
        let (_, html) = page(&app, &who, &format!("/admin/content/{item}/translate/it")).await;
        assert!(html.contains(PREFILL), "{html}");
        let (status, html) = submit(&app, &who, item, &[("title", "t")], ACTION, None).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(field_value(&html, "field_city"), "[it] Barga");
    });
}

/// Make `plugin` enabled in the stored status for this test, and disabled after,
/// holding its status turn throughout: other targets switch the same plugin off.
async fn enable_for_this_test(db: &sqlx::PgPool, plugin: &'static str) {
    common::plugin_turns::plugin_status_turn(plugin)
        .hold()
        .await;
    status::install_plugin(db, plugin, "0.106.0").await.unwrap();
    status::set_status(db, plugin, status::STATUS_ENABLED)
        .await
        .unwrap();
    let db = db.clone();
    defer_cleanup(move || async move {
        status::set_status(&db, plugin, status::STATUS_DISABLED)
            .await
            .ok();
    });
}

/// A field the editor may not view is not in what they are shown and is never
/// sent to a provider. The reference field access plugin governs `ssn` on the
/// `person` type (it needs `view pii`); the fixture provider echoes whatever it
/// is handed, so a field that was sent would come back in the form.
#[test]
fn a_field_the_editor_may_not_view_is_never_translated() {
    use trovato_sdk::types::{FieldDefinition, FieldType};

    run_test(async {
        take_turn().await;
        let shared = shared_app().await;
        enable_for_this_test(&shared.db, "trovato_field_access_ref").await;
        let app = app_with_the_fixture().await;
        let b = Backend {
            app: &app,
            names: "",
            mock: None,
        };
        b.setup().await;

        let fields = serde_json::json!({"fields": [
            FieldDefinition::new("ssn", FieldType::Text { max_length: None }).label("SSN"),
            FieldDefinition::new("bio", FieldType::Text { max_length: None }).label("Bio"),
        ]});
        PERSON_TURN.hold().await;
        app.restore_content_type_on_exit("person").await;
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('person', 'Person', 'B319 field access fixture', true, 'Name', 'b319', $1) \
             ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
        )
        .bind(&fields)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(
                "person",
                "Person",
                Some("B319 field access fixture"),
                fields,
            )
            .await
            .unwrap();
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "person".to_string(),
                    title: "Ada Lovelace".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "ssn": "078-05-1120 SECRETSSN",
                        "bio": "Writes about rivers."
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("b319".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
            )
            .await
            .unwrap()
            .id;
        remove_translation(&app, item).await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item)
                .execute(&db)
                .await
                .ok();
        });

        // Without `view pii`: the field is neither shown nor translated.
        let who = editor(&app, &["access content", "translate content"]).await;
        let (status, html) = submit(&app, &who, item, &[("title", "t")], ACTION, None).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(field_value(&html, "bio"), "[it] Writes about rivers.");
        assert!(
            !html.contains("SECRETSSN"),
            "the hidden field's text is nowhere on the page: {html}"
        );

        // With it, the same field is translated, so the check above could fail.
        let cleared = editor(&app, &["access content", "translate content", "view pii"]).await;
        let (_, html) = submit(&app, &cleared, item, &[("title", "t")], ACTION, None).await;
        assert!(
            unescape(&field_value(&html, "ssn")).contains("SECRETSSN"),
            "a viewer who may see the field has it translated: {html}"
        );
    });
}

/// A long text is saved with its original's text format, through the parse an
/// edit uses: an editor who may not use that format cannot save it.
#[test]
fn saving_a_long_text_needs_the_text_format_of_the_original() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        let b = Backend {
            app,
            names: "",
            mock: None,
        };
        b.setup().await;
        app.ensure_conference_type().await;
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "conference".to_string(),
                    title: "Full html conference".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "field_start_date": "2026-05-01",
                        "field_end_date": "2026-05-02",
                        "field_editor_notes": {"value": "<p>Notes</p>", "format": "full_html"}
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("b319".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
            )
            .await
            .unwrap()
            .id;
        delete_item_later(app, item);
        remove_translation(app, item).await;
        let typed = [
            ("title", "Conferenza"),
            ("field_editor_notes", "<p>Note</p>"),
        ];

        let plain = editor(app, &["access content", "translate content"]).await;
        let (status, html) = submit(app, &plain, item, &typed, "op=Save", None).await;
        assert_eq!(status, StatusCode::OK, "the form is shown again: {html}");
        assert!(
            html.contains("may not use the full_html text format"),
            "{html}"
        );
        assert!(stored(app, item).await.is_none(), "nothing was saved");

        let allowed = editor(
            app,
            &["access content", "translate content", "use full_html"],
        )
        .await;
        let (status, html) = submit(app, &allowed, item, &typed, "op=Save", None).await;
        assert!(
            status == StatusCode::SEE_OTHER || status == StatusCode::OK,
            "{html}"
        );
        let (_, fields, _) = stored(app, item).await.expect("saved");
        assert_eq!(
            fields["field_editor_notes"],
            serde_json::json!({"value": "<p>Note</p>", "format": "full_html"})
        );
    });
}

/// A link's title is prefilled and saved as a translation while its address
/// and tab setting stay the original's; and a content field that happens to be
/// named `prefill` is an ordinary field, saved without asking a provider.
#[test]
fn a_link_title_is_translated_and_a_field_named_prefill_saves() {
    use trovato_sdk::types::{FieldDefinition, FieldType};

    run_test(async {
        take_turn().await;
        // The shared app and the mock provider: another app of its own would
        // hold another pool of database connections.
        let app = shared_app().await;
        let mock = Mock::start().await;
        point_ai_at(app, &mock).await;
        let b = Backend {
            app,
            names: PROVIDER_LABEL,
            mock: Some(&mock),
        };
        b.setup().await;

        let fields = serde_json::json!({"fields": [
            FieldDefinition::new("homepage", FieldType::Link).label("Homepage"),
            FieldDefinition::new("prefill", FieldType::Text { max_length: None }).label("Prefill"),
        ]});
        app.restore_content_type_on_exit("linky").await;
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('linky', 'Linky', 'B319 link fixture', true, 'Name', 'b319', $1) \
             ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
        )
        .bind(&fields)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace("linky", "Linky", Some("B319 link fixture"), fields)
            .await
            .unwrap();
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "linky".to_string(),
                    title: "Town page".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "homepage": {"uri": "https://example.com/barga", "title": "Visit Barga", "new_tab": true},
                        "prefill": "Typed by hand"
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("b319".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]),
            )
            .await
            .unwrap()
            .id;
        remove_translation(app, item).await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item)
                .execute(&db)
                .await
                .ok();
        });

        let who = b.editor().await;
        let (status, html) = submit(app, &who, item, &[("title", "")], ACTION, None).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(field_value(&html, "homepage_title"), "[it] Visit Barga");
        assert_eq!(field_value(&html, "title"), "[it] Town page");
        assert!(
            stored(app, item).await.is_none(),
            "the action saves nothing"
        );

        // Save the prefilled form: the link keeps its address and tab setting.
        let typed = [
            ("title", "[it] Town page"),
            ("homepage_title", "[it] Visit Barga"),
        ];
        let (status, body) = submit(app, &who, item, &typed, "op=Save", None).await;
        assert!(
            status == StatusCode::SEE_OTHER || status == StatusCode::OK,
            "{status}: {body}"
        );
        let (_, fields, _) = stored(app, item).await.expect("saved");
        // The words alone are stored: the rest of the link is the item's.
        assert_eq!(
            fields["_words"]["homepage"],
            serde_json::json!({"title": "[it] Visit Barga"}),
            "{fields}"
        );

        // A field named `prefill` is an ordinary box: saving it saves.
        remove_translation(app, item).await;
        common::remove_translations(&app.db, item).await;
        let typed = [("title", "Pagina"), ("prefill", "Scritto a mano")];
        let (status, body) = submit(app, &who, item, &typed, "op=Save", None).await;
        assert!(
            status == StatusCode::SEE_OTHER || status == StatusCode::OK,
            "{status}: {body}"
        );
        let (title, fields, machine) = stored(app, item).await.expect("saved, not prefilled");
        assert_eq!(title, "Pagina");
        assert_eq!(fields["prefill"], "Scritto a mano", "{fields}");
        assert!(!machine);
    });
}

/// The AI switch (B409): with the `generation` feature off the built in
/// provider's action is hidden, a post is refused, and the provider is never
/// called. Turning it back on restores the action.
#[test]
fn the_ai_switch_hides_the_built_in_action_and_stops_the_call() {
    run_test(async {
        take_turn().await;
        let app = shared_app().await;
        let mock = Mock::start().await;
        point_ai_at(app, &mock).await;
        let b = Backend {
            app,
            names: PROVIDER_LABEL,
            mock: Some(&mock),
        };
        b.setup().await;
        let item = b.item("Conference switch").await;
        let who = b.editor().await;
        let path = format!("/admin/content/{item}/translate/it");

        // The switch writes a site log row for each change; leave none behind,
        // because the second run on this database would show them on
        // `/admin/reports/log` (B597).
        let log_pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query(
                "DELETE FROM system_log WHERE log_type = 'ai_switch' \
                 AND context->>'changed_by' = 'b319 test'",
            )
            .execute(&log_pool)
            .await;
        });

        let feature = trovato_kernel::services::ai_switch::AiFeature::Generation;
        app.state
            .ai_providers()
            .set_ai_off(true, Some(feature), "b319 test", "switch test")
            .await
            .expect("turn generation off");
        {
            let (status, html) = page(app, &who, &path).await;
            assert_eq!(status, StatusCode::OK, "{html}");
            assert!(!html.contains(PREFILL), "switched off, no action");
            let (status, _) = submit(app, &who, item, &[("title", "t")], ACTION, None).await;
            assert_ne!(status, StatusCode::OK, "a post is refused");
            assert!(mock.requests().is_empty(), "the provider was not called");
        }
        app.state
            .ai_providers()
            .set_ai_off(false, Some(feature), "b319 test", "switch test")
            .await
            .expect("turn generation on");
        let (_, html) = page(app, &who, &path).await;
        assert!(html.contains(PREFILL), "on again, the action is back");
    });
}
