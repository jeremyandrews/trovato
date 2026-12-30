#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Field kinds a plugin declares (B314), driven through the real router and
//! the fixture plugin `plugins/trovato_field_kind_ref`, which declares
//! `trovato_field_kind_ref:point` (parts `lat`, `lon` and `label`) and
//! implements both optional taps.
//!
//! Two apps share the database: one booted with the fixture enabled, one
//! booted with it disabled (its status row says disabled, so the plugin never
//! loads), which is how a site that turns the plugin off looks.
//!
//! Requires Postgres + Redis and the fixture `.wasm` built into
//! `plugins/trovato_field_kind_ref/` (`./scripts/ci-build-plugins.sh`).

mod common;

use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test};
use serde_json::{Value, json};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

const PLUGIN: &str = "trovato_field_kind_ref";
const KIND: &str = "trovato_field_kind_ref:point";

struct Apps {
    on: TestApp,
    off: TestApp,
}

static APPS: OnceLock<Apps> = OnceLock::new();

fn build(extra_dir: std::path::PathBuf) -> TestApp {
    let handle = common::shared_runtime_handle();
    std::thread::spawn(move || {
        handle.block_on(TestApp::with_config(move |config| {
            config.plugins_dirs = vec![extra_dir];
        }))
    })
    .join()
    .expect("app init thread panicked")
}

/// The fixture enabled in one app and disabled in the other. The status row
/// is only read when an app boots, and it is removed again before the first
/// test runs, so no other test file ever sees it.
fn apps() -> &'static Apps {
    // Built on a thread of its own: a test calls this from inside the shared
    // runtime, which cannot be blocked on from there.
    APPS.get_or_init(|| {
        std::thread::spawn(build_apps)
            .join()
            .expect("app init thread panicked")
    })
}

/// The fixture's `plugin_status` row, which both apps read as they boot:
/// one copy of this file in another process setting it while this one boots
/// would give the "on" app a disabled plugin. Each test holds it shared once
/// both apps are built (a config import reads the row), so the other copy's
/// build, which marks the plugin disabled while it boots its "off" app, never
/// runs beside one.
static STATUS_TURN: common::SiteLock = common::SiteLock::new("plugin:trovato_field_kind_ref");

fn build_apps() -> Apps {
    let handle = common::shared_runtime_handle();
    handle.block_on(STATUS_TURN.hold_while(async {
        tokio::task::spawn_blocking(build_apps_in_turn)
            .await
            .expect("app init task panicked")
    }))
}

fn build_apps_in_turn() -> Apps {
    {
        let handle = common::shared_runtime_handle();
        let dir = common::plugin_copy::copy_with_manifest(PLUGIN, |manifest| manifest.to_string());
        let status = |enabled: bool| {
            handle.block_on(async {
                trovato_test_utils::env::load_dotenv();
                let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                common::ensure_database_migrated(&url).await;
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(2)
                    .connect(&url)
                    .await
                    .expect("connect for fixture setup");
                trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.107.0")
                    .await
                    .expect("install the fixture");
                if !enabled {
                    trovato_kernel::plugin::status::set_status(
                        &pool,
                        PLUGIN,
                        trovato_kernel::plugin::status::STATUS_DISABLED,
                    )
                    .await
                    .expect("disable the fixture");
                }
                pool.close().await;
            });
        };
        status(true);
        let on = build(dir.clone());
        status(false);
        let off = build(dir);
        handle.block_on(async {
            let _ = sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(PLUGIN)
                .execute(&on.db)
                .await;
        });
        Apps { on, off }
    }
}

