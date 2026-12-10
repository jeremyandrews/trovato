#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Field constraints, judged once for every write (design "Everything is an
//! item", part 1).
//!
//! A field's `settings.constraints` (`min_length`, `max_length`, `min`,
//! `max`, `pattern`, `allowed_values`) and its `required` flag are judged by
//! one function that every way an item is written reaches: the admin item
//! form, the JSON API, MCP `item_create`, plugin `save-item`, `trovato
//! import` and config import. Each refuses the same value with the same field,
//! code and message. Before this, `required` was judged by the HTML form and
//! by `trovato import` only, and no other constraint existed: the JSON API,
//! MCP and plugins stored an over long value and an item missing a required
//! one.
//!
//! An update judges only the fields it changes, so an item stored before a
//! constraint stays editable while the edit leaves the bad value alone; and an
//! update is judged again against the row it locked, not the cached copy it
//! read first.
//!
//! The type is built from JSON, the shape a type's `settings` stores, so this
//! file compiles against a kernel that does not know constraints yet.
//!
//! Requires Postgres + Redis.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::host;
use trovato_kernel::models::UpdateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::plugin::limits::ResourceLimits;
use trovato_kernel::plugin::{DbPolicy, PluginState};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_kernel::tools::{Channel, Mode, Principal, ToolError};
use uuid::Uuid;
use wasmtime::{Engine, Linker, Module, Store};

/// `host_errors::ERR_ITEM_INVALID_FIELDS`.
const ERR_ITEM_INVALID_FIELDS: i32 = -65;

/// The refusal of `code` = `toolong`, whichever way it is written.
const TOO_LONG: &str = "Code must be at most 5 characters.";

/// The field definitions of the probe type: `code` (at most 5 lowercase
/// letters), `rank` (at least 1) and a required `name`.
fn probe_fields() -> Value {
    json!([
        { "field_name": "code", "field_type": { "Text": { "max_length": null } },
          "label": "Code",
          "settings": { "constraints": { "max_length": 5, "pattern": "^[a-z]+$" } } },
        { "field_name": "rank", "field_type": "Integer", "label": "Rank",
          "settings": { "constraints": { "min": 1 } } },
        { "field_name": "name", "field_type": { "Text": { "max_length": null } },
          "label": "Name", "required": true }
    ])
}

/// A probe type of its own, removed with every item of it when the test ends.
async fn probe_type(app: &TestApp) -> String {
    let name = format!("fc_{}", &Uuid::now_v7().simple().to_string()[20..]);
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, 'field constraints probe', true, 'Title', 'core', '{}')",
    )
    .bind(&name)
    .execute(&app.db)
    .await
    .expect("seed type");
    app.cleanup_content_type_on_exit(&name);
    let pool = app.db.clone();
    let item_type = name.clone();
    common::defer_cleanup(move || async move {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
        for id in ids {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{id}"))
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        }
    });
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": probe_fields() }))
        .await
        .expect("register type");
    name
}

/// An administrator, signed in, deleted again when the test ends.
async fn admin_session(app: &TestApp, prefix: &str) -> (Uuid, String, String) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(&name, "fc-test-password-1", &format!("{name}@test.local"))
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

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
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

