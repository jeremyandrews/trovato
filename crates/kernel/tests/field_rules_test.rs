#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Rules across fields, judged once for every write (design "Everything is an
//! item", part 2).
//!
//! A type's `settings.rules` holds rules that name several fields:
//! `at_least_one` (one of the named fields is not empty), `compare` (two
//! fields of one comparable kind stand in an order) and `required_when` (a
//! field is required while another has a value). `settings.title_constraints`
//! gives the item title `required`, `min_length`, `max_length` and `pattern`.
//! Every write path refuses an item that breaks one with the same field, code
//! and message, and an update is judged again under the item's row lock, so
//! two concurrent saves cannot together break a rule each alone keeps.
//!
//! A type that cannot hold its rules (a rule naming an unknown field, a
//! comparison across kinds, a `required_when` on a field its `visible_when`
//! can hide) is refused when it is saved.
//!
//! Requires Postgres + Redis.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_kernel::tools::{Channel, Mode, Principal, ToolError};
use uuid::Uuid;

/// `host_errors::ERR_ITEM_INVALID_FIELDS`.
const ERR_ITEM_INVALID_FIELDS: i32 = -65;

/// The refusal of an item with neither a title nor a body.
const NEITHER: &str = "Enter at least one of Title or Body.";

/// The refusal of a call for papers that does not close before its event ends.
const CFP_AFTER_END: &str = "CFP closes must be before Event ends.";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A type of its own with `fields` and `settings` beside them, removed with
/// every item of it when the test ends.
async fn rules_type(app: &TestApp, prefix: &str, fields: Value, mut settings: Value) -> String {
    let name = format!("{prefix}_{}", &Uuid::now_v7().simple().to_string()[20..]);
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, 'field rules probe', true, 'Title', 'core', '{}')",
    )
    .bind(&name)
    .execute(&app.db)
    .await
    .expect("seed type");
    forget_type_on_exit(app, &name);
    settings["fields"] = fields;
    app.state
        .content_types()
        .replace(&name, &name, None, settings)
        .await
        .expect("register type");
    name
}

/// Remove the type `name` and every item of it when the test ends.
fn forget_type_on_exit(app: &TestApp, name: &str) {
    app.cleanup_content_type_on_exit(name);
    let pool = app.db.clone();
    let item_type = name.to_string();
    common::defer_cleanup(move || async move {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
        for id in ids {
            for sql in [
                "DELETE FROM stage_item_revision WHERE item_id = $1",
                "UPDATE item SET current_revision_id = NULL WHERE id = $1",
                "DELETE FROM item_revision WHERE item_id = $1",
                "DELETE FROM item WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&pool).await;
            }
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{id}"))
                .execute(&pool)
                .await;
        }
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&item_type)
            .execute(&pool)
            .await;
    });
}

fn create(item_type: &str, title: &str, fields: Value) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: title.to_string(),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(fields),
        stage_id: None,
        language: None,
        log: None,
    }
}

/// An edit of `title` and `fields`, leaving everything else as it is.
fn edit(title: Option<&str>, fields: Option<Value>) -> UpdateItem {
    UpdateItem {
        author_id: None,
        created: None,
        stage_id: None,
        title: title.map(str::to_string),
        status: None,
        promote: None,
        sticky: None,
        fields,
        log: None,
    }
}

/// The `(field, code, message)` of every refusal `err` carries; a panic when
/// it is not a field value refusal.
fn refusals(err: &anyhow::Error) -> Vec<(String, String, String)> {
    let invalid = err
        .downcast_ref::<InvalidFieldValues>()
        .unwrap_or_else(|| panic!("refused as invalid field values: {err:#}"));
    invalid
        .0
        .iter()
        .map(|e| (e.field.clone(), e.code.to_string(), e.message.clone()))
        .collect()
}

fn refusal(field: &str, code: &str, message: &str) -> (String, String, String) {
    (field.to_string(), code.to_string(), message.to_string())
}

async fn create_ok(app: &TestApp, item_type: &str, title: &str, fields: Value) -> Uuid {
    app.state
        .items()
        .create(create(item_type, title, fields.clone()), &admin())
        .await
        .unwrap_or_else(|e| panic!("{fields} must save: {e:#}"))
        .id
}

async fn create_refused(
    app: &TestApp,
    item_type: &str,
    title: &str,
    fields: Value,
) -> Vec<(String, String, String)> {
    let before = count_of_type(app, item_type).await;
    let result = app
        .state
        .items()
        .create(create(item_type, title, fields.clone()), &admin())
        .await;
    assert_eq!(
        count_of_type(app, item_type).await,
        before,
        "{fields} was stored"
    );
    refusals(&result.expect_err("the create must be refused"))
}