/// A type with a single value and a multi value `point` field, removed with
/// the test, and the other app told about it.
async fn fresh_type(apps: &Apps) -> String {
    let name = format!("b314_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let fields = vec![
        FieldDefinition::new(
            "loc",
            FieldType::Plugin {
                kind: KIND.to_string(),
            },
        )
        .label("Location"),
        FieldDefinition::new(
            "stops",
            FieldType::Plugin {
                kind: KIND.to_string(),
            },
        )
        .label("Stops")
        .cardinality(-1),
    ];
    apps.on
        .state
        .content_types()
        .create(
            &name,
            "B314 probe",
            Some("plugin field kind fixture"),
            json!({ "fields": serde_json::to_value(&fields).unwrap() }),
        )
        .await
        .expect("create the fixture type");
    let _ = apps.off.state.content_types().reload_from_db().await;

    let pool = apps.on.db.clone();
    let machine_name = name.clone();
    let registries = [
        std::sync::Arc::clone(apps.on.state.content_types()),
        std::sync::Arc::clone(apps.off.state.content_types()),
    ];
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query(
            "DELETE FROM item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
        )
        .bind(&machine_name)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&machine_name)
            .execute(&pool)
            .await;
        for registry in registries {
            registry.invalidate(&machine_name);
        }
    });
    name
}