async fn count_titled(app: &TestApp, title: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE title = $1")
        .bind(title)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// POST JSON to an item route (`/item/add/{type}` or `/item/{id}/edit`), with
/// the CSRF token the matching form page hands out.
async fn json_write(
    app: &TestApp,
    cookies: &str,
    bucket: &str,
    form_path: &str,
    post_path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, html) = get_as(app, form_path, cookies, bucket).await;
    assert_eq!(status, StatusCode::OK, "{html}");
    let csrf = input_value(&html, "_token").expect("csrf token");
    let response = app
        .request_with_cookies(
            Request::post(post_path)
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
            (
                d["field"].as_str().unwrap_or_default().to_string(),
                d["code"].as_str().unwrap_or_default().to_string(),
                d["message"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn detail(field: &str, code: &str, message: &str) -> (String, String, String) {
    (field.to_string(), code.to_string(), message.to_string())
}

// =============================================================================
// Plugin `save-item`, driven through the real kernel linker
// =============================================================================

/// A WAT probe that calls `item-api` `save-item` with a JSON argument.
fn save_item_probe(payload: &str) -> String {
    let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
    let len = payload.len();
    format!(
        r#"
(module
  (import "trovato:kernel/item-api" "save-item"
    (func $call (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 8)
  (data (i32.const 0) "{escaped}")
  (func (export "run") (result i32)
    (call $call (i32.const 0) (i32.const {len}) (i32.const 8192) (i32.const 16384))))
"#
    )
}

/// Run `save-item` as an administrator's plugin with the app's item service;
/// the host's answer code.
async fn plugin_save_item(app: &TestApp, payload: &str) -> i32 {
    let engine = Engine::new(&wasmtime::Config::new()).unwrap();
    let mut linker: Linker<PluginState> = Linker::new(&engine);
    host::register_all(&mut linker).expect("register host functions");
    let module =
        Module::new(&engine, save_item_probe(payload)).expect("compile save-item probe WAT");
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new());
    let items: &Arc<trovato_kernel::content::ItemService> = app.state.items();
    services.set_item_service(items);
    let state = PluginState::with_db_policy(
        RequestState::new(admin(), services),
        "field_constraints_probe".to_string(),
        Arc::new(DbPolicy::default()),
        ResourceLimits::default(),
    );
    let mut store = Store::new(&engine, state);
    let instance = linker
        .instantiate_async(&mut store, &module)
        .await
        .expect("module instantiates against the kernel linker");
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")
        .expect("module exports run");
    run.call_async(&mut store, ()).await.expect("run completes")
}

// =============================================================================
// The same bad value through every write path
// =============================================================================

/// `code` = `toolong` is refused with `max_length` and the same message
/// through the admin form, the JSON API, MCP, plugin `save-item` and
/// `trovato import`. On `main` before constraints, the JSON API, MCP and the
/// plugin stored it.
#[test]
fn the_same_bad_value_is_refused_the_same_way_on_every_path() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (admin_id, admin_name, cookies) = admin_session(app, "fc-paths").await;
        let marker = Uuid::now_v7().simple().to_string();

        // The admin item form: the message beside the field, nothing stored.
        let title = format!("fc form {marker}");
        let (status, html) = get_as(
            app,
            &format!("/admin/content/add/{item_type}"),
            &cookies,
            &admin_name,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let body = format!(
            "_token={}&_form_build_id={}&title={}&code=toolong&rank=3&name=Ada",
            urlencoding::encode(&input_value(&html, "_token").unwrap()),
            urlencoding::encode(&input_value(&html, "_form_build_id").unwrap()),
            urlencoding::encode(&title),
        );
        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/add/{item_type}"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", test_ip_for(&admin_name))
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let html = body_string(response).await;
        assert!(!status.is_redirection(), "the form must not save toolong");
        assert!(html.contains(TOO_LONG), "{html}");
        assert_eq!(count_titled(app, &title).await, 0, "form stored it");

        // The JSON API: 422 with the field, its code and the message.
        let title = format!("fc api {marker}");
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &format!("/item/add/{item_type}"),
            &format!("/item/add/{item_type}"),
            json!({ "title": title, "status": 1,
                    "fields": { "code": "toolong", "rank": 3, "name": "Ada" } }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(details(&body), vec![detail("code", "max_length", TOO_LONG)]);
        assert_eq!(count_titled(app, &title).await, 0, "JSON API stored it");

        // MCP `item_create`: a tool error naming the field, not an internal one.
        // The MCP server answers the `ToolError` the tool returns
        // (`trovato_mcp::server::call_named`), but stores every MCP write as a
        // proposal a person applies (`proposals::runs_directly`), which runs
        // the same tool; a channel that runs it at once gives its answer here.
        let title = format!("fc mcp {marker}");
        let refused = trovato_kernel::tools::invoke(
            &app.state,
            &Principal::session(admin_id),
            Channel::Api,
            "item_create",
            json!({ "content_type": item_type, "title": title, "status": 1,
                    "fields": { "code": "toolong", "rank": 3, "name": "Ada" } }),
            Mode::Execute,
        )
        .await
        .map(|out| out.into_value());
        assert_eq!(count_titled(app, &title).await, 0, "MCP stored it");
        match refused {
            Err(ToolError::InvalidInput { pointer, message }) => {
                assert_eq!(pointer, "/fields/code", "{message}");
                assert!(message.contains("max_length"), "{message}");
                assert!(message.contains(TOO_LONG), "{message}");
            }
            other => panic!("MCP must answer an invalid input naming the field: {other:?}"),
        }

        // Plugin `save-item`: ERR_ITEM_INVALID_FIELDS, nothing stored.
        let title = format!("fc plugin {marker}");
        let code = plugin_save_item(
            app,
            &json!({ "type": item_type, "title": title, "status": 1,
                     "fields": { "code": "toolong", "rank": 3, "name": "Ada" } })
            .to_string(),
        )
        .await;
        assert_eq!(count_titled(app, &title).await, 0, "save-item stored it");
        assert_eq!(code, ERR_ITEM_INVALID_FIELDS);

        // `trovato import`: the line refused with the same message.
        let title = format!("fc import {marker}");
        let id = Uuid::now_v7();
        let line = json!({
            "type": "item", "id": id, "item_type": item_type, "title": title,
            "author_id": admin_id, "created": 1_700_000_000, "changed": 1_700_000_000,
            "fields": { "code": "toolong", "rank": 3, "name": "Ada" }
        });
        let result =
            trovato_kernel::import::import(&app.state, format!("{line}\n").as_bytes(), false).await;
        assert_eq!(count_titled(app, &title).await, 0, "import stored it");
        let err = result.expect_err("import must refuse toolong");
        assert!(format!("{err:#}").contains(TOO_LONG), "{err:#}");

        // A value within the constraints saves through the JSON API.
        let title = format!("fc api ok {marker}");
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &format!("/item/add/{item_type}"),
            &format!("/item/add/{item_type}"),
            json!({ "title": title, "status": 1,
                    "fields": { "code": "ok", "rank": 1, "name": "Ada" } }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(count_titled(app, &title).await, 1);
    });
}

/// `rank` 0 is refused with `min`, `code` `ABC` with `pattern`, and a create
/// without the required `name` with `required`, through the JSON API.
#[test]
fn the_json_api_refuses_min_pattern_and_required() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (_, admin_name, cookies) = admin_session(app, "fc-api").await;
        let marker = Uuid::now_v7().simple().to_string();
        let add = format!("/item/add/{item_type}");

        let cases = [
            (
                json!({ "code": "ok", "rank": 0, "name": "Ada" }),
                detail("rank", "min", "Rank must be at least 1."),
            ),
            (
                json!({ "code": "ABC", "rank": 1, "name": "Ada" }),
                detail("code", "pattern", "Code is not in the required format."),
            ),
            (
                json!({ "code": "ok", "rank": 1 }),
                detail("name", "required", "Name is required."),
            ),
        ];
        for (n, (fields, expected)) in cases.into_iter().enumerate() {
            let title = format!("fc api case {n} {marker}");
            let (status, body) = json_write(
                app,
                &cookies,
                &admin_name,
                &add,
                &add,
                json!({ "title": title, "status": 1, "fields": fields }),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{fields}: {body}");
            assert_eq!(details(&body), vec![expected], "{fields}");
            assert_eq!(count_titled(app, &title).await, 0, "{fields} was stored");
        }
    });
}

// =============================================================================
// Updates
// =============================================================================

/// Store an item of `item_type` with `fields` directly, as a row saved before
/// its constraints were set.
async fn seed_item(app: &TestApp, item_type: &str, fields: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, fields) \
         VALUES ($1, $2, $3, 1, $4, 1, 1, $5, $6)",
    )
    .bind(id)
    .bind(item_type)
    .bind(format!("fc legacy {id}"))
    .bind(Uuid::nil())
    .bind(LIVE_STAGE_ID)
    .bind(fields)
    .execute(&app.db)
    .await
    .expect("seed item");
    id
}