async fn update_refused(
    app: &TestApp,
    id: Uuid,
    title: Option<&str>,
    fields: Option<Value>,
) -> Vec<(String, String, String)> {
    let before = stored(app, id).await;
    let result = app
        .state
        .items()
        .update(id, edit(title, fields.clone()), &admin())
        .await;
    app.state.items().invalidate(id);
    assert_eq!(stored(app, id).await, before, "{fields:?} was stored");
    refusals(&result.expect_err("the update must be refused"))
}

async fn update_ok(app: &TestApp, id: Uuid, title: Option<&str>, fields: Option<Value>) {
    app.state
        .items()
        .update(id, edit(title, fields.clone()), &admin())
        .await
        .unwrap_or_else(|e| panic!("{title:?} {fields:?} must save: {e:#}"))
        .expect("the item exists");
    app.state.items().invalidate(id);
}

async fn count_of_type(app: &TestApp, item_type: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = $1")
        .bind(item_type)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The title and fields the item row holds.
async fn stored(app: &TestApp, id: Uuid) -> (String, Value) {
    sqlx::query_as("SELECT title, fields FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Store an item directly, as a row saved before its type's rules existed.
async fn seed_item(app: &TestApp, item_type: &str, title: &str, fields: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, fields) \
         VALUES ($1, $2, $3, 1, $4, 1, 1, $5, $6)",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(Uuid::nil())
    .bind(LIVE_STAGE_ID)
    .bind(fields)
    .execute(&app.db)
    .await
    .expect("seed item");
    id
}

// =============================================================================
// compare
// =============================================================================

fn event_fields() -> Value {
    json!([
        { "field_name": "cfp_closes", "field_type": "Date", "label": "CFP closes" },
        { "field_name": "event_ends", "field_type": "Date", "label": "Event ends" },
        { "field_name": "note", "field_type": { "Text": { "max_length": null } }, "label": "Note" }
    ])
}

fn cfp_before_end() -> Value {
    json!({ "rules": [
        { "compare": { "left": "cfp_closes", "op": "lt", "right": "event_ends" } }
    ] })
}

/// An event whose call for papers closes after it ends is refused on create
/// and on an update that changes either date; an update that touches neither
/// saves, even on an item stored the wrong way round before the rule.
#[test]
fn compare_refuses_the_reverse_on_create_and_on_an_update_that_changes_either_date() {
    run_test(async {
        let app = shared_app().await;
        let event = rules_type(app, "fr_event", event_fields(), cfp_before_end()).await;
        let wrong = vec![refusal("cfp_closes", "compare", CFP_AFTER_END)];

        assert_eq!(
            create_refused(
                app,
                &event,
                "Backwards",
                json!({ "cfp_closes": "2026-05-10", "event_ends": "2026-05-01" }),
            )
            .await,
            wrong
        );
        // `lt` is strict: the same day is refused too.
        assert_eq!(
            create_refused(
                app,
                &event,
                "Same day",
                json!({ "cfp_closes": "2026-05-01", "event_ends": "2026-05-01" }),
            )
            .await,
            wrong
        );
        // A date time is compared by its date.
        assert_eq!(
            create_refused(
                app,
                &event,
                "Date time",
                json!({ "cfp_closes": "2026-05-01T10:00:00Z", "event_ends": "2026-05-01" }),
            )
            .await,
            wrong
        );
        // Either side empty skips the rule.
        create_ok(
            app,
            &event,
            "Open ended",
            json!({ "cfp_closes": "2026-05-10" }),
        )
        .await;

        let id = create_ok(
            app,
            &event,
            "Forwards",
            json!({ "cfp_closes": "2026-03-01", "event_ends": "2026-05-01" }),
        )
        .await;
        assert_eq!(
            update_refused(
                app,
                id,
                None,
                Some(json!({ "cfp_closes": "2026-06-01", "event_ends": "2026-05-01" })),
            )
            .await,
            wrong
        );
        assert_eq!(
            update_refused(
                app,
                id,
                None,
                Some(json!({ "cfp_closes": "2026-03-01", "event_ends": "2026-02-01" })),
            )
            .await,
            wrong
        );
        update_ok(
            app,
            id,
            None,
            Some(json!({ "cfp_closes": "2026-03-01", "event_ends": "2026-05-01", "note": "ok" })),
        )
        .await;

        // Stored before the rule, the wrong way round: an update that leaves
        // both dates alone saves, one that changes either is judged.
        let legacy = seed_item(
            app,
            &event,
            "Legacy",
            json!({ "cfp_closes": "2026-05-10", "event_ends": "2026-05-01" }),
        )
        .await;
        update_ok(
            app,
            legacy,
            None,
            Some(json!({ "cfp_closes": "2026-05-10", "event_ends": "2026-05-01", "note": "kept" })),
        )
        .await;
        update_ok(app, legacy, Some("Legacy, renamed"), None).await;
        assert_eq!(stored(app, legacy).await.1["note"], json!("kept"));
        assert_eq!(
            update_refused(
                app,
                legacy,
                None,
                Some(json!({ "cfp_closes": "2026-05-10", "event_ends": "2026-05-02", "note": "kept" })),
            )
            .await,
            wrong
        );
    });
}

// =============================================================================
// at_least_one, through every write path
// =============================================================================

fn note_fields() -> Value {
    json!([
        { "field_name": "body", "field_type": "TextLong", "label": "Body" }
    ])
}

fn title_or_body() -> Value {
    json!({ "rules": [ { "at_least_one": ["title", "body"] } ] })
}

/// An administrator, signed in, deleted again when the test ends.
async fn admin_session(app: &TestApp, prefix: &str) -> (Uuid, String, String) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(&name, "fr-test-password-1", &format!("{name}@test.local"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM tool_invocation WHERE user_id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (id, name, cookies)
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get_as(app: &TestApp, path: &str, cookies: &str, bucket: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", test_ip_for(bucket))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// Pull a named input's value out of rendered form HTML.
fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let tag_start = html[..at].rfind('<')?;
    let tag_end = at + html[at..].find('>')?;
    let tag = &html[tag_start..tag_end];
    let value_at = tag.find("value=\"")? + 7;
    let value_end = value_at + tag[value_at..].find('"')?;
    Some(tag[value_at..value_end].to_string())
}

/// POST JSON to an item route (`/item/add/{type}` or `/item/{id}/edit`), with
/// the CSRF token the matching form page hands out.
async fn json_write(
    app: &TestApp,
    cookies: &str,
    bucket: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, html) = get_as(app, path, cookies, bucket).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    let csrf = input_value(&html, "_token").expect("csrf token");
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", &csrf)
                .header("x-forwarded-for", test_ip_for(bucket))
                .body(Body::from(body.to_string()))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let text = body_string(response).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// The `(field, code, message)` of every detail of a 422 body.
fn details(body: &Value) -> Vec<(String, String, String)> {
    body["details"]
        .as_array()
        .unwrap_or_else(|| panic!("a 422 lists its details: {body}"))
        .iter()
        .map(|d| {
            refusal(
                d["field"].as_str().unwrap_or_default(),
                d["code"].as_str().unwrap_or_default(),
                d["message"].as_str().unwrap_or_default(),
            )
        })
        .collect()
}

/// A plugin's `save-item` through `test_item_writer`'s round trip
/// (`tap_queue_worker`), run as an administrator: the fixture's answer.
async fn plugin_round_trip(app: &TestApp, item_type: &str, title: &str) -> Value {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};

    let name = "test_item_writer";
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins").join(name))
        .unwrap_or_else(|e| {
            panic!(
                "failed to load fixture '{name}': {e:#}\n\
                 build it first: ./scripts/ci-build-plugins.sh"
            )
        });
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));
    let items = Arc::new(trovato_kernel::content::ItemService::new(
        app.db.clone(),
        Arc::clone(&dispatcher),
        services.clone(),
        std::time::Duration::from_secs(60),
        Default::default(),
    ));
    services.set_item_service(&items);
    // The fixture logs every write tap to `tiw_log` when another target has
    // made it; the presave of the refused create is this test's row, the one
    // logged with this title while the dispatch below ran.
    let newest = || async {
        sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(id) FROM tiw_log")
            .fetch_one(&app.db)
            .await
            .ok()
            .flatten()
    };
    let before = newest().await.unwrap_or(0);
    let result = dispatcher
        .dispatch_to_plugin(
            "tap_queue_worker",
            &json!({ "type": item_type, "title": title }).to_string(),
            name,
            RequestState::new(admin(), services),
        )
        .await
        .expect("the fixture's round trip ran");
    if let Some(after) = newest().await {
        let pool = app.db.clone();
        let logged = title.to_string();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query(
                "DELETE FROM tiw_log WHERE id > $1 AND id <= $2 AND tap = 'presave' \
                 AND item_id = '' AND title = $3",
            )
            .bind(before)
            .bind(after)
            .bind(&logged)
            .execute(&pool)
            .await;
        });
    }
    serde_json::from_str(&result.output).unwrap()
}