async fn admin(app: &TestApp, prefix: &str) -> String {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(
            &name,
            "correct-horse-battery-staple",
            &format!("{name}@test.local"),
        )
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    cookies
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

// --- A browser, as far as a form submission goes -------------------------

fn decode(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&#x2F;", "/")
        .replace("&#47;", "/")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The attributes of one start tag, `<name a="b" c>` (values decoded).
fn attributes(tag: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let body = tag.trim_start_matches('<');
    let mut rest = body[body.find(char::is_whitespace).unwrap_or(body.len())..].trim_start();
    while !rest.is_empty() && !rest.starts_with('>') && !rest.starts_with("/>") {
        let end = rest
            .find(|c: char| c == '=' || c.is_whitespace() || c == '>')
            .unwrap_or(rest.len());
        // A name is at least one character, so every pass moves on.
        let end = end.max(1);
        let name = rest[..end].to_ascii_lowercase();
        rest = &rest[end..];
        if let Some(after) = rest.strip_prefix('=') {
            let (quote, after) = match after.chars().next() {
                Some(q @ ('"' | '\'')) => (Some(q), &after[1..]),
                _ => (None, after),
            };
            let close = after
                .find(|c: char| quote.map_or(c.is_whitespace() || c == '>', |q| c == q))
                .unwrap_or(after.len());
            out.push((name, Some(decode(&after[..close]))));
            rest = after[close..]
                .strip_prefix(quote.unwrap_or('\0'))
                .unwrap_or(&after[close..])
                .trim_start();
        } else {
            out.push((name, None));
            rest = rest.trim_start();
        }
    }
    out
}

fn attr<'a>(attrs: &'a [(String, Option<String>)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_deref().unwrap_or(""))
}

/// The HTML `value sanitization algorithm` for the input types the forms use.
fn sanitize(input_type: &str, value: &str) -> String {
    match input_type {
        "number" => {
            if value.parse::<f64>().is_ok_and(f64::is_finite) {
                value.to_string()
            } else {
                String::new()
            }
        }
        "date" => {
            let b = value.as_bytes();
            let ok = value.len() == 10
                && b[4] == b'-'
                && b[7] == b'-'
                && value
                    .chars()
                    .enumerate()
                    .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
            if ok { value.to_string() } else { String::new() }
        }
        "email" => value.replace(['\r', '\n'], "").trim().to_string(),
        "hidden" => value.to_string(),
        _ => value.replace(['\r', '\n'], ""),
    }
}

/// What a browser posts for the `<form>` posting to `action`, unchanged:
/// every enabled named control, a checkbox only when checked, a select's
/// selected option or else its first, a textarea's text with one leading
/// newline dropped and its newlines sent as CRLF.
fn browser_submission(html: &str, action: &str) -> Vec<(String, String)> {
    let escaped = action.replace('/', "&#x2F;");
    let start = html
        .find(&format!("action=\"{action}\""))
        .or_else(|| html.find(&format!("action=\"{escaped}\"")))
        .unwrap_or_else(|| panic!("no form posting to {action}"));
    let start = html[..start].rfind("<form").unwrap();
    let end = start + html[start..].find("</form>").unwrap();
    let form = &html[start..end];

    let mut pairs = Vec::new();
    let mut at = 0;
    while let Some(lt) = form[at..].find('<') {
        let pos = at + lt;
        let close = pos + form[pos..].find('>').unwrap();
        let tag = &form[pos..=close];
        at = close + 1;
        let lower = tag.to_ascii_lowercase();
        let attrs = attributes(tag);
        let Some(name) = attr(&attrs, "name").map(str::to_string) else {
            continue;
        };
        if attr(&attrs, "disabled").is_some() {
            continue;
        }
        if lower.starts_with("<input") {
            let input_type = attr(&attrs, "type").unwrap_or("text").to_ascii_lowercase();
            let value = attr(&attrs, "value").unwrap_or("");
            match input_type.as_str() {
                "checkbox" | "radio" => {
                    if attr(&attrs, "checked").is_some() {
                        pairs.push((
                            name,
                            if value.is_empty() { "on" } else { value }.to_string(),
                        ));
                    }
                }
                "submit" | "button" | "file" => {}
                other => pairs.push((name, sanitize(other, value))),
            }
        } else if lower.starts_with("<textarea") {
            let text_end = at + form[at..].find("</textarea>").unwrap();
            let text = decode(&form[at..text_end]);
            let text = text.strip_prefix('\n').unwrap_or(&text);
            pairs.push((name, text.replace("\r\n", "\n").replace('\n', "\r\n")));
            at = text_end;
        } else if lower.starts_with("<select") {
            let select_end = at + form[at..].find("</select>").unwrap();
            let options = &form[at..select_end];
            let mut first = None;
            let mut chosen = None;
            let mut o = 0;
            while let Some(i) = options[o..].find("<option") {
                let p = o + i;
                let c = p + options[p..].find('>').unwrap();
                let oattrs = attributes(&options[p..=c]);
                let value = attr(&oattrs, "value").unwrap_or("").to_string();
                if first.is_none() {
                    first = Some(value.clone());
                }
                if attr(&oattrs, "selected").is_some() {
                    chosen = Some(value);
                }
                o = c + 1;
            }
            pairs.push((name, chosen.or(first).unwrap_or_default()));
            at = select_end;
        }
    }
    pairs
}

fn urlencode(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> String {
    let page = app
        .request_with_cookies(
            Request::builder().uri(uri).body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK, "GET {uri}");
    body_string(page).await
}

async fn post(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    content_type: &str,
    csrf: Option<&str>,
    body: String,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(token) = csrf {
        request = request.header("X-CSRF-Token", token);
    }
    let response = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

fn set(pairs: &mut Vec<(String, String)>, name: &str, value: &str) {
    pairs.retain(|(k, _)| k != name);
    pairs.push((name.to_string(), value.to_string()));
}

/// Submit the add form of `item_type` as a browser would, with `edits` set.
async fn add_through_form(
    app: &TestApp,
    cookies: &str,
    base: &str,
    item_type: &str,
    title: &str,
    edits: &[(&str, &str)],
) -> (StatusCode, String) {
    let uri = format!("{base}/{item_type}");
    let html = get(app, cookies, &uri).await;
    let mut pairs = browser_submission(&html, &uri);
    set(&mut pairs, "title", title);
    for (name, value) in edits {
        set(&mut pairs, name, value);
    }
    post(
        app,
        cookies,
        &uri,
        "application/x-www-form-urlencoded",
        None,
        urlencode(&pairs),
    )
    .await
}

/// A CSRF token for a JSON request, from the add page, as a client gets one.
async fn token_for(app: &TestApp, cookies: &str, uri: &str) -> String {
    let html = get(app, cookies, uri).await;
    browser_submission(&html, uri)
        .into_iter()
        .find(|(k, _)| k == "_token")
        .expect("the form carries a token")
        .1
}

async fn add_through_json(
    app: &TestApp,
    cookies: &str,
    item_type: &str,
    title: &str,
    fields: Value,
) -> (StatusCode, String) {
    let uri = format!("/item/add/{item_type}");
    let token = token_for(app, cookies, &uri).await;
    post(
        app,
        cookies,
        &uri,
        "application/json",
        Some(&token),
        json!({"title": title, "fields": fields}).to_string(),
    )
    .await
}

async fn item_id(app: &TestApp, item_type: &str, title: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM item WHERE type = $1 AND title = $2")
        .bind(item_type)
        .bind(title)
        .fetch_one(&app.db)
        .await
        .unwrap_or_else(|e| panic!("no item '{title}' was saved: {e}"))
}

async fn stored_text(app: &TestApp, id: Uuid) -> String {
    sqlx::query_scalar("SELECT fields::text FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn stored(app: &TestApp, id: Uuid) -> Value {
    serde_json::from_str(&stored_text(app, id).await).unwrap()
}

fn saved(status: StatusCode) -> bool {
    status.is_success() || status.is_redirection()
}

/// Save an item straight through the service, as the fixture's own users
/// would through any other write path, for the tests that start from stored
/// data.
async fn seed(app: &TestApp, item_type: &str, title: &str, fields: Value) -> Uuid {
    let created = app
        .state
        .items()
        .create(
            trovato_kernel::models::CreateItem {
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
            },
            &trovato_kernel::tap::UserContext::administrator(
                Uuid::nil(),
                vec!["administer site".to_string()],
            ),
        )
        .await
        .expect("seed the item");
    created.id
}

// --- the declaration --------------------------------------------------------

#[test]
fn the_plugin_declares_its_kind_and_the_add_field_form_offers_it() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let registered = apps.on.state.field_kinds().get(KIND).expect("declared");
        assert_eq!(registered.plugin, PLUGIN);
        assert_eq!(registered.kind.parts.len(), 3);
        assert!(apps.off.state.field_kinds().get(KIND).is_none());

        let item_type = fresh_type(apps).await;
        let cookies = admin(&apps.on, "b314decl").await;
        let page = get(
            &apps.on,
            &cookies,
            &format!("/admin/structure/types/{item_type}/fields"),
        )
        .await;
        assert!(page.contains(&format!("plugin:{KIND}")), "the option value");
        assert!(page.contains("Geographic point"), "the kind's label");
        assert!(page.contains(PLUGIN), "and its plugin");
        let off_cookies = admin(&apps.off, "b314declo").await;
        let page = get(
            &apps.off,
            &off_cookies,
            &format!("/admin/structure/types/{item_type}/fields"),
        )
        .await;
        assert!(!page.contains(&format!("plugin:{KIND}")));
    });
}

// --- writes -----------------------------------------------------------------

#[test]
fn the_admin_form_and_the_json_api_store_normalised_values() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314save").await;

        let (status, text) = add_through_form(
            app,
            &cookies,
            "/item/add",
            &item_type,
            "B314 form",
            &[
                ("loc_lat", "45.123456789"),
                ("loc_lon", "9.1"),
                ("loc_label", "Milan"),
                ("stops[0]_lat", "43.7"),
                ("stops[0]_lon", "10.4"),
                ("stops[1]_lat", "44"),
                ("stops[1]_lon", "11.25"),
            ],
        )
        .await;
        assert!(saved(status), "{status}: {text}");
        let id = item_id(app, &item_type, "B314 form").await;
        let fields = stored(app, id).await;
        assert_eq!(
            fields["loc"],
            json!({"lat": 45.123457, "lon": 9.1, "label": "Milan"}),
            "normalised to six decimals, the empty optional part omitted"
        );
        assert_eq!(
            fields["stops"],
            json!([{"lat": 43.7, "lon": 10.4}, {"lat": 44, "lon": 11.25}])
        );

        let (status, text) = add_through_json(
            app,
            &cookies,
            &item_type,
            "B314 json",
            json!({"loc": {"lat": 1.23456789, "lon": -2.5}, "stops": [{"lat": 3, "lon": 4}]}),
        )
        .await;
        assert!(saved(status), "{status}: {text}");
        let id = item_id(app, &item_type, "B314 json").await;
        let fields = stored(app, id).await;
        assert_eq!(fields["loc"], json!({"lat": 1.234568, "lon": -2.5}));
        let api: Value =
            serde_json::from_str(&get(app, &cookies, &format!("/api/v1/item/{id}")).await).unwrap();
        assert_eq!(api["fields"]["loc"], fields["loc"], "read back as stored");
    });
}