async fn stored_fields(app: &TestApp, id: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// An item stored with `code` = `toolong` before the constraint existed stays
/// editable: a JSON API update that changes only `rank` saves.
#[test]
fn an_update_that_leaves_an_invalid_legacy_value_alone_saves() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let (_, admin_name, cookies) = admin_session(app, "fc-legacy").await;
        let id = seed_item(
            app,
            &item_type,
            json!({ "code": "toolong", "rank": 2, "name": "Ada" }),
        )
        .await;

        let edit = format!("/item/{id}/edit");
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &edit,
            &edit,
            json!({ "fields": { "code": "toolong", "rank": 3, "name": "Ada" } }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let fields = stored_fields(app, id).await;
        assert_eq!(fields["rank"], json!(3), "{fields}");
        assert_eq!(fields["code"], json!("toolong"), "{fields}");

        // Changing the bad value itself is judged.
        let (status, body) = json_write(
            app,
            &cookies,
            &admin_name,
            &edit,
            &edit,
            json!({ "fields": { "code": "toolonger", "rank": 3, "name": "Ada" } }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(details(&body), vec![detail("code", "max_length", TOO_LONG)]);
    });
}

/// The update is judged again against the row it locked: the cached copy
/// says `code` is `toolong` already (so the first check sees no change), the
/// row says `ok`, and writing `toolong` is a change that is refused.
#[test]
fn an_update_is_judged_again_against_the_locked_row() {
    run_test(async {
        let app = shared_app().await;
        let item_type = probe_type(app).await;
        let id = seed_item(
            app,
            &item_type,
            json!({ "code": "toolong", "rank": 2, "name": "Ada" }),
        )
        .await;
        let items = app.state.items();

        // The cache holds the stored copy.
        let cached = items.load(id).await.unwrap().expect("item loads");
        assert_eq!(cached.fields["code"], json!("toolong"));

        // The row changes under the cache.
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(id)
            .bind(json!({ "code": "ok", "rank": 2, "name": "Ada" }))
            .execute(&app.db)
            .await
            .unwrap();
        let still = items.load(id).await.unwrap().expect("item loads");
        assert_eq!(
            still.fields["code"],
            json!("toolong"),
            "the premise: the cache was not told"
        );

        let result = items
            .update(
                id,
                UpdateItem {
                    author_id: None,
                    created: None,
                    stage_id: None,
                    title: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(json!({ "code": "toolong", "rank": 2, "name": "Ada" })),
                    log: None,
                },
                &admin(),
            )
            .await;
        let fields = stored_fields(app, id).await;
        assert_eq!(
            fields["code"],
            json!("ok"),
            "the locked row was overwritten"
        );
        let err = result.expect_err("toolong over ok must be refused");
        let invalid = err
            .downcast_ref::<InvalidFieldValues>()
            .unwrap_or_else(|| panic!("refused as invalid field values: {err:#}"));
        assert_eq!(invalid.0.len(), 1, "{invalid:?}");
        assert_eq!(invalid.0[0].field, "code");
        assert_eq!(invalid.0[0].message, TOO_LONG);
        assert!(
            format!("{invalid:?}").contains("\"max_length\""),
            "refused with code max_length: {invalid:?}"
        );
        items.invalidate(id);
    });
}

// =============================================================================
// Config import
// =============================================================================

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("trovato_fc_{label}_{}", Uuid::now_v7().simple()));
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