/// An item with neither a title nor a body is refused with `at_least_one` by
/// the service, the admin form, the JSON API (create and update), MCP and
/// plugin `save-item`; a title or a body alone saves.
#[test]
fn at_least_one_of_title_or_body_is_refused_on_every_path() {
    run_test(async {
        let app = shared_app().await;
        let note = rules_type(app, "fr_note", note_fields(), title_or_body()).await;
        let (admin_id, admin_name, cookies) = admin_session(app, "fr-paths").await;
        let neither = vec![refusal("title", "at_least_one", NEITHER)];

        // The service.
        assert_eq!(create_refused(app, &note, "", json!({})).await, neither);
        assert_eq!(
            create_refused(
                app,
                &note,
                "  ",
                json!({ "body": { "value": " ", "format": "plain_text" } }),
            )
            .await,
            neither
        );
        create_ok(app, &note, "Titled", json!({})).await;
        let untitled = create_ok(
            app,
            &note,
            "",
            json!({ "body": { "value": "Said", "format": "plain_text" } }),
        )
        .await;

        // The admin item form: the message on the page, nothing stored.
        let before = count_of_type(app, &note).await;
        let add = format!("/admin/content/add/{note}");
        let (status, html) = get_as(app, &add, &cookies, &admin_name).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let form = format!(
            "_token={}&_form_build_id={}&title=",
            urlencoding::encode(&input_value(&html, "_token").unwrap()),
            urlencoding::encode(&input_value(&html, "_form_build_id").unwrap()),
        );
        let response = app
            .request_with_cookies(
                Request::post(&add)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", test_ip_for(&admin_name))
                    .body(Body::from(form))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let html = body_string(response).await;
        assert!(!status.is_redirection(), "the form must not save it");
        assert!(html.contains(NEITHER), "{html}");
        assert_eq!(
            count_of_type(app, &note).await,
            before,
            "the form stored it"
        );

        // The JSON API: 422 with the list, on create and on update.
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &format!("/item/add/{note}"),
            json!({ "title": "", "status": 1, "fields": {} }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(details(&body), neither);
        assert_eq!(count_of_type(app, &note).await, before, "the API stored it");
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &format!("/item/{untitled}/edit"),
            json!({ "title": "", "fields": {} }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(details(&body), neither);
        app.state.items().invalidate(untitled);
        assert_eq!(
            stored(app, untitled).await.1["body"]["value"],
            json!("Said")
        );

        // MCP `item_create`: a tool error with the list.
        let refused = trovato_kernel::tools::invoke(
            &app.state,
            &Principal::session(admin_id),
            Channel::Api,
            "item_create",
            json!({ "content_type": note, "title": "", "status": 1, "fields": {} }),
            Mode::Execute,
        )
        .await
        .map(|out| out.into_value());
        assert_eq!(count_of_type(app, &note).await, before, "MCP stored it");
        match refused {
            Err(ToolError::InvalidInput { pointer, message }) => {
                assert_eq!(pointer, "/title", "{message}");
                assert!(message.contains("(at_least_one)"), "{message}");
                assert!(message.contains(NEITHER), "{message}");
            }
            other => panic!("MCP must answer an invalid input with the list: {other:?}"),
        }

        // Plugin `save-item`, through `test_item_writer`.
        let out = plugin_round_trip(app, &note, "").await;
        assert_eq!(out["create"], json!(ERR_ITEM_INVALID_FIELDS), "{out}");
        assert_eq!(
            count_of_type(app, &note).await,
            before,
            "save-item stored it"
        );
    });
}

/// `trovato import` judges a blank title by the type's rules, as the service
/// does: a body-only item of a title-or-body type is imported, one with
/// neither is refused with `at_least_one`'s message.
#[test]
fn import_judges_a_blank_title_by_the_types_rules() {
    run_test(async {
        let app = shared_app().await;
        let note = rules_type(app, "fr_imp", note_fields(), title_or_body()).await;
        let (admin_id, _, _) = admin_session(app, "fr-import").await;
        let line = |fields: Value| {
            json!({
                "type": "item", "id": Uuid::now_v7(), "item_type": note, "title": "",
                "author_id": admin_id, "created": 1_700_000_000, "changed": 1_700_000_000,
                "fields": fields
            })
        };

        let said = line(json!({ "body": { "value": "Said", "format": "plain_text" } }));
        trovato_kernel::import::import(&app.state, format!("{said}\n").as_bytes(), false)
            .await
            .unwrap_or_else(|e| panic!("a body-only item must import: {e:#}"));
        assert_eq!(count_of_type(app, &note).await, 1, "the body-only item");

        let neither = line(json!({}));
        let result =
            trovato_kernel::import::import(&app.state, format!("{neither}\n").as_bytes(), false)
                .await;
        assert_eq!(count_of_type(app, &note).await, 1, "import stored neither");
        let err = result.expect_err("import must refuse neither");
        assert!(format!("{err:#}").contains(NEITHER), "{err:#}");
    });
}

// =============================================================================
// required_when
// =============================================================================

fn talk_fields() -> Value {
    json!([
        { "field_name": "topic", "field_type": { "Text": { "max_length": null } }, "label": "Topic" },
        { "field_name": "other_detail", "field_type": { "Text": { "max_length": null } },
          "label": "Other detail" },
        { "field_name": "company", "field_type": { "Text": { "max_length": null } }, "label": "Company" },
        { "field_name": "vat", "field_type": { "Text": { "max_length": null } }, "label": "VAT number" }
    ])
}

fn talk_rules() -> Value {
    json!({ "rules": [
        { "required_when": { "field": "other_detail", "when": { "field": "topic", "equals": "other" } } },
        { "required_when": { "field": "vat", "when": { "field": "company", "not_empty": true } } }
    ] })
}

/// `other_detail` is required while `topic` is `other`, and `vat` while
/// `company` has a value.
#[test]
fn required_when_a_condition_holds() {
    run_test(async {
        let app = shared_app().await;
        let talk = rules_type(app, "fr_talk", talk_fields(), talk_rules()).await;
        let needs_detail = vec![refusal(
            "other_detail",
            "required_when",
            "Other detail is required when Topic is other.",
        )];

        assert_eq!(
            create_refused(app, &talk, "Other", json!({ "topic": "other" })).await,
            needs_detail
        );
        create_ok(
            app,
            &talk,
            "Other, said",
            json!({ "topic": "other", "other_detail": "Juggling" }),
        )
        .await;
        let id = create_ok(app, &talk, "Web", json!({ "topic": "web" })).await;
        assert_eq!(
            create_refused(
                app,
                &talk,
                "Acme",
                json!({ "topic": "web", "company": "Acme" })
            )
            .await,
            vec![refusal(
                "vat",
                "required_when",
                "VAT number is required when Company is filled in."
            )]
        );
        create_ok(
            app,
            &talk,
            "Acme, taxed",
            json!({ "topic": "web", "company": "Acme", "vat": "IT123" }),
        )
        .await;

        // Changing the condition's field judges the rule.
        assert_eq!(
            update_refused(app, id, None, Some(json!({ "topic": "other" }))).await,
            needs_detail
        );
    });
}

// =============================================================================
// title constraints
// =============================================================================

/// `title_constraints.max_length` 10 refuses an 11 character title.
#[test]
fn a_title_longer_than_its_max_length_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let short = rules_type(
            app,
            "fr_short",
            note_fields(),
            json!({ "title_constraints": { "max_length": 10 } }),
        )
        .await;
        assert_eq!(
            create_refused(app, &short, "Eleven char", json!({})).await,
            vec![refusal(
                "title",
                "max_length",
                "Title must be at most 10 characters."
            )]
        );
        let id = create_ok(app, &short, "Ten chars!", json!({})).await;
        assert_eq!(
            update_refused(app, id, Some("Eleven char"), None).await,
            vec![refusal(
                "title",
                "max_length",
                "Title must be at most 10 characters."
            )]
        );
    });
}