#[test]
fn a_refusal_shows_beside_the_right_input_and_in_the_api_body() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314refuse").await;

        let (status, page) = add_through_form(
            app,
            &cookies,
            "/admin/content/add",
            &item_type,
            "B314 refused",
            &[
                ("loc_lat", "95"),
                ("loc_lon", "9"),
                ("stops[0]_lat", "1"),
                ("stops[0]_lon", "200"),
            ],
        )
        .await;
        assert!(
            !status.is_redirection(),
            "a refused form is shown again, not saved: {status}"
        );
        let message = "Latitude must be between -90 and 90.";
        let at = page.find(message).expect("the latitude refusal is shown");
        let lat = page.find("name=\"loc_lat\"").expect("the latitude input");
        let lon = page.find("name=\"loc_lon\"").expect("the longitude input");
        assert!(
            lat.abs_diff(at) < lon.abs_diff(at),
            "the message sits nearer the latitude input than the longitude one"
        );
        assert!(page.contains("Longitude must be between -180 and 180."));
        assert!(page.contains("name=\"stops[0]_lon\""));
        assert!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item WHERE type = $1")
                .bind(&item_type)
                .fetch_one(&app.db)
                .await
                .unwrap()
                == 0,
            "nothing was saved"
        );

        let (status, body) = add_through_json(
            app,
            &cookies,
            &item_type,
            "B314 refused json",
            json!({"loc": {"lat": 95, "lon": 9}}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains(message), "{body}");
        assert!(body.contains("loc.lat"), "the part is named: {body}");

        // The structural check runs on what the plugin answers and on what a
        // client sent: an undeclared part and a wrong type are refused.
        let (status, body) = add_through_json(
            app,
            &cookies,
            &item_type,
            "B314 structure",
            json!({"loc": {"lat": "north", "lon": 9, "altitude": 3}}),
        )
        .await;
        assert!(!saved(status), "{status}: {body}");
        assert!(body.contains("Latitude must be a number"), "{body}");
        assert!(body.contains("altitude"), "{body}");

        // Valid input answered with an invalid value by the plugin is
        // refused too: nothing is stored.
        for label in ["null", "array", "extra"] {
            let (status, body) = add_through_json(
                app,
                &cookies,
                &item_type,
                "B314 plugin answer",
                json!({"loc": {"lat": 1, "lon": 2, "label": label}}),
            )
            .await;
            assert!(!saved(status), "{label}: {status}: {body}");
        }
        assert!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item WHERE type = $1")
                .bind(&item_type)
                .fetch_one(&app.db)
                .await
                .unwrap()
                == 0,
            "nothing was saved"
        );
    });
}