/// A config import of an item with `code` = `toolong` is refused with the
/// same message; one within the constraints imports. Its own scratch
/// database, because it imports whole config sets.
#[tokio::test]
async fn config_import_refuses_the_same_value_with_the_same_message() {
    use trovato_kernel::config_storage::DirectConfigStorage;
    use trovato_kernel::config_storage::yaml::import_config;

    let db = trovato_test_utils::ScratchDb::create("fc_config_import").await;
    let pool = db.pool();
    trovato_kernel::db::run_migrations(pool).await.unwrap();
    let storage = DirectConfigStorage::new(pool.clone());

    let set = |label: &str, id: Uuid, code: &str| {
        let dir = TempDir::new(label);
        // YAML is a superset of JSON: each file is written as JSON.
        let type_yaml = json!({
            "type": "fc_probe", "label": "Probe", "description": null, "has_title": true,
            "title_label": "Title", "plugin": "core",
            "settings": { "fields": probe_fields() }
        })
        .to_string();
        dir.write("item_type.fc_probe.yml", &type_yaml);
        let item_yaml = json!({
            "id": id, "type": "fc_probe", "title": "Imported", "status": 1,
            "fields": { "code": code, "rank": 2, "name": "Ada" }
        })
        .to_string();
        dir.write(&format!("item.{id}.yml"), &item_yaml);
        dir
    };
    let stored = |id: Uuid| async move {
        sqlx::query_scalar::<_, Value>("SELECT fields FROM item WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await
            .unwrap()
    };

    let bad = Uuid::now_v7();
    let dir = set("bad", bad, "toolong");
    let err = import_config(&storage, pool, &dir.0, false)
        .await
        .expect_err("toolong must be refused");
    assert!(format!("{err:#}").contains(TOO_LONG), "{err:#}");
    assert!(stored(bad).await.is_none(), "nothing was stored");

    let good = Uuid::now_v7();
    let dir = set("good", good, "ok");
    import_config(&storage, pool, &dir.0, false)
        .await
        .expect("a value within the constraints imports");
    assert_eq!(stored(good).await.unwrap()["code"], json!("ok"));
}