/// `title_constraints.required` refuses a blank title with one `required`
/// refusal on the title, from the service and from the JSON API alike.
#[test]
fn a_required_title_is_refused_once_with_the_same_refusal() {
    run_test(async {
        let app = shared_app().await;
        let titled = rules_type(
            app,
            "fr_req",
            note_fields(),
            json!({ "title_constraints": { "required": true } }),
        )
        .await;
        let (_, admin_name, cookies) = admin_session(app, "fr-req").await;
        let required = vec![refusal("title", "required", "Title is required.")];

        assert_eq!(create_refused(app, &titled, " ", json!({})).await, required);
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &format!("/item/add/{titled}"),
            json!({ "title": "", "status": 1, "fields": {} }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(details(&body), required);
        assert_eq!(count_of_type(app, &titled).await, 0, "the API stored it");
    });
}

// =============================================================================
// Type saves
// =============================================================================

/// A type is refused when it is saved with a rule naming an unknown field, a
/// comparison between a date and an integer, a `required_when` on a field
/// with a `visible_when`, or a title `max_length` above the column's 255.
#[test]
fn a_type_save_refuses_rules_it_cannot_hold() {
    run_test(async {
        let app = shared_app().await;
        let fields = json!([
            { "field_name": "opens", "field_type": "Date", "label": "Opens" },
            { "field_name": "seats", "field_type": "Integer", "label": "Seats" },
            { "field_name": "online", "field_type": "Boolean", "label": "Online" },
            { "field_name": "url", "field_type": { "Text": { "max_length": null } }, "label": "URL",
              "settings": { "visible_when": { "field": "online", "equals": "1" } } }
        ]);
        let cases = [
            (
                "unknown field",
                json!({ "rules": [ { "at_least_one": ["opens", "closes"] } ] }),
            ),
            (
                "date against integer",
                json!({ "rules": [
                    { "compare": { "left": "opens", "op": "lt", "right": "seats" } }
                ] }),
            ),
            (
                "required when on a field visible_when hides",
                json!({ "rules": [
                    { "required_when": { "field": "url", "when": { "field": "online", "equals": "1" } } }
                ] }),
            ),
            (
                "title over 255",
                json!({ "title_constraints": { "max_length": 300 } }),
            ),
        ];
        for (case, mut settings) in cases {
            let name = format!("fr_bad_{}", &Uuid::now_v7().simple().to_string()[20..]);
            forget_type_on_exit(app, &name);
            settings["fields"] = fields.clone();
            let created = app
                .state
                .content_types()
                .create(&name, "Bad", None, settings.clone())
                .await;
            assert!(created.is_err(), "{case}: the type save must be refused");
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_type WHERE type = $1")
                .bind(&name)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(rows, 0, "{case}: the type was stored");

            // The same rules given to an existing type's edit are refused too.
            let good = rules_type(app, "fr_good", fields.clone(), json!({})).await;
            let mut patch = settings.clone();
            patch.as_object_mut().unwrap().remove("fields");
            let updated = app
                .state
                .content_types()
                .update(&good, "Good", None, patch)
                .await;
            assert!(updated.is_err(), "{case}: the type edit must be refused");
            let kept: Value = sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(&good)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert!(kept.get("rules").is_none(), "{case}: {kept}");
            assert!(kept.get("title_constraints").is_none(), "{case}: {kept}");
        }
    });
}

/// Deleting a field a rule names is refused and the field stays; deleting a
/// field no rule names still works.
#[test]
fn deleting_a_field_a_rule_names_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let fields = json!([
            { "field_name": "body", "field_type": "TextLong", "label": "Body" },
            { "field_name": "extra", "field_type": "TextLong", "label": "Extra" }
        ]);
        let note = rules_type(app, "fr_del", fields, title_or_body()).await;
        let names = |app: &'static TestApp, note: String| async move {
            let settings: Value =
                sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                    .bind(&note)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            settings["fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["field_name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        let refused = app.state.content_types().delete_field(&note, "body").await;
        let err = refused.expect_err("deleting body must be refused");
        assert!(
            format!("{err:#}").contains("'body' is not a field of this type"),
            "{err:#}"
        );
        assert_eq!(names(app, note.clone()).await, ["body", "extra"]);
        assert!(
            app.state
                .content_types()
                .get(&note)
                .unwrap()
                .fields
                .iter()
                .any(|f| f.field_name == "body"),
            "the cache dropped body"
        );

        app.state
            .content_types()
            .delete_field(&note, "extra")
            .await
            .expect("a field no rule names deletes");
        assert_eq!(names(app, note.clone()).await, ["body"]);
    });
}