#[test]
fn the_item_page_shows_the_plugins_markup_sanitised() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314view").await;
        let id = seed(
            app,
            &item_type,
            "B314 view",
            json!({"loc": {"lat": 45.5, "lon": 9.25, "label": "Milan"}}),
        )
        .await;
        let page = get(app, &cookies, &format!("/item/{id}")).await;
        assert!(
            page.contains("<strong>Milan</strong>"),
            "the plugin's markup is shown"
        );
        assert!(page.contains("45.500000, 9.250000"));
        assert!(page.contains("Milan"));
        assert!(!page.contains("alert(1)"), "the script is gone");
        assert!(!page.contains("steal()"), "the handler is gone");
        assert!(
            !page.contains("Latitude:"),
            "the default display is not also shown"
        );
    });
}

#[test]
fn an_untouched_save_keeps_the_stored_bytes() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314round").await;
        let id = seed(
            app,
            &item_type,
            "B314 round trip",
            json!({
                "loc": {"lat": 45.5, "lon": 9, "label": "Milan"},
                "stops": [{"lat": 1.5, "lon": 2.25}, {"lat": 3, "lon": 4, "label": "x"}],
            }),
        )
        .await;
        let before = stored_text(app, id).await;
        let uri = format!("/item/{id}/edit");
        let html = get(app, &cookies, &uri).await;
        assert!(html.contains("name=\"stops[1]_label\""));
        let pairs = browser_submission(&html, &uri);
        let (status, text) = post(
            app,
            &cookies,
            &uri,
            "application/x-www-form-urlencoded",
            None,
            urlencode(&pairs),
        )
        .await;
        assert!(saved(status), "{status}: {text}");
        assert_eq!(stored_text(app, id).await, before, "byte for byte");

        // A change to one part writes that part and keeps the rest.
        let html = get(app, &cookies, &uri).await;
        let mut pairs = browser_submission(&html, &uri);
        set(&mut pairs, "stops[1]_lat", "5");
        let (status, text) = post(
            app,
            &cookies,
            &uri,
            "application/x-www-form-urlencoded",
            None,
            urlencode(&pairs),
        )
        .await;
        assert!(saved(status), "{status}: {text}");
        let fields = stored(app, id).await;
        assert_eq!(
            fields["stops"][1],
            json!({"lat": 5, "lon": 4, "label": "x"})
        );
        assert_eq!(fields["stops"][0], json!({"lat": 1.5, "lon": 2.25}));
        assert_eq!(
            fields["loc"],
            json!({"lat": 45.5, "lon": 9, "label": "Milan"})
        );
    });
}

// --- the plugin is not there ------------------------------------------------

#[test]
fn with_the_plugin_disabled_items_still_show_and_unchanged_saves_pass() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let item_type = fresh_type(apps).await;
        let id = seed(
            &apps.on,
            &item_type,
            "B314 disabled",
            json!({"loc": {"lat": 45.5, "lon": 9.25, "label": "<b>Milan</b>"}}),
        )
        .await;
        let app = &apps.off;
        let cookies = admin(app, "b314off").await;
        let page = get(app, &cookies, &format!("/item/{id}")).await;
        assert!(
            page.contains("Lat:") && page.contains("45.5"),
            "stored parts shown"
        );
        assert!(page.contains("&lt;b&gt;Milan"), "as escaped text");
        assert!(!page.contains("<b>Milan"));

        // Untouched: succeeds and leaves the stored bytes alone.
        let before = stored_text(app, id).await;
        let uri = format!("/item/{id}/edit");
        let html = get(app, &cookies, &uri).await;
        let pairs = browser_submission(&html, &uri);
        let (status, text) = post(
            app,
            &cookies,
            &uri,
            "application/x-www-form-urlencoded",
            None,
            urlencode(&pairs),
        )
        .await;
        assert!(saved(status), "{status}: {text}");
        assert_eq!(stored_text(app, id).await, before);

        // Changed: refused with a message naming the kind and its plugin.
        let token = token_for(app, &cookies, &uri).await;
        let (status, body) = post(
            app,
            &cookies,
            &uri,
            "application/json",
            Some(&token),
            json!({"fields": {"loc": {"lat": 1, "lon": 2}}}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body.contains(KIND) && body.contains(PLUGIN), "{body}");
        assert_eq!(stored_text(app, id).await, before, "nothing was written");

        // The same value sent back as stored passes.
        let token = token_for(app, &cookies, &uri).await;
        let (status, body) = post(
            app,
            &cookies,
            &uri,
            "application/json",
            Some(&token),
            json!({"fields": {"loc": stored(app, id).await["loc"]}}).to_string(),
        )
        .await;
        assert!(saved(status), "{status}: {body}");
    });
}

// --- failures in the plugin -------------------------------------------------

#[test]
fn a_validate_tap_that_traps_fails_the_write_closed() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314trap").await;
        for label in ["trap", "short"] {
            let (status, body) = add_through_json(
                app,
                &cookies,
                &item_type,
                &format!("B314 {label}"),
                json!({"loc": {"lat": 1, "lon": 2, "label": label}}),
            )
            .await;
            assert!(!saved(status), "{label}: {status} {body}");
            assert!(body.contains("could not be checked"), "{label}: {body}");
            assert!(!body.contains("panicked"), "no plugin internals: {body}");
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(count, 0, "nothing was stored");
    });
}

#[test]
fn a_validate_tap_that_runs_past_its_budget_fails_the_write_closed() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314spin").await;
        let (status, body) = add_through_json(
            app,
            &cookies,
            &item_type,
            "B314 spin",
            json!({"loc": {"lat": 1, "lon": 2, "label": "spin"}}),
        )
        .await;
        assert!(!saved(status), "{status} {body}");
        assert!(body.contains("could not be checked"), "{body}");
    });
}