/// A plugin's field anchored rule (`FieldDefinition::rule`, stored on the
/// field's `settings.rules`) is one of the type's rules once the registry
/// loads the type, and is judged as one.
#[test]
fn a_field_anchored_rule_is_lifted_into_the_types_rules() {
    use trovato_sdk::types::{FieldDefinition, FieldType, Rule};

    run_test(async {
        let app = shared_app().await;
        let anchored = FieldDefinition::new("summary", FieldType::Text { max_length: None })
            .label("Summary")
            .rule(Rule::AtLeastOne(vec![
                "summary".to_string(),
                "body".to_string(),
            ]));
        let body = FieldDefinition::new("body", FieldType::TextLong).label("Body");
        let name = format!("fr_lift_{}", &Uuid::now_v7().simple().to_string()[20..]);
        forget_type_on_exit(app, &name);
        // As the registry writes a plugin's declaration; read back through
        // the registry from the row.
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, 'field rules probe', true, 'Title', 'field_rules_probe', $2)",
        )
        .bind(&name)
        .bind(json!({ "fields": [anchored, body] }))
        .execute(&app.db)
        .await
        .unwrap();

        let rules = app
            .state
            .content_types()
            .rules_of(&name)
            .await
            .expect("the type loads");
        assert_eq!(
            rules.rules,
            vec![Rule::AtLeastOne(vec![
                "summary".to_string(),
                "body".to_string()
            ])]
        );
        assert_eq!(
            create_refused(app, &name, "Nothing said", json!({})).await,
            vec![refusal(
                "summary",
                "at_least_one",
                "Enter at least one of Summary or Body."
            )]
        );
    });
}