/// A call that burned all its fuel takes none from the next: the plugin
/// answers a good value as ever, and a second endless call ends like the first
/// (B365).
#[test]
fn a_plugin_that_ran_out_of_fuel_has_all_of_it_at_the_next_call() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b365fuel").await;
        for (label, stored) in [("spin", false), ("Milan", true), ("spin", false)] {
            let (status, body) = add_through_json(
                app,
                &cookies,
                &item_type,
                &format!("B365 {label}"),
                json!({"loc": {"lat": 1, "lon": 2, "label": label}}),
            )
            .await;
            assert_eq!(saved(status), stored, "{label}: {status} {body}");
        }
    });
}

#[test]
fn a_render_tap_that_fails_falls_back_to_the_default_display() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let cookies = admin(app, "b314broken").await;
        // `broken`: the plugin answers the wrong number of fragments; `rtrap`:
        // it traps. Either way the item page shows the default display.
        for label in ["broken", "rtrap"] {
            let id = seed(
                app,
                &item_type,
                &format!("B314 render {label}"),
                json!({"loc": {"lat": 45.5, "lon": 9.25, "label": label}}),
            )
            .await;
            let page = get(app, &cookies, &format!("/item/{id}")).await;
            assert!(
                !page.contains("45.500000, 9.250000"),
                "{label}: the plugin's answer is dropped"
            );
            assert!(
                page.contains("Latitude:") && page.contains("45.5"),
                "{label}: default display"
            );
            assert!(page.contains("Longitude:"));
        }
    });
}

// --- import and config ------------------------------------------------------

fn item_line(id: Uuid, item_type: &str, author: Uuid, fields: Value) -> String {
    format!(
        "{}\n",
        json!({
            "type": "item", "id": id, "item_type": item_type, "title": "B314 import",
            "author_id": author, "created": 1_767_225_600i64, "changed": 1_767_225_600i64,
            "fields": fields,
        })
    )
}

async fn author(app: &TestApp) -> Uuid {
    let name = common::username("b314import");
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

#[test]
fn trovato_import_checks_and_normalises_values_of_the_kind() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let writer = author(app).await;

        let good = Uuid::now_v7();
        let line = item_line(
            good,
            &item_type,
            writer,
            json!({"loc": {"lat": 10.1234567, "lon": 20}}),
        );
        trovato_kernel::import::import(&app.state, line.as_bytes(), false)
            .await
            .expect("a good value imports");
        assert_eq!(
            stored(app, good).await["loc"],
            json!({"lat": 10.123457, "lon": 20})
        );

        let bad = item_line(
            Uuid::now_v7(),
            &item_type,
            writer,
            json!({"loc": {"lat": 99, "lon": 20}}),
        );
        let err = trovato_kernel::import::import(&app.state, bad.as_bytes(), false)
            .await
            .expect_err("a latitude off the globe is refused");
        assert!(
            format!("{err:#}").contains("Latitude must be between"),
            "{err:#}"
        );
    });
}

#[test]
fn trovato_import_refuses_a_kind_whose_plugin_is_disabled() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let item_type = fresh_type(apps).await;
        let app = &apps.off;
        let writer = author(app).await;
        let line = item_line(
            Uuid::now_v7(),
            &item_type,
            writer,
            json!({"loc": {"lat": 10, "lon": 20}}),
        );
        let err = trovato_kernel::import::import(&app.state, line.as_bytes(), false)
            .await
            .expect_err("refused");
        let text = format!("{err:#}");
        assert!(text.contains(KIND) && text.contains(PLUGIN), "{text}");
    });
}

/// Export the fixture type and one item, import them again, and check the
/// value came back as it was; then the same files against the app that has
/// the plugin disabled.
#[test]
fn a_config_export_then_import_round_trips_and_a_disabled_plugin_refuses() {
    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        let id = seed(
            app,
            &item_type,
            "B314 config",
            json!({"loc": {"lat": 45.5, "lon": 9.25, "label": "Milan"}, "stops": [{"lat": 1, "lon": 2}]}),
        )
        .await;
        let before = stored_text(app, id).await;
        let dir = std::env::temp_dir().join(format!("b314_config_{}", Uuid::now_v7().simple()));
        let cleanup_dir = dir.clone();
        common::defer_cleanup(move || async move {
            let _ = std::fs::remove_dir_all(cleanup_dir);
        });

        trovato_kernel::config_storage::yaml::export_config(
            app.config_storage().as_ref(),
            &app.db,
            &dir,
            true,
        )
        .await
        .expect("export");

        // Only this test's type and item are imported again.
        let keep = |name: &str| name.contains(&item_type) || name.contains(&id.to_string());
        let mut kept = 0;
        for entry in walk(&dir) {
            let name = entry.to_string_lossy().to_string();
            if entry.is_file() && !keep(&name) {
                std::fs::remove_file(&entry).unwrap();
            } else if entry.is_file() {
                kept += 1;
            }
        }
        assert!(kept >= 2, "the type and the item were exported: {kept}");

        sqlx::query("UPDATE item SET fields = '{}'::jsonb WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        trovato_kernel::config_storage::yaml::import_config(
            app.config_storage().as_ref(),
            &app.db,
            &dir,
            false,
        )
        .await
        .expect("import with the plugin enabled");
        assert_eq!(
            stored(app, id).await,
            serde_json::from_str::<Value>(&before).unwrap()
        );

        let err = trovato_kernel::config_storage::yaml::import_config(
            apps.off.config_storage().as_ref(),
            &apps.off.db,
            &dir,
            false,
        )
        .await;
        let text = match err {
            Ok(result) => format!("imported: {:?}", result.counts),
            Err(e) => format!("{e:#}"),
        };
        assert!(
            text.contains(KIND) && text.contains(PLUGIN),
            "refused: {text}"
        );
    });
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

// --- gather -----------------------------------------------------------------

/// A Gather condition on `fields.<name>.<part>` reads into the stored object,
/// so it works for a single value field. (A multi value field stores an
/// array, which that path does not reach: documented as not supported.)
#[test]
fn a_gather_condition_on_a_part_of_a_single_value_field_works() {
    use std::collections::HashMap;
    use trovato_kernel::gather::{
        DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
        QueryDefinition, QueryDisplay, QueryFilter,
    };
    use trovato_kernel::models::stage::LIVE_STAGE_ID;

    run_test(async {
        let apps = apps();
        STATUS_TURN.hold_shared().await;
        let app = &apps.on;
        let item_type = fresh_type(apps).await;
        seed(
            app,
            &item_type,
            "B314 gather milan",
            json!({"loc": {"lat": 45.5, "lon": 9.2, "label": "Milan"}}),
        )
        .await;
        seed(
            app,
            &item_type,
            "B314 gather pisa",
            json!({"loc": {"lat": 43.7, "lon": 10.4, "label": "Pisa"}}),
        )
        .await;

        let definition = QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(item_type.clone()),
            filters: vec![QueryFilter {
                table_alias: None,
                field: "fields.loc.label".to_string(),
                operator: FilterOperator::Equals,
                value: FilterValue::String("Milan".to_string()),
                exposed: false,
                exposed_label: None,
                widget: Default::default(),
            }],
            stage_aware: true,
            ..Default::default()
        };
        let display = QueryDisplay {
            format: DisplayFormat::Table,
            items_per_page: Some(50),
            pager: PagerConfig {
                enabled: true,
                style: PagerStyle::Full,
                show_count: true,
                zero_based: false,
            },
            empty_text: None,
            header: None,
            footer: None,
            canonical_url: None,
            routes: Vec::new(),
            feed: None,
            layout: Default::default(),
        };
        let context = QueryContext {
            current_user_id: None,
            viewer: Some(trovato_kernel::tap::UserContext::administrator(
                Uuid::nil(),
                vec!["administer site".to_string()],
            )),
            url_args: HashMap::new(),
            language: None,
            ..Default::default()
        };
        let result = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &display,
                1,
                HashMap::new(),
                LIVE_STAGE_ID,
                &context,
            )
            .await
            .expect("gather executes");
        let titles: Vec<&str> = result
            .items
            .iter()
            .filter_map(|v| v.get("title").and_then(Value::as_str))
            .collect();
        assert_eq!(titles, vec!["B314 gather milan"]);
    });
}