// =============================================================================
// Under the row lock
// =============================================================================

/// Two concurrent updates of one item, one clearing `title` and one clearing
/// `body`, both pass their first check (each alone leaves one of the two),
/// held there by the test barrier until both have; under the row lock the
/// second sees the first's result and is refused. With the locked recheck
/// switched off (`FIELD_RULES_DISABLE_LOCKED_RECHECK=1`, a test only switch)
/// both save and the item holds neither, which this test refuses.
#[test]
fn two_concurrent_updates_cannot_together_break_at_least_one() {
    use trovato_kernel::content::item_checks::test_hooks;

    run_test(async {
        let app = shared_app().await;
        let note = rules_type(app, "fr_race", note_fields(), title_or_body()).await;
        let disable = std::env::var("FIELD_RULES_DISABLE_LOCKED_RECHECK").as_deref() == Ok("1");

        for round in 0..5 {
            let id = create_ok(
                app,
                &note,
                "Both",
                json!({ "body": { "value": "Said", "format": "plain_text" } }),
            )
            .await;
            let items = Arc::clone(app.state.items());
            // Both read the item before either writes.
            items.load(id).await.unwrap().expect("the item loads");
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let clear_title = {
                let (items, barrier) = (Arc::clone(&items), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let user = admin();
                    let save = items.update(id, edit(Some(""), None), &user);
                    let held = test_hooks::hold_after_first_check(barrier, save);
                    if disable {
                        test_hooks::without_locked_recheck(held).await
                    } else {
                        held.await
                    }
                })
            };
            let clear_body = {
                let (items, barrier) = (Arc::clone(&items), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let user = admin();
                    let save = items.update(id, edit(None, Some(json!({}))), &user);
                    let held = test_hooks::hold_after_first_check(barrier, save);
                    if disable {
                        test_hooks::without_locked_recheck(held).await
                    } else {
                        held.await
                    }
                })
            };
            let results = [clear_title.await.unwrap(), clear_body.await.unwrap()];
            items.invalidate(id);

            let refused: Vec<_> = results.iter().filter_map(|r| r.as_ref().err()).collect();
            let (title, fields) = stored(app, id).await;
            assert_eq!(
                refused.len(),
                1,
                "round {round}: exactly one of the two saves must be refused; \
                 stored title {title:?}, fields {fields}"
            );
            assert_eq!(
                refusals(refused[0]),
                vec![refusal("title", "at_least_one", NEITHER)]
            );
            let body = fields["body"]["value"].as_str().unwrap_or_default();
            assert!(
                !title.trim().is_empty() || !body.trim().is_empty(),
                "round {round}: the item holds neither a title nor a body"
            );
        }
    });
}

/// An update that sends back the title it read and leaves the fields alone
/// still writes that title, so it is judged under the row lock too: when a
/// concurrent save has meanwhile given the item a title and cleared its body,
/// putting the empty title back would leave neither, and is refused. Run in
/// both lock orders over the rounds; the item never holds neither.
#[test]
fn an_unchanged_title_written_back_is_judged_under_the_row_lock() {
    use trovato_kernel::content::item_checks::test_hooks;

    run_test(async {
        let app = shared_app().await;
        let note = rules_type(app, "fr_back", note_fields(), title_or_body()).await;

        let mut refused_rounds = 0;
        for round in 0..8 {
            let id = create_ok(
                app,
                &note,
                "",
                json!({ "body": { "value": "Said", "format": "plain_text" } }),
            )
            .await;
            let items = Arc::clone(app.state.items());
            items.load(id).await.unwrap().expect("the item loads");
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let write_back = {
                let (items, barrier) = (Arc::clone(&items), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let user = admin();
                    let save = items.update(id, edit(Some(""), None), &user);
                    test_hooks::hold_after_first_check(barrier, save).await
                })
            };
            let retitle = {
                let (items, barrier) = (Arc::clone(&items), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let user = admin();
                    let save = items.update(id, edit(Some("Titled"), Some(json!({}))), &user);
                    test_hooks::hold_after_first_check(barrier, save).await
                })
            };
            let results = [write_back.await.unwrap(), retitle.await.unwrap()];
            items.invalidate(id);

            let (title, fields) = stored(app, id).await;
            let body = fields["body"]["value"].as_str().unwrap_or_default();
            assert!(
                !title.trim().is_empty() || !body.trim().is_empty(),
                "round {round}: the item holds neither a title nor a body"
            );
            if let Some(err) = results[0].as_ref().err() {
                assert_eq!(
                    refusals(err),
                    vec![refusal("title", "at_least_one", NEITHER)]
                );
                refused_rounds += 1;
            }
            assert!(results[1].is_ok(), "round {round}: the retitle saves");
        }
        eprintln!("the written back title was refused in {refused_rounds} of 8 rounds");
    });
}

/// An update that sends back the status it read and nothing else still writes
/// that status, so it is judged under the row lock too: when a concurrent save
/// has meanwhile unpublished the item and cleared the body a published item
/// needs, publishing it again would leave it published without one, and is
/// refused. Run in both lock orders over the rounds; a published item always
/// has its body.
#[test]
fn an_unchanged_status_written_back_is_judged_under_the_row_lock() {
    use trovato_kernel::content::item_checks::test_hooks;

    run_test(async {
        let app = shared_app().await;
        let note = rules_type(
            app,
            "fr_status_back",
            note_fields(),
            json!({ "rules": [{ "required_when": { "field": "body",
                "when": [{ "field": "status", "equals": "1" }] } }] }),
        )
        .await;

        let mut refused_rounds = 0;
        for round in 0..8 {
            let id = create_ok(
                app,
                &note,
                "Note",
                json!({ "body": { "value": "Said", "format": "plain_text" } }),
            )
            .await;
            let items = Arc::clone(app.state.items());
            items.load(id).await.unwrap().expect("the item loads");
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let republish = {
                let (items, barrier) = (Arc::clone(&items), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let user = admin();
                    let mut input = edit(None, None);
                    input.status = Some(1);
                    let save = items.update(id, input, &user);
                    test_hooks::hold_after_first_check(barrier, save).await
                })
            };
            let unpublish = {
                let (items, barrier) = (Arc::clone(&items), Arc::clone(&barrier));
                tokio::spawn(async move {
                    let user = admin();
                    let mut input = edit(None, Some(json!({})));
                    input.status = Some(0);
                    let save = items.update(id, input, &user);
                    test_hooks::hold_after_first_check(barrier, save).await
                })
            };
            let results = [republish.await.unwrap(), unpublish.await.unwrap()];
            items.invalidate(id);

            let (status, fields): (i16, Value) =
                sqlx::query_as("SELECT status, fields FROM item WHERE id = $1")
                    .bind(id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            let body = fields["body"]["value"].as_str().unwrap_or_default();
            assert!(
                status != 1 || !body.trim().is_empty(),
                "round {round}: the item is published without a body"
            );
            if let Some(err) = results[0].as_ref().err() {
                assert_eq!(
                    refusals(err),
                    vec![refusal(
                        "body",
                        "required_when",
                        "Body is required when the item is published."
                    )]
                );
                refused_rounds += 1;
            }
            assert!(results[1].is_ok(), "round {round}: the unpublish saves");
        }
        eprintln!("the written back status was refused in {refused_rounds} of 8 rounds");
    });
}

// =============================================================================
// Config import
// =============================================================================

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("trovato_fr_{label}_{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, body: &str) {
        std::fs::write(self.0.join(name), body).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A config import of an item type with a rule naming an unknown field is
/// refused; with a known one it imports, and an item that breaks it is
/// refused with the rule's message. Its own scratch database, because it
/// imports whole config sets.
#[tokio::test]
async fn config_import_refuses_a_type_and_an_item_that_break_their_rules() {
    use trovato_kernel::config_storage::DirectConfigStorage;
    use trovato_kernel::config_storage::yaml::import_config;

    let db = trovato_test_utils::ScratchDb::create("fr_config_import").await;
    let pool = db.pool();
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    let storage = DirectConfigStorage::new(pool.clone());

    let set = |label: &str, rule: Value, item: Option<(Uuid, &str, Value)>| {
        let dir = TempDir::new(label);
        // YAML is a superset of JSON: each file is written as JSON.
        let type_yaml = json!({
            "type": "fr_probe", "label": "Probe", "description": null, "has_title": true,
            "title_label": "Title", "plugin": "core",
            "settings": { "fields": note_fields(), "rules": [rule] }
        })
        .to_string();
        dir.write("item_type.fr_probe.yml", &type_yaml);
        if let Some((id, title, fields)) = item {
            let item_yaml = json!({
                "id": id, "type": "fr_probe", "title": title, "status": 1, "fields": fields
            })
            .to_string();
            dir.write(&format!("item.{id}.yml"), &item_yaml);
        }
        dir
    };
    let type_stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item_type WHERE type = 'fr_probe'")
            .fetch_one(pool)
            .await
            .unwrap()
    };

    let dir = set(
        "unknown",
        json!({ "at_least_one": ["title", "summary"] }),
        None,
    );
    let err = import_config(&storage, pool, &dir.0, false)
        .await
        .expect_err("a rule naming an unknown field must be refused");
    assert!(format!("{err:#}").contains("summary"), "{err:#}");
    assert_eq!(type_stored().await, 0, "the type was stored");

    let bad = Uuid::now_v7();
    let dir = set(
        "bad item",
        json!({ "at_least_one": ["title", "body"] }),
        Some((bad, "", json!({}))),
    );
    let err = import_config(&storage, pool, &dir.0, false)
        .await
        .expect_err("an item with neither must be refused");
    assert!(format!("{err:#}").contains(NEITHER), "{err:#}");

    let good = Uuid::now_v7();
    let dir = set(
        "good",
        json!({ "at_least_one": ["title", "body"] }),
        Some((good, "Titled", json!({}))),
    );
    import_config(&storage, pool, &dir.0, false)
        .await
        .expect("a type and an item that keep the rule import");
    assert_eq!(type_stored().await, 1);
}
