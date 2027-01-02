#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every content and profile form goes through one pipeline (B71 Part 3).
//!
//! Before B71 no route called `FormService::build` or `process`: the item
//! forms, the admin content form and the profile form were hand built HTML, so
//! `tap_form_alter`, `tap_form_validate` and `tap_form_submit` never ran for
//! them. `FormService::build` also handed every plugin the same original form
//! and kept the last answer, so two alterations could not compose.
//!
//! These drive the real router with two fixture plugins,
//! `plugins/test_form_taps` (alter, validate, submit) and
//! `plugins/test_form_taps_b` (an alter that only acts on what the first one
//! added), plus `trovato_ai`, whose AI Assist buttons arrive the same way. All
//! three are `default_enabled = false`, so this file installs them and builds
//! its own `TestApp`, and puts their status back on the way out.
//!
//! Requires Postgres + Redis and the fixture `.wasm` files built into
//! `plugins/`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use serde_json::{Value, json};
use uuid::Uuid;

const FIXTURES: [&str; 2] = ["test_form_taps", "test_form_taps_b"];
const AI: &str = "trovato_ai";
/// The plugin serving a form through `ApiResponse::form` (B83b).
const PLUGIN_FORMS: &str = "test_plugin_api";
const PROBE: &str = "b71_alter_probe";
const BLOCKS: &str = "b71_blocks_probe";
const WHEN: &str = "b71_when_probe";
const REF_TARGET: &str = "b71_ref_target";
const REF_PROBE: &str = "b71_ref_probe";
const ALTERED: &str = "Altered by test_form_taps";
const COMPOSED: &str = "test_form_taps_b saw test_form_taps";
const REFUSED: &str = "The probe refuses this note.";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("form pipeline fixture app init thread panicked")
    })
}

/// A build installs the plugins, loads them and puts their status back, all
/// inside each one's status turn: neither a copy of this target nor another
/// target that uses `test_plugin_api` switches one off in between, and none is
/// left on for another test binary to load.
async fn build_app() -> TestApp {
    let [first, second] = FIXTURES;
    common::plugin_turns::in_plugin_status_turns_put_back(
        &[first, second, AI, PLUGIN_FORMS],
        build_app_in_turn(),
    )
    .await
}

async fn build_app_in_turn() -> TestApp {
    trovato_test_utils::env::load_dotenv();

    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    for plugin in FIXTURES.iter().chain([AI, PLUGIN_FORMS].iter()) {
        trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{plugin}': {e:#}"));
    }
    pool.close().await;

    // The enabled plugin set is resolved when the state is built, so the
    // fixtures must be installed first. See `plugin_api_test.rs`.
    let app = TestApp::with_config(|config| {
        config.encryption_key = Some([7; 32].into());
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;
    ensure_types(&app).await;
    app
}

/// The fixture plugin's refusal list (`b83b_refuse_forms`) and its submit
/// counter are network-wide: a test that refuses a form, or counts submits,
/// holds this alone, and every other test holds it shared, so no copy of any
/// test sees a refusal or a count it did not make.
static REFUSALS: common::SiteLock = common::SiteLock::new("form_pipeline_refusals");

/// Run one test against the fixture app.
fn run<F, Fut>(test: F)
where
    F: FnOnce(&'static TestApp) -> Fut + Send,
    Fut: std::future::Future<Output = ()> + Send,
{
    common::run_test(async {
        let app = app();
        REFUSALS.hold_shared().await;
        test(app).await;
    });
}

/// [`run`] for a test that refuses forms or counts submits: nothing else runs
/// beside it, in this process or the other.
fn run_refusing<F, Fut>(test: F)
where
    F: FnOnce(&'static TestApp) -> Fut + Send,
    Fut: std::future::Future<Output = ()> + Send,
{
    common::run_test(async {
        let app = app();
        REFUSALS.hold().await;
        test(app).await;
    });
}

/// The probe type the fixture alters (a note and an unlimited tag list) and a
/// type with a Blocks field.
async fn ensure_types(app: &TestApp) {
    use trovato_sdk::types::{FieldDefinition, FieldType};

    let types = [
        (
            PROBE,
            "B71 Alter Probe",
            vec![
                FieldDefinition::new("field_note", FieldType::Text { max_length: None })
                    .label("Note"),
                FieldDefinition::new("field_tags", FieldType::Text { max_length: None })
                    .label("Tags")
                    .cardinality(-1),
            ],
        ),
        (
            BLOCKS,
            "B71 Blocks Probe",
            vec![FieldDefinition::new("field_body", FieldType::Blocks).label("Body")],
        ),
        (
            WHEN,
            "B71 Conditional Probe",
            vec![
                FieldDefinition::new("field_online", FieldType::Boolean).label("Online"),
                FieldDefinition::new("field_url", FieldType::Text { max_length: None })
                    .label("Stream URL")
                    .required()
                    .visible_when("field_online", "1"),
            ],
        ),
        (REF_TARGET, "B71 Reference Target", vec![]),
        (
            REF_PROBE,
            "B71 Reference Probe",
            vec![
                FieldDefinition::new(
                    "field_ref",
                    FieldType::RecordReference(REF_TARGET.to_string()),
                )
                .label("Related"),
            ],
        ),
    ];
    for (machine, label, fields) in types {
        let settings = json!({ "fields": serde_json::to_value(&fields).unwrap() });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $2, '', true, 'Title', 'b71_test', $3) \
             ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
        )
        .bind(machine)
        .bind(label)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(machine, label, None, settings)
            .await
            .ok();
    }
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), common::GRID_BODY_CAP)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// Pull an input's value out of rendered HTML.
fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// The token and build id a browser posts back.
fn form_tokens(html: &str) -> String {
    let token = input_value(html, "_token").expect("the form carries a CSRF token");
    let build = input_value(html, "_form_build_id").expect("the form carries a build id");
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&token),
        urlencoding::encode(&build)
    )
}

/// GET a page as HTML, with Tera's escaped `/` (`&#x2F;`) read back as the
/// browser reads it, so a URL can be matched as written.
async fn get_page(app: &TestApp, cookies: &str, uri: &str) -> String {
    let page = app
        .request_with_cookies(
            Request::builder().uri(uri).body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK, "GET {uri}");
    body_string(page).await.replace("&#x2F;", "/")
}

/// The `<form …>…</form>` part of a page.
fn form_markup(html: &str) -> &str {
    let start = html.find("<form").expect("the page has a form");
    let end = html[start..].find("</form>").expect("the form is closed") + start;
    &html[start..end]
}

async fn post_form(app: &TestApp, cookies: &str, uri: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

async fn seed_item(app: &TestApp, item_type: &str, author: Uuid, fields: Value) -> Uuid {
    seed_titled(app, item_type, author, "Pipeline probe", fields, None).await
}

async fn seed_titled(
    app: &TestApp,
    item_type: &str,
    author: Uuid,
    title: &str,
    fields: Value,
    stage_id: Option<Uuid>,
) -> Uuid {
    // Seeding, not under test: the administrator may create on any stage,
    // which a permission list alone may not since B69.
    let user = trovato_kernel::tap::UserContext::administrator(author, vec![]);
    app.state
        .items()
        .create(
            trovato_kernel::models::CreateItem {
                item_type: item_type.to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(fields),
                stage_id,
                language: None,
                log: None,
            },
            &user,
        )
        .await
        .expect("seed item")
        .id
}

async fn stored_fields(app: &TestApp, id: Uuid) -> Value {
    sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn admin(app: &TestApp, prefix: &str) -> (Uuid, String) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(
            &name,
            "correct-horse-battery-staple",
            &format!("{name}@test.local"),
        )
        .await;
    (common::user_id_of(app, &name).await, cookies)
}

/// The three item form pages for one probe item.
fn item_forms(id: Uuid) -> [String; 4] {
    [
        format!("/item/{id}/edit"),
        format!("/admin/content/{id}/edit"),
        format!("/item/add/{PROBE}"),
        format!("/admin/content/add/{PROBE}"),
    ]
}

/// **Item 1.** A plugin's `tap_form_alter` reaches `/item/{id}/edit` and the
/// admin content form (edit and add). The profile form is an account form,
/// which takes no alteration (B364), even for a holder of the fixture's
/// permission.
#[test]
fn a_plugin_alter_reaches_the_item_and_admin_forms_but_not_the_profile_form() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71alter").await;
        let id = seed_item(app, PROBE, uid, json!({"field_note": "hi"})).await;

        for path in item_forms(id) {
            let html = get_page(app, &cookies, &path).await;
            assert!(html.contains(ALTERED), "{path}: no altered element");
        }

        // The fixture asks to alter the profile form only for holders of its
        // permission; with it or without it the form is the kernel's.
        let (_plain, plain_cookies) = common::user_holding(app, "b71plain", &[]).await;
        let html = get_page(app, &plain_cookies, "/user/profile").await;
        assert!(!html.contains(ALTERED), "altered without the permission");

        let (_probe, probe_cookies) =
            common::user_holding(app, "b71prof", &["b71 probe profile"]).await;
        let html = get_page(app, &probe_cookies, "/user/profile").await;
        assert!(!html.contains(ALTERED), "a plugin altered the profile form");
        assert!(
            html.contains(r#"name="mail""#),
            "the profile form lost its fields"
        );
    });
}

/// **Item 5.** Two plugins altering one form compose: the second receives what
/// the first returned, in weight order.
#[test]
fn two_altering_plugins_compose() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71comp").await;
        let id = seed_item(app, PROBE, uid, json!({})).await;
        for path in item_forms(id) {
            let html = get_page(app, &cookies, &path).await;
            assert!(html.contains(ALTERED), "{path}: first alter missing");
            assert!(
                html.contains(COMPOSED),
                "{path}: the second alter did not see the first"
            );
        }
    });
}

/// `tap_form_validate` refuses a save with an error on the field it names, the
/// editor sees it, and nothing is written.
#[test]
fn a_plugin_validation_error_refuses_the_save() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71valid").await;
        for path in [
            "/item/{id}/edit".to_string(),
            "/admin/content/{id}/edit".to_string(),
        ] {
            let id = seed_item(app, PROBE, uid, json!({"field_note": "kept"})).await;
            let path = path.replace("{id}", &id.to_string());
            let html = get_page(app, &cookies, &path).await;
            let body = format!(
                "{}&title=Pipeline+probe&field_note=refuse+me",
                form_tokens(&html)
            );
            let (status, text) = post_form(app, &cookies, &path, body).await;
            // Not saved: the form comes back (422 on `/item`, 200 on the admin
            // form, as for any other form error there), not a redirect.
            assert!(!status.is_redirection(), "{path}: saved ({status})");
            assert!(text.contains(REFUSED), "{path}: the editor sees no error");
            // The error is shown on the field, not only at the top: on the
            // front end in the shared form templates' markup, on the admin
            // form in the admin pattern's (docs/admin/design.md section 8).
            let on_field = if path.starts_with("/admin") {
                format!(
                    r#"<p class="form-item__error" id="field_note-error"><span class="visually-hidden">Error:</span> {REFUSED}</p>"#
                )
            } else {
                format!(
                    r#"<div id="error-field_note" class="form-item__error" role="alert">{REFUSED}</div>"#
                )
            };
            assert!(
                text.contains(&on_field),
                "{path}: the error is not attached to field_note"
            );
            assert_eq!(
                stored_fields(app, id).await["field_note"],
                json!("kept"),
                "{path}: a refused save wrote"
            );
        }
    });
}

/// `tap_form_submit` fires exactly once for one successful save, after it.
#[test]
fn tap_form_submit_fires_once_per_save() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71submit").await;
        for path in [
            "/item/{id}/edit".to_string(),
            "/admin/content/{id}/edit".to_string(),
        ] {
            let id = seed_item(app, PROBE, uid, json!({"field_note": "a"})).await;
            let path = path.replace("{id}", &id.to_string());
            let html = get_page(app, &cookies, &path).await;
            let body = format!("{}&title=Pipeline+probe&field_note=b", form_tokens(&html));
            let (status, text) = post_form(app, &cookies, &path, body).await;
            // `/item/{id}/edit` answers a save with the item as JSON and the
            // admin form with a redirect, as they did before B71.
            assert!(
                status.is_success() || status.is_redirection(),
                "{path}: {status}: {text}"
            );
            assert_eq!(stored_fields(app, id).await["field_note"], json!("b"));

            let fired: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM b71_form_submits WHERE item_id = $1")
                    .bind(id.to_string())
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(fired, 1, "{path}: tap_form_submit fired {fired} times");
        }
    });
}

/// B326: `tap_form_validate`'s input carries `item_id`, so a plugin validating
/// a field it owns can read the item's current stored state (e.g. scheduled
/// publishing's "already published" check). An edit form names the real item;
/// an add form, which edits nothing yet, names none.
#[test]
fn tap_form_validate_carries_the_item_id() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71itemid").await;
        let id = seed_item(app, PROBE, uid, json!({"field_note": "kept"})).await;

        let edit_path = format!("/item/{id}/edit");
        let html = get_page(app, &cookies, &edit_path).await;
        let body = format!(
            "{}&title=Pipeline+probe&field_note=name+the+item+id",
            form_tokens(&html)
        );
        let (_status, text) = post_form(app, &cookies, &edit_path, body).await;
        assert!(
            text.contains(&format!("item_id was {id}")),
            "the edit form must carry the real item id: {text}"
        );

        let add_path = format!("/item/add/{PROBE}");
        let html = get_page(app, &cookies, &add_path).await;
        let body = format!(
            "{}&title=New+probe&field_note=name+the+item+id",
            form_tokens(&html)
        );
        let (_status, text) = post_form(app, &cookies, &add_path, body).await;
        assert!(
            text.contains("no item_id"),
            "an add form edits no item yet: {text}"
        );
    });
}

/// B326: the JSON item API shares the exact same `tap_form_validate` function
/// the HTML form uses (`FormService::validate_fields`, dispatched with a
/// synthetic `json_item_{type}` form id), so a plugin's one validation
/// function guards both paths.
#[test]
fn json_item_api_shares_the_one_validate_function() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71jsonvalid").await;
        let id = seed_item(app, PROBE, uid, json!({"field_note": "kept"})).await;

        let edit_path = format!("/item/{id}/edit");
        let page = app
            .request_with_cookies(
                Request::builder()
                    .uri(&edit_path)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let csrf = input_value(&body_string(page).await, "_token").unwrap();

        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(&edit_path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::from(
                        json!({
                            "title": "Pipeline probe",
                            "fields": {"field_note": "refuse me"}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let text = body_string(response).await;
        assert!(
            text.contains(REFUSED),
            "the JSON path must see the same refusal as the form: {text}"
        );
        assert_eq!(
            stored_fields(app, id).await["field_note"],
            json!("kept"),
            "a refused JSON save must not write"
        );
    });
}

/// **Item 8.** `/item/{id}/edit` for a type with a Blocks field carries the
/// editor's scripts, served by the site (B364) and pinned with SRI, and its
/// glue script.
#[test]
fn an_item_form_with_a_blocks_field_carries_the_editor() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71blocks").await;
        let id = seed_item(app, BLOCKS, uid, json!({})).await;
        for path in [
            format!("/item/{id}/edit"),
            format!("/admin/content/{id}/edit"),
        ] {
            let html = get_page(app, &cookies, &path).await;
            let editor = html
                .find("/static/js/vendor/editorjs/editorjs-2.31.5.umd.js")
                .unwrap_or_else(|| panic!("{path}: no editor script"));
            let tag_start = html[..editor].rfind("<script").unwrap();
            let tag = &html[tag_start..editor + html[editor..].find('>').unwrap()];
            assert!(
                tag.contains(r#"integrity="sha384-"#),
                "{path}: no SRI: {tag}"
            );
            assert!(html.contains("/static/js/block-editor.js"), "{path}");
            assert!(
                !form_markup(&html).contains("<style"),
                "{path}: inline style in the form"
            );
        }
    });
}

/// **Item 3, rendering.** A cardinality -1 field renders every stored value
/// and one empty slot.
#[test]
fn an_unlimited_field_renders_every_value_and_one_empty_slot() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71card").await;
        let id = seed_item(
            app,
            PROBE,
            uid,
            json!({"field_tags": ["one", "two", "three"]}),
        )
        .await;
        for path in [
            format!("/item/{id}/edit"),
            format!("/admin/content/{id}/edit"),
        ] {
            let html = get_page(app, &cookies, &path).await;
            for (i, value) in ["one", "two", "three"].iter().enumerate() {
                assert_eq!(
                    input_value(&html, &format!("field_tags[{i}]")).as_deref(),
                    Some(*value),
                    "{path}: stored value {i}"
                );
            }
            assert!(
                html.contains(r#"name="field_tags[3]""#),
                "{path}: no empty slot"
            );
            assert_eq!(
                input_value(&html, "field_tags[3]").unwrap_or_default(),
                "",
                "{path}: the empty slot is not empty"
            );
            assert!(!html.contains(r#"name="field_tags[4]""#), "{path}");
        }
    });
}

/// The non-admin item form sits in the site theme, not a bare document, and
/// carries no inline style.
#[test]
fn the_item_form_renders_inside_the_site_theme() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71theme").await;
        let id = seed_item(app, PROBE, uid, json!({})).await;
        for path in [format!("/item/{id}/edit"), format!("/item/add/{PROBE}")] {
            let html = get_page(app, &cookies, &path).await;
            assert!(
                html.contains(r#"<div class="site-header">"#),
                "{path}: not in the site theme"
            );
            assert!(html.contains(r#"<nav class="site-nav""#), "{path}");
            assert!(html.contains("/static/css/forms.css"), "{path}");
            // The form brings no style of its own, and neither does the
            // theme: `base.html` links its palette from `static/css/base.css`.
            assert!(
                !form_markup(&html).contains("<style"),
                "{path}: inline style in the form"
            );
            assert_eq!(
                html.matches("<style").count(),
                0,
                "{path}: an inline style block"
            );
        }
    });
}

/// AI Assist buttons and their script arrive through `tap_form_alter`, for a
/// user who holds the AI permission and only for them.
#[test]
fn ai_assist_arrives_through_form_alter() {
    run(|app| async move {
        let (owner, _) = admin(app, "b71aiown").await;
        let id = seed_item(app, PROBE, owner, json!({"field_note": "x"})).await;
        let path = format!("/item/{id}/edit");

        let (_editor, cookies) = common::user_holding(
            app,
            "b71aied",
            &["access content", "edit any content", "use ai chat"],
        )
        .await;
        let html = get_page(app, &cookies, &path).await;
        assert!(
            html.contains(r#"class="ai-assist-btn""#),
            "no AI Assist button"
        );
        assert!(
            html.contains(r#"data-field="field_note""#),
            "no button on the note"
        );
        assert!(html.contains("/static/js/ai-assist.js"), "no AI script");

        let (_plain, cookies) =
            common::user_holding(app, "b71ainot", &["access content", "edit any content"]).await;
        let html = get_page(app, &cookies, &path).await;
        assert!(!html.contains("ai-assist-btn"), "button without permission");
        assert!(!html.contains("/static/js/ai-assist.js"));
    });
}

/// **B36.** The field list's "Add field" is an in-page anchor to the form on
/// the page; nothing on the page links to the POST-only route.
#[test]
fn the_field_list_does_not_link_to_a_post_only_route() {
    run(|app| async move {
        let (_uid, cookies) = admin(app, "b71b36").await;
        let html = get_page(
            app,
            &cookies,
            &format!("/admin/structure/types/{PROBE}/fields"),
        )
        .await;
        assert!(html.contains(r##"href="#add-field-form""##), "no anchor");
        assert!(html.contains(r#"id="add-field-form""#), "no anchor target");
        for (at, _) in html.match_indices("href=\"") {
            let href = &html[at + 6..at + 6 + html[at + 6..].find('"').unwrap()];
            let href = href.replace("&#x2F;", "/");
            assert!(
                !href.ends_with("/fields/add"),
                "links to the POST-only route: {href}"
            );
        }
    });
}

// ---------------------------------------------------------------------------
// Part 4: AJAX and conditional fields
// ---------------------------------------------------------------------------

/// The token and build id the page's AJAX requests use.
fn ajax_tokens(html: &str) -> (String, String) {
    (
        input_value(html, "_ajax_token").expect("the form carries an AJAX token"),
        input_value(html, "_form_build_id").expect("the form carries a build id"),
    )
}

/// POST `/system/ajax` as the page's script does. Returns the status, the
/// next token from the response header, and the body.
async fn post_ajax(
    app: &TestApp,
    cookies: &str,
    token: Option<&str>,
    build_id: &str,
    trigger: &str,
) -> (StatusCode, Option<String>, Value) {
    let mut request =
        Request::post("/system/ajax").header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header("X-CSRF-Token", token);
    }
    let payload = json!({"form_build_id": build_id, "trigger": trigger, "values": {}});
    let response = app
        .request_with_cookies(
            request.body(Body::from(payload.to_string())).unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let next = response
        .headers()
        .get("X-CSRF-Token")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let body = body_string(response).await;
    (
        status,
        next,
        serde_json::from_str(&body).unwrap_or(Value::Null),
    )
}

/// A signed-in editor who is not an administrator.
async fn editor(app: &TestApp, prefix: &str) -> (Uuid, String) {
    common::user_holding(app, prefix, &["access content", "edit any content"]).await
}

/// **Item 4.** A non-admin editor on `/item/{id}/edit` gets "Add another", and
/// it works: the server builds the next value's input at the next delta, and
/// each response hands over the next token.
#[test]
fn a_non_admin_editor_adds_another_value() {
    run(|app| async move {
        let (owner, _) = admin(app, "b71addown").await;
        let id = seed_item(app, PROBE, owner, json!({"field_tags": ["one"]})).await;
        let (_editor, cookies) = editor(app, "b71adder").await;

        let html = get_page(app, &cookies, &format!("/item/{id}/edit")).await;
        assert!(
            html.contains(r#"data-ajax-trigger="add_field_tags""#),
            "no Add another for a non-admin editor"
        );
        let (token, build_id) = ajax_tokens(&html);

        // One stored value and one empty slot are on the page: the next is 2.
        let (status, next, body) =
            post_ajax(app, &cookies, Some(&token), &build_id, "add_field_tags").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let command = &body["commands"][0];
        assert_eq!(command["command"], "append", "{body}");
        assert_eq!(command["selector"], "#field_tags-items");
        assert!(
            command["html"]
                .as_str()
                .unwrap()
                .contains(r#"name="field_tags[2]""#),
            "{body}"
        );
        let next = next.expect("the response carries the next token");
        assert_ne!(next, token);

        // The spent token is refused; the next one works and moves on a delta.
        let (status, _, _) =
            post_ajax(app, &cookies, Some(&token), &build_id, "add_field_tags").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "a token is single use");
        let (status, _, body) =
            post_ajax(app, &cookies, Some(&next), &build_id, "add_field_tags").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["commands"][0]["html"]
                .as_str()
                .unwrap()
                .contains(r#"name="field_tags[3]""#),
            "{body}"
        );
    });
}

/// Every AJAX POST verifies CSRF: no header, or a token the session never
/// issued, is 403 and nothing runs.
#[test]
fn an_ajax_call_without_a_valid_csrf_header_is_refused() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71ajaxcsrf").await;
        let id = seed_item(app, PROBE, uid, json!({})).await;
        let html = get_page(app, &cookies, &format!("/item/{id}/edit")).await;
        let (_token, build_id) = ajax_tokens(&html);

        for token in [None, Some("not-a-token")] {
            let (status, next, _) =
                post_ajax(app, &cookies, token, &build_id, "add_field_tags").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "token {token:?}");
            assert!(next.is_none(), "a refused call gets no next token");
        }
    });
}

/// A user who may not open the form cannot drive its AJAX, even with a valid
/// token of their own and the form's build id.
#[test]
fn an_ajax_call_for_a_form_the_user_may_not_open_is_refused() {
    run(|app| async move {
        let (owner, owner_cookies) = admin(app, "b71ajaxown").await;
        let id = seed_item(app, PROBE, owner, json!({})).await;
        let html = get_page(app, &owner_cookies, &format!("/item/{id}/edit")).await;
        let (_token, build_id) = ajax_tokens(&html);

        let (_reader, cookies) = common::user_holding(app, "b71ajaxrd", &["access content"]).await;
        let own = get_page(app, &cookies, "/user/profile").await;
        let token = input_value(&own, "_token").expect("a token of the reader's own");
        let (status, _, body) =
            post_ajax(app, &cookies, Some(&token), &build_id, "add_field_tags").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    });
}

/// `tap_form_ajax` runs with the services: the fixture answers from its table.
#[test]
fn tap_form_ajax_can_read_the_database() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71ajaxdb").await;
        let id = seed_item(app, PROBE, uid, json!({})).await;
        let html = get_page(app, &cookies, &format!("/item/{id}/edit")).await;
        let (token, build_id) = ajax_tokens(&html);

        let (status, _, body) =
            post_ajax(app, &cookies, Some(&token), &build_id, "b71_count").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let html = body["commands"][0]["html"].as_str().unwrap_or_default();
        assert!(
            html.contains("submissions"),
            "the handler had no database: {body}"
        );
    });
}

/// `visible_when`: hidden while false, its posted value dropped and its
/// `required` skipped; shown, saved and required while true.
#[test]
fn a_conditional_field_is_hidden_dropped_and_not_required_while_false() {
    run(|app| async move {
        let (uid, cookies) = admin(app, "b71when").await;
        for path in [
            "/item/{id}/edit".to_string(),
            "/admin/content/{id}/edit".to_string(),
        ] {
            let id = seed_item(
                app,
                WHEN,
                uid,
                json!({"field_online": false, "field_url": "kept"}),
            )
            .await;
            let path = path.replace("{id}", &id.to_string());

            let html = get_page(app, &cookies, &path).await;
            let at = html
                .find(r#"data-visible-when-field="field_online""#)
                .unwrap_or_else(|| panic!("{path}: no condition on the page"));
            let open = html[..at].rfind('<').unwrap();
            let tag = &html[open..at + html[at..].find('>').unwrap()];
            assert!(tag.contains("hidden"), "{path}: shown while false: {tag}");
            assert!(html.contains("/static/js/form-states.js"), "{path}");

            // Unchecked: whatever was typed is not saved, and the required
            // field does not block the save.
            let body = format!(
                "{}&title=When&field_url=typed+while+hidden",
                form_tokens(&html)
            );
            let (status, text) = post_form(app, &cookies, &path, body).await;
            assert!(
                status.is_success() || status.is_redirection(),
                "{path}: {status}: {text}"
            );
            assert_eq!(
                stored_fields(app, id).await["field_url"],
                json!("kept"),
                "{path}"
            );

            // Checked and empty: required.
            let html = get_page(app, &cookies, &path).await;
            let body = format!(
                "{}&title=When&field_online=1&field_url=",
                form_tokens(&html)
            );
            let (status, text) = post_form(app, &cookies, &path, body).await;
            assert!(!status.is_redirection(), "{path}: saved without the URL");
            assert!(text.contains("Stream URL is required."), "{path}");

            // Checked and filled: saved.
            let html = get_page(app, &cookies, &path).await;
            let body = format!(
                "{}&title=When&field_online=1&field_url=https%3A%2F%2Fexample.org",
                form_tokens(&html)
            );
            let (status, text) = post_form(app, &cookies, &path, body).await;
            assert!(
                status.is_success() || status.is_redirection(),
                "{path}: {status}: {text}"
            );
            let fields = stored_fields(app, id).await;
            assert_eq!(fields["field_url"], json!("https://example.org"), "{path}");
            assert_eq!(fields["field_online"], json!(true), "{path}");
        }
    });
}

/// The record reference autocomplete works from the non-admin form: the page
/// loads its script, and the endpoint answers the editor with the targets
/// they may view and not one on a stage they cannot read.
#[test]
fn record_autocomplete_works_from_the_item_form_and_only_offers_viewable_targets() {
    run_refusing(|app| async move {
        let (owner, _) = admin(app, "b71refown").await;
        let marker = format!("Zq{}", &Uuid::now_v7().simple().to_string()[24..]);
        let visible = seed_titled(
            app,
            REF_TARGET,
            owner,
            &format!("{marker} visible"),
            json!({}),
            None,
        )
        .await;
        let stage = common::create_test_stage(app, "b71ref").await;
        let staged = seed_titled(
            app,
            REF_TARGET,
            owner,
            &format!("{marker} staged"),
            json!({}),
            Some(stage),
        )
        .await;
        let id = seed_item(app, REF_PROBE, owner, json!({})).await;

        let (_editor, cookies) = editor(app, "b71refed").await;
        let html = get_page(app, &cookies, &format!("/item/{id}/edit")).await;
        assert!(
            html.contains("/static/js/record-ref.js"),
            "no autocomplete script"
        );
        assert!(
            html.contains(&format!(r#"data-target-type="{REF_TARGET}""#)),
            "no autocomplete input"
        );

        let response = app
            .request_with_cookies(
                Request::get(format!(
                    "/api/v1/items/autocomplete?type={REF_TARGET}&q={marker}"
                ))
                .body(Body::empty())
                .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let found: Value = serde_json::from_str(&body_string(response).await).unwrap();
        let ids: Vec<&str> = found["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_str())
            .collect();
        assert!(ids.contains(&visible.to_string().as_str()), "{found}");
        assert!(
            !ids.contains(&staged.to_string().as_str()),
            "offered a target on a stage the editor cannot read: {found}"
        );
    });
}

// =============================================================================
// B83b: the account and comment forms go through the same pipeline
// =============================================================================

/// The B83b tests change what the fixture refuses, which every form id in the
/// table shares, so they take turns.
static B83B: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the fixture's `tap_form_alter` adds to the form `form_id`.
fn probe(form_id: &str) -> String {
    format!(r#"<p class="b83b-probe">Altered: {form_id}</p>"#)
}

/// What the fixture's `tap_form_validate` says when it refuses `form_id`.
fn refusal(form_id: &str) -> String {
    format!("test_form_taps refuses {form_id}.")
}

/// Have the fixture refuse `form_id` until the test ends.
async fn refuse(app: &TestApp, form_id: &'static str) {
    sqlx::query("INSERT INTO b83b_refuse_forms (form_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(form_id)
        .execute(&app.db)
        .await
        .unwrap();
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM b83b_refuse_forms WHERE form_id = $1")
            .bind(form_id)
            .execute(&db)
            .await;
    });
}

/// Stop refusing `form_id`.
async fn accept(app: &TestApp, form_id: &str) {
    sqlx::query("DELETE FROM b83b_refuse_forms WHERE form_id = $1")
        .bind(form_id)
        .execute(&app.db)
        .await
        .unwrap();
}

/// The `<form>` whose id is `form_id` on `html`.
fn form_of<'a>(html: &'a str, form_id: &str) -> &'a str {
    let at = html
        .find(&format!(r#"<form id="{form_id}""#))
        .unwrap_or_else(|| panic!("no form {form_id} on the page: {html}"));
    let end = html[at..].find("</form>").expect("the form is closed") + at;
    &html[at..end]
}

/// GET `uri` as a browser from `ip`, returning the cookies to send next (the
/// ones the answer set, else `cookies`) and the page, `&#x2F;` read as `/`.
async fn visit(app: &TestApp, cookies: &str, uri: &str, ip: &str) -> (String, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header(header::ACCEPT, "text/html")
                .header("x-forwarded-for", ip)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let set = common::extract_cookies(&response);
    let cookies = if set.is_empty() {
        cookies.to_string()
    } else {
        set
    };
    let status = response.status();
    let html = body_string(response).await.replace("&#x2F;", "/");
    assert!(
        status == StatusCode::OK || status == StatusCode::FORBIDDEN,
        "GET {uri}: {status}: {html}"
    );
    (cookies, html)
}

/// POST `fields` and the form `form_id`'s token and build id from `html`.
async fn submit(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    ip: &str,
    html: &str,
    form_id: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, String) {
    let mut body = form_tokens(form_of(html, form_id));
    for (name, value) in fields {
        body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
    }
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ACCEPT, "text/html")
                .header("x-forwarded-for", ip)
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await.replace("&#x2F;", "/"))
}

/// The form `form_id` on `html` carries the fixture's alteration.
///
/// The fixture also points the form at another site and adds a `formaction`
/// to its buttons; the kernel takes both back (B364).
fn assert_altered(html: &str, form_id: &str) {
    let form = form_of(html, form_id);
    assert!(
        form.contains(&probe(form_id)),
        "{form_id}: tap_form_alter did not reach the form"
    );
    // The fixture writes the tokens it was handed: none (B364).
    assert!(
        form.contains(r#"<p class="b364-token">token:[] ajax:[]</p>"#),
        "{form_id}: the alteration was handed a token: {form}"
    );
    assert_posts_here(form, form_id);
}

/// The form `form_id` on `html` is the one the kernel built: the fixture's
/// alteration of an account form is discarded whole (B364), so it shows no
/// probe, posts where the kernel said, and its passwords are password inputs.
fn assert_not_altered(html: &str, form_id: &str) {
    let form = form_of(html, form_id);
    assert!(
        !form.contains("b83b-probe"),
        "{form_id}: a plugin altered an account form: {form}"
    );
    assert_posts_here(form, form_id);
}

/// `form` (one form's markup) sends nothing to the address the fixture tried
/// to point it at, and has no password input turned into a text input.
fn assert_posts_here(form: &str, form_id: &str) {
    assert!(
        !form.contains("example.invalid"),
        "{form_id}: a plugin sent the form elsewhere: {form}"
    );
    for input in form.split("<input").skip(1) {
        let tag = &input[..input.find('>').unwrap_or(input.len())];
        let password_name = tag
            .split("name=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .is_some_and(|name| name.contains("password"));
        if password_name && !tag.contains(r#"type="hidden""#) {
            assert!(
                tag.contains(r#"type="password""#),
                "{form_id}: a password input became another input: {tag}"
            );
        }
    }
}

/// A refused submission is shown again with the fixture's error, not saved.
fn assert_refused(status: StatusCode, text: &str, form_id: &str) {
    assert!(
        !status.is_redirection(),
        "{form_id}: a refused submission went through ({status})"
    );
    assert!(
        form_of(text, form_id).contains(&refusal(form_id)),
        "{form_id}: the refusal is not shown on the form ({status}): {text}"
    );
}

/// The stored password hash of `user`.
async fn password_hash(app: &TestApp, user: Uuid) -> String {
    sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
        .bind(user)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A user made for one test, removed when it ends.
async fn b83b_user(app: &TestApp, prefix: &str, permissions: &[&str]) -> (Uuid, String, String) {
    let (id, cookies) = common::user_holding(app, prefix, permissions).await;
    let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    (id, cookies, name)
}

/// The login form, on `/user/login` and on the access-denied page, is not altered (B364),
/// and a refusal leaves the visitor signed out.
#[test]
fn b83b_the_login_form_is_not_altered_and_a_refusal_signs_nobody_in() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (_, _, name) = b83b_user(app, "b83sitein", &[]).await;
        let ip = common::test_ip_for(&name);

        let (_, denied) = visit(app, "", "/admin", &ip).await;
        assert_not_altered(&denied, "user_login");

        let (cookies, html) = visit(app, "", "/user/login?destination=/user/profile", &ip).await;
        assert_not_altered(&html, "user_login");
        // The fixture pointed it at another site and made the password a text
        // input; the sign in form still posts here, with a password input.
        let login = form_of(&html, "user_login");
        assert!(login.contains(r#"action="/user/login""#), "{login}");
        assert!(login.contains(r#"type="password""#), "{login}");
        refuse(app, "user_login").await;
        app.state.lockout().clear_all(&name).await.ok();
        app.state.rate_limiter().reset("login", &ip).await.ok();
        let (status, text) = submit(
            app,
            &cookies,
            "/user/login",
            &ip,
            &html,
            "user_login",
            &[
                ("username", &name),
                ("password", "test-password-123"),
                ("destination", "/user/profile"),
            ],
        )
        .await;
        assert_refused(status, &text, "user_login");
        assert!(
            text.contains(r#"name="destination" value="/user/profile""#),
            "the destination survives a refusal"
        );
        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        assert_ne!(
            response.status(),
            StatusCode::OK,
            "a refused login signed the visitor in ({})",
            response.status()
        );

        // Accepted, the same form signs in and lands on the destination.
        accept(app, "user_login").await;
        let (cookies, html) = visit(app, "", "/user/login?destination=/user/profile", &ip).await;
        let response = app
            .request_with_cookies(
                Request::post("/user/login")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(format!(
                        "{}&username={}&password=test-password-123&destination=%2Fuser%2Fprofile",
                        form_tokens(form_of(&html, "user_login")),
                        urlencoding::encode(&name)
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/user/profile"
        );
    });
}

/// The registration form is not altered (B364), and a refusal creates no account.
#[test]
fn b83b_the_registration_form_is_not_altered_and_a_refusal_creates_no_account() {
    use trovato_kernel::models::{RegistrationMode, SiteConfig};
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        common::USER_REGISTRATION.hold().await;
        let saved = SiteConfig::get(&app.db, "user_registration")
            .await
            .ok()
            .flatten();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            match saved {
                Some(value) => {
                    let _ = SiteConfig::set(&db, "user_registration", value).await;
                }
                None => {
                    let _ = SiteConfig::delete(&db, "user_registration").await;
                }
            }
        });
        RegistrationMode::Open.save(&app.db).await.unwrap();

        let name = common::username("b83breg");
        let ip = common::test_ip_for(&name);
        app.state.rate_limiter().reset("register", &ip).await.ok();
        let (cookies, html) = visit(app, "", "/user/register", &ip).await;
        assert_not_altered(&html, "user_register");
        refuse(app, "user_register").await;
        let mail = format!("{name}@example.com");
        let (status, text) = submit(
            app,
            &cookies,
            "/user/register",
            &ip,
            &html,
            "user_register",
            &[
                ("username", &name),
                ("mail", &mail),
                ("password", "b83b-Password-123"),
                ("confirm_password", "b83b-Password-123"),
            ],
        )
        .await;
        assert_refused(status, &text, "user_register");
        let created: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(created, 0, "a refused registration created the account");
    });
}

/// The password change form on the profile page is not altered (B364), and a refusal
/// changes no password.
#[test]
fn b83b_the_password_form_is_not_altered_and_a_refusal_keeps_the_password() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (id, cookies, name) = b83b_user(app, "b83bpass", &[]).await;
        let ip = common::test_ip_for(&name);
        let (cookies, html) = visit(app, &cookies, "/user/profile", &ip).await;
        assert_not_altered(&html, "user_password_change");
        refuse(app, "user_password_change").await;
        let before = password_hash(app, id).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/password",
            &ip,
            &html,
            "user_password_change",
            &[
                ("current_password", "test-password-123"),
                ("new_password", "b83b-New-Password-1"),
                ("confirm_password", "b83b-New-Password-1"),
            ],
        )
        .await;
        assert_refused(status, &text, "user_password_change");
        assert_eq!(password_hash(app, id).await, before, "the password changed");
    });
}

/// The resubscribe form on the profile page and the unsubscribe
/// confirmation are not altered (B364), and a refusal changes no preference.
#[test]
fn b83b_the_mail_preference_forms_are_not_altered_and_a_refusal_changes_nothing() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (id, cookies, name) = b83b_user(app, "b83bmail", &[]).await;
        let ip = common::test_ip_for(&name);
        let token = format!("b83b-{}", Uuid::now_v7().simple());
        sqlx::query(
            "INSERT INTO user_mail_preference (user_id, plugin, token) VALUES ($1, 'test_form_taps', $2)",
        )
        .bind(id)
        .bind(&token)
        .execute(&app.db)
        .await
        .unwrap();
        let opted_out = || async {
            sqlx::query_scalar::<_, bool>(
                "SELECT opted_out_at IS NOT NULL FROM user_mail_preference WHERE token = $1",
            )
            .bind(&token)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };

        // The confirmation page, to nobody signed in.
        let path = format!("/user/mail/unsubscribe/{token}");
        let (anon, html) = visit(app, "", &path, &ip).await;
        assert_not_altered(&html, "user_mail_unsubscribe");
        refuse(app, "user_mail_unsubscribe").await;
        let (status, text) =
            submit(app, &anon, &path, &ip, &html, "user_mail_unsubscribe", &[]).await;
        assert_refused(status, &text, "user_mail_unsubscribe");
        assert!(!opted_out().await, "a refused unsubscribe opted out");

        // Accepted, it opts out, and the profile page offers Resubscribe.
        accept(app, "user_mail_unsubscribe").await;
        let (anon, html) = visit(app, &anon, &path, &ip).await;
        let (status, _) = submit(app, &anon, &path, &ip, &html, "user_mail_unsubscribe", &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(opted_out().await, "the unsubscribe was not recorded");

        let (cookies, html) = visit(app, &cookies, "/user/profile", &ip).await;
        assert_not_altered(&html, "user_mail_resubscribe");
        refuse(app, "user_mail_resubscribe").await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/mail/resubscribe",
            &ip,
            &html,
            "user_mail_resubscribe",
            &[("plugin", "test_form_taps")],
        )
        .await;
        assert_refused(status, &text, "user_mail_resubscribe");
        assert!(opted_out().await, "a refused resubscribe resubscribed");
    });
}

/// Both account deletion forms are not altered (B364), and a refusal of either deletes
/// nothing.
#[test]
fn b83b_the_account_deletion_forms_are_not_altered_and_a_refusal_deletes_nothing() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (id, cookies, name) = b83b_user(app, "b83bdelete", &[]).await;
        let ip = common::test_ip_for(&name);
        app.state.rate_limiter().reset("password", &ip).await.ok();

        let (cookies, html) = visit(app, &cookies, "/user/delete", &ip).await;
        assert_not_altered(&html, "user_delete_confirm");
        refuse(app, "user_delete_confirm").await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/delete/reauth",
            &ip,
            &html,
            "user_delete_confirm",
            &[("password", "test-password-123")],
        )
        .await;
        assert_refused(status, &text, "user_delete_confirm");
        let response = app
            .request_with_cookies(
                Request::get("/user/delete/confirm")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/user/delete",
            "a refused step-up was accepted"
        );

        accept(app, "user_delete_confirm").await;
        let (cookies, html) = visit(app, &cookies, "/user/delete", &ip).await;
        let (status, _) = submit(
            app,
            &cookies,
            "/user/delete/reauth",
            &ip,
            &html,
            "user_delete_confirm",
            &[("password", "test-password-123")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "the step-up");

        let (cookies, html) = visit(app, &cookies, "/user/delete/confirm", &ip).await;
        assert_not_altered(&html, "user_delete_final");
        refuse(app, "user_delete_final").await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/delete/confirm",
            &ip,
            &html,
            "user_delete_final",
            &[],
        )
        .await;
        assert_refused(status, &text, "user_delete_final");
        let exists: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(exists, 1, "a refused deletion deleted the account");
    });
}

/// The comment form (item page and reply page), the edit form and the delete
/// form are altered, and a refusal writes nothing.
#[test]
fn b83b_the_comment_forms_are_altered_and_a_refusal_writes_nothing() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        app.ensure_plugin_enabled("trovato_comments").await;
        let (uid, cookies) = admin(app, "b83bcomment").await;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(uid)
                .execute(&db)
                .await;
        });
        let ip = common::test_ip_for(&uid.to_string());
        let item = seed_item(app, PROBE, uid, json!({})).await;
        let comments = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM comment WHERE item_id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        let (cookies, html) = visit(app, &cookies, &format!("/item/{item}"), &ip).await;
        assert_altered(&html, "comment_form");
        assert!(
            form_of(&html, "comment_form").contains("data-comment-form"),
            "comment-post.js finds the form"
        );
        let (cookies, reply) = visit(app, &cookies, &format!("/comment/reply/{item}"), &ip).await;
        assert_altered(&reply, "comment_form");

        refuse(app, "comment_form").await;
        let path = format!("/api/v1/item/{item}/comments");
        let (status, text) = submit(
            app,
            &cookies,
            &path,
            &ip,
            &html,
            "comment_form",
            &[("body", "B83b refused comment"), ("parent_id", "")],
        )
        .await;
        assert_refused(status, &text, "comment_form");
        assert!(
            text.contains("B83b refused comment"),
            "what was written is kept"
        );
        assert_eq!(comments().await, 0, "a refused comment was created");

        // An existing comment's edit and delete forms.
        accept(app, "comment_form").await;
        let (status, _) = submit(
            app,
            &cookies,
            &path,
            &ip,
            &reply,
            "comment_form",
            &[("body", "B83b kept comment"), ("parent_id", "")],
        )
        .await;
        assert!(
            status.is_redirection(),
            "the comment was not posted: {status}"
        );
        let comment: Uuid = sqlx::query_scalar("SELECT id FROM comment WHERE item_id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let body_of = || async {
            sqlx::query_scalar::<_, String>("SELECT body FROM comment WHERE id = $1")
                .bind(comment)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        let edit = format!("/comment/{comment}/edit");
        let (cookies, html) = visit(app, &cookies, &edit, &ip).await;
        assert_altered(&html, "comment_edit");
        refuse(app, "comment_edit").await;
        let (status, text) = submit(
            app,
            &cookies,
            &edit,
            &ip,
            &html,
            "comment_edit",
            &[("body", "B83b edited"), ("subject", "")],
        )
        .await;
        assert_refused(status, &text, "comment_edit");
        assert_eq!(body_of().await, "B83b kept comment", "a refused edit wrote");

        let delete = format!("/comment/{comment}/delete");
        let (cookies, html) = visit(app, &cookies, &delete, &ip).await;
        assert_altered(&html, "comment_delete");
        refuse(app, "comment_delete").await;
        let (status, text) =
            submit(app, &cookies, &delete, &ip, &html, "comment_delete", &[]).await;
        assert_refused(status, &text, "comment_delete");
        assert_eq!(comments().await, 1, "a refused delete deleted");
    });
}

/// Both password reset forms are not altered (B364), and a refusal sends no link and
/// sets no password.
#[test]
fn b83b_the_password_reset_forms_are_not_altered_and_a_refusal_changes_nothing() {
    use trovato_kernel::models::password_reset::PasswordResetToken;
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (id, _, name) = b83b_user(app, "b83breset", &[]).await;
        let ip = common::test_ip_for(&name);
        let tokens = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM password_reset_tokens WHERE user_id = $1",
            )
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };

        let (cookies, html) = visit(app, "", "/user/password-reset", &ip).await;
        assert_not_altered(&html, "user_password_reset_request");
        refuse(app, "user_password_reset_request").await;
        let mail = format!("{name}@example.com");
        let (status, text) = submit(
            app,
            &cookies,
            "/user/password-reset",
            &ip,
            &html,
            "user_password_reset_request",
            &[("email", &mail)],
        )
        .await;
        assert_refused(status, &text, "user_password_reset_request");
        assert!(
            !text.contains("a reset link has been sent"),
            "a refused request was answered as sent"
        );
        // The link is made in the background; give it the time it would take.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(tokens().await, 0, "a refused request made a reset link");

        let (_, token) = PasswordResetToken::create(&app.db, id).await.unwrap();
        let path = format!("/user/password-reset/{token}");
        let (cookies, html) = visit(app, &cookies, &path, &ip).await;
        assert_not_altered(&html, "user_password_reset");
        refuse(app, "user_password_reset").await;
        let before = password_hash(app, id).await;
        let (status, text) = submit(
            app,
            &cookies,
            &path,
            &ip,
            &html,
            "user_password_reset",
            &[
                ("password", "b83b-Reset-Password-1"),
                ("confirm_password", "b83b-Reset-Password-1"),
            ],
        )
        .await;
        assert_refused(status, &text, "user_password_reset");
        assert_eq!(password_hash(app, id).await, before, "the password changed");
        assert!(
            PasswordResetToken::find_valid(&app.db, &token)
                .await
                .unwrap()
                .is_some(),
            "a refused reset spent the link"
        );
    });
}

/// The recovery page's first form is not altered (B364); a refusal is shown, and an
/// accepted post without script is told the flow needs it.
#[test]
fn b83b_the_recovery_form_is_not_altered_and_a_refusal_is_shown() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let ip = common::test_ip_for(&common::username("b83brecover"));
        let (cookies, html) = visit(app, "", "/user/recover", &ip).await;
        assert_not_altered(&html, "user_recover");
        assert!(
            html.contains(r#"<meta name="csrf-token""#),
            "the page's script still has its token"
        );
        refuse(app, "user_recover").await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/recover",
            &ip,
            &html,
            "user_recover",
            &[("identifier", "nobody-b83b")],
        )
        .await;
        assert_refused(status, &text, "user_recover");
        assert!(!text.contains("needs JavaScript"), "{text}");

        accept(app, "user_recover").await;
        let (cookies, html) = visit(app, &cookies, "/user/recover", &ip).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/recover",
            &ip,
            &html,
            "user_recover",
            &[("identifier", "nobody-b83b")],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("needs JavaScript"), "{text}");
    });
}

/// The API token page's create form is not altered (B364); a refusal creates no token,
/// and without script an accepted post creates one and shows it once.
#[test]
fn b83b_the_api_token_form_is_not_altered_and_a_refusal_creates_no_token() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (id, cookies, name) = b83b_user(app, "b83btoken", &[]).await;
        let ip = common::test_ip_for(&name);
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM api_tokens WHERE user_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        let (cookies, html) = visit(app, &cookies, "/user/tokens", &ip).await;
        assert_not_altered(&html, "user_api_token_create");
        refuse(app, "user_api_token_create").await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/tokens",
            &ip,
            &html,
            "user_api_token_create",
            &[
                ("name", "b83b key"),
                ("scope", "content:read"),
                ("expires_in_days", ""),
            ],
        )
        .await;
        assert_refused(status, &text, "user_api_token_create");
        assert_eq!(count().await, 0, "a refused create made a token");

        accept(app, "user_api_token_create").await;
        let (cookies, html) = visit(app, &cookies, "/user/tokens", &ip).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/user/tokens",
            &ip,
            &html,
            "user_api_token_create",
            &[
                ("name", "b83b key"),
                ("scope", "content:read"),
                ("expires_in_days", "30"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(count().await, 1, "the token was not created");
        // The value shown is the credential just issued: it authenticates as
        // this user's new token. Read from the input by id, so its classes
        // and attribute order do not matter.
        let shown = regex::Regex::new(
            r#"<input\b[^>]*\bid="api-token-value"[^>]*\breadonly\b[^>]*\bvalue="([0-9a-f]{64})""#,
        )
        .unwrap()
        .captures(&text)
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| panic!("the new token is shown once: {text}"));
        let token = trovato_kernel::models::api_token::ApiToken::find_by_token(&app.db, &shown)
            .await
            .unwrap()
            .expect("the shown value is a live token");
        assert_eq!(token.user_id, id, "the shown token is this user's");
        assert_eq!(
            token.name, "b83b key",
            "the shown token is the one just created"
        );
    });
}

/// A plugin's own form, served through `ApiResponse::form`, is the same
/// pipeline: `tap_form_alter` reaches it, `tap_form_validate` can refuse it on
/// the form, and `tap_form_submit` hears of a submission the plugin accepted.
#[test]
fn b83b_a_plugin_served_form_is_altered_refused_and_submitted() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        const FORM: &str = "test_plugin_api_note";
        let ip = common::test_ip_for("b83b_plugin_form");
        let submits = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM b83b_form_submits WHERE form_id = $1",
            )
            .bind(FORM)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        let before = submits().await;

        let (cookies, html) = visit(app, "", "/tpa/pipeline", &ip).await;
        assert_altered(&html, FORM);

        refuse(app, FORM).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/tpa/pipeline",
            &ip,
            &html,
            FORM,
            &[("message", "hello")],
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
        assert_refused(status, &text, FORM);
        assert!(
            !text.contains("tpa-pipeline-values"),
            "the plugin never heard: {text}"
        );
        assert_eq!(submits().await, before);

        accept(app, FORM).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/tpa/pipeline",
            &ip,
            &text,
            FORM,
            &[("message", "hello")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains("tpa-pipeline-values"), "{text}");
        assert_eq!(submits().await, before + 1, "tap_form_submit ran once");
    });
}

/// A plugin form callback that answers with a redirect is redirected, and
/// `tap_form_submit` runs only for a redirect the kernel follows: one it
/// refuses is a 500, and the submission did not happen.
#[test]
fn b489_a_plugin_form_redirect_is_submitted_only_when_followed() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        const FORM: &str = "test_plugin_api_note";
        let ip = common::test_ip_for("b489_plugin_form_redirect");
        let submits = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM b83b_form_submits WHERE form_id = $1",
            )
            .bind(FORM)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        accept(app, FORM).await;
        let mut expected = submits().await;
        for (message, status, submitted) in [
            ("redirect 200", StatusCode::INTERNAL_SERVER_ERROR, 0),
            ("redirect 303", StatusCode::SEE_OTHER, 1),
        ] {
            let (cookies, html) = visit(app, "", "/tpa/pipeline", &ip).await;
            let (got, text) = submit(
                app,
                &cookies,
                "/tpa/pipeline",
                &ip,
                &html,
                FORM,
                &[("message", message)],
            )
            .await;
            assert_eq!(got, status, "{message}: {text}");
            expected += submitted;
            assert_eq!(submits().await, expected, "{message}");
        }
    });
}

/// A plugin route does not accept a form it did not serve: the login form's
/// build id, posted with a good token, is refused as expired.
#[test]
fn b83b_a_plugin_route_refuses_a_kernel_forms_build_id() {
    run(|app| async move {
        let ip = common::test_ip_for("b83b_foreign_form");
        let (cookies, login) = visit(app, "", "/user/login", &ip).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/tpa/pipeline",
            &ip,
            &login,
            "user_login",
            &[("message", "hello")],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
        assert!(!text.contains("tpa-pipeline-values"));
    });
}

// =============================================================================
// B83c: the URL alias patterns screen (/admin/config/pathauto) goes through
// the same pipeline: the patterns form, and the one regenerate form every
// type's button submits
// =============================================================================

/// The patterns form.
const PATHAUTO_FORM: &str = "pathauto_form";

/// The regenerate form.
const REGENERATE_FORM: &str = "pathauto_regenerate_form";

/// The patterns form is a pipeline form, a reserved prefix is shown on the
/// field it was typed in with nothing saved, and a submission without the
/// form's build id is refused as expired.
#[test]
fn b83c_the_pathauto_patterns_form_is_a_pipeline_form() {
    run(|app| async move {
        ensure_types(app).await;
        let (_, cookies, _) = b83b_user(app, "b83c_pathauto", &["administer site"]).await;
        let ip = common::test_ip_for("b83c_pathauto");
        let field = format!("pattern.{PROBE}");
        let saved = || async {
            trovato_kernel::models::SiteConfig::get(&app.db, "pathauto_patterns")
                .await
                .unwrap()
        };
        let before = saved().await;

        let (cookies, html) = visit(app, &cookies, "/admin/config/pathauto", &ip).await;
        let form = common::form_in(&html, PATHAUTO_FORM).expect("the patterns form is built");
        assert!(form.contains(&format!(r#"name="{field}""#)), "{form}");
        assert!(
            form.contains(&format!(
                r#"form="{REGENERATE_FORM}" name="item_type" value="{PROBE}""#
            )),
            "each type's button submits the regenerate form with its type: {form}"
        );
        assert!(common::form_in(&html, REGENERATE_FORM).is_some());

        // A reserved prefix is shown on its field.
        let (status, text) = submit(
            app,
            &cookies,
            "/admin/config/pathauto",
            &ip,
            &html,
            PATHAUTO_FORM,
            &[(&field, "admin/[title]")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = form_of(&text, PATHAUTO_FORM);
        assert!(
            form.contains(&format!(r#"id="{field}-error""#))
                && form.contains(r#"aria-invalid="true""#)
                && form.contains("begins with a reserved path prefix"),
            "the refusal is shown on the field: {form}"
        );
        assert_eq!(saved().await, before, "a refused submission saves nothing");

        // Without its build id the submission is refused as expired. The
        // token is the one the form was shown again with: each is used once.
        let token = common::input_value_in(form, "_token").unwrap();
        let response = app
            .request_with_cookies(
                Request::post("/admin/config/pathauto")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(format!(
                        "_token={}&{field}=b83c%2F%5Btitle%5D",
                        urlencoding::encode(&token)
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(body_string(response).await.contains("expired"));
        assert_eq!(saved().await, before, "an expired submission saves nothing");
    });
}

/// A type's regenerate button asks first, and the confirmation, built under
/// the regenerate form's id, regenerates and says how many aliases changed.
#[test]
fn b83c_a_pathauto_regenerate_button_asks_first_and_then_regenerates() {
    run(|app| async move {
        ensure_types(app).await;
        let (_, cookies, _) = b83b_user(app, "b83c_regenerate", &["administer site"]).await;
        let ip = common::test_ip_for("b83c_regenerate");

        let (cookies, html) = visit(app, &cookies, "/admin/config/pathauto", &ip).await;
        let form = form_of(&html, REGENERATE_FORM);
        assert!(form.contains("?confirm"), "it asks first: {form}");
        let question = common::input_value_in(form, "_confirm").expect("the question");
        let label = common::input_value_in(form, "_confirm_label").expect("the label");

        // What a browser posts when the type's button is pressed.
        let (status, _) = submit(
            app,
            &cookies,
            "/admin/config/pathauto/regenerate?confirm",
            &ip,
            &html,
            REGENERATE_FORM,
            &[
                ("_confirm", &question),
                ("_confirm_label", &label),
                ("item_type", PROBE),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "it asks before acting");

        let (cookies, confirm) = visit(app, &cookies, "/admin/confirm", &ip).await;
        assert!(confirm.contains("Save pattern changes first"), "{confirm}");
        let (status, text) = submit(
            app,
            &cookies,
            "/admin/config/pathauto/regenerate",
            &ip,
            &confirm,
            REGENERATE_FORM,
            &[("item_type", PROBE)],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
        let (_, after) = visit(app, &cookies, "/admin/config/pathauto", &ip).await;
        assert!(
            after.contains("created or updated for"),
            "the result is flashed: {after}"
        );
    });
}

// -----------------------------------------------------------------------------
// B83c: admin forms built and checked through `routes::admin_form` reach all
// three form taps, `tap_form_submit` included, which they never did before.
// -----------------------------------------------------------------------------

/// An admin form is altered by `tap_form_alter`, refused on the form by
/// `tap_form_validate` with nothing saved, and once saved is heard of by
/// `tap_form_submit` exactly once.
#[test]
fn b83c_admin_forms_are_altered_refused_and_submitted() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (_, cookies) = admin(app, "b83cadmintaps").await;
        let ip = common::test_ip_for("b83cadmintaps");
        let mark = Uuid::new_v4().simple().to_string();
        let pattern = format!("b83c{mark}%");
        let alias = format!("/b83c-{mark}");
        let db = app.db.clone();
        let (p, a) = (pattern.clone(), alias.clone());
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM access_rule WHERE pattern = $1")
                .bind(p)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                .bind(a)
                .execute(&db)
                .await;
        });
        let cases: [(&'static str, &str, Vec<(&str, &str)>, &str); 2] = [
            (
                "access_rule_form",
                "/admin/people/rules/add",
                vec![
                    ("status", "deny"),
                    ("rule_type", "username"),
                    ("pattern", &pattern),
                ],
                "SELECT count(*) FROM access_rule WHERE pattern = $1",
            ),
            (
                "url_alias_form",
                "/admin/structure/aliases/add",
                vec![
                    ("source", "/b83c-source"),
                    ("alias", &alias),
                    ("language", "en"),
                ],
                "SELECT count(*) FROM url_alias WHERE alias = $1",
            ),
        ];
        for (form_id, uri, fields, saved_sql) in cases {
            let key = if form_id == "access_rule_form" {
                pattern.as_str()
            } else {
                alias.as_str()
            };
            let saved = || async {
                sqlx::query_scalar::<_, i64>(saved_sql)
                    .bind(key)
                    .fetch_one(&app.db)
                    .await
                    .unwrap()
            };
            let submits = || async {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM b83b_form_submits WHERE form_id = $1",
                )
                .bind(form_id)
                .fetch_one(&app.db)
                .await
                .unwrap()
            };
            let before = submits().await;

            let (cookies, html) = visit(app, &cookies, uri, &ip).await;
            assert_altered(&html, form_id);

            refuse(app, form_id).await;
            let (status, text) = submit(app, &cookies, uri, &ip, &html, form_id, &fields).await;
            assert_refused(status, &text, form_id);
            assert_eq!(
                saved().await,
                0,
                "{form_id}: a refused submission was saved"
            );
            assert_eq!(
                submits().await,
                before,
                "{form_id}: tap_form_submit heard a refusal"
            );

            accept(app, form_id).await;
            let (cookies, html) = visit(app, &cookies, uri, &ip).await;
            let (status, text) = submit(app, &cookies, uri, &ip, &html, form_id, &fields).await;
            assert!(status.is_redirection(), "{form_id}: {status}: {text}");
            assert_eq!(saved().await, 1, "{form_id}: the submission was not saved");
            assert_eq!(
                submits().await,
                before + 1,
                "{form_id}: tap_form_submit ran once"
            );
        }
    });
}

// =============================================================================
// B83c: the site and search settings, the reports' filters and the timers
// forms, the plugin list and the dashboard's log out button go through the
// same pipeline
// =============================================================================

/// POST `body` to `uri` as a browser from `ip`, returning the status and the
/// page, `&#x2F;` read as `/`.
async fn post_body(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    ip: &str,
    body: String,
) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ACCEPT, "text/html")
                .header("x-forwarded-for", ip)
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await.replace("&#x2F;", "/"))
}

/// A POST of `fields` with the form's token but no build id is refused as
/// expired.
async fn assert_expired_without_build_id(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    ip: &str,
    form: &str,
    fields: &str,
) {
    let token = common::input_value_in(form, "_token").expect("the form carries a token");
    let (status, text) = post_body(
        app,
        cookies,
        uri,
        ip,
        format!("_token={}&{fields}", urlencoding::encode(&token)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {text}");
    assert!(text.contains("expired"), "{uri}: {text}");
}

/// A listing's filter and sort are GET pipeline forms: no token, no build id.
fn assert_get_pipeline_form(html: &str, form_id: &str) {
    let form = common::form_in(html, form_id).unwrap_or_else(|| panic!("no {form_id}: {html}"));
    assert!(form.contains("data-form-pipeline"), "{form}");
    assert!(form.contains(r#"method="get""#), "{form}");
    assert!(!form.contains("_form_build_id"), "{form}");
}

/// The site settings and test email forms are pipeline forms; a bad site
/// email is shown on its field with nothing saved; a post without the build
/// id is refused as expired.
#[test]
fn b83c_the_site_settings_forms_are_pipeline_forms() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83c_site").await;
        let ip = common::test_ip_for("b83c_site");
        let before = trovato_kernel::models::SiteConfig::site_mail(&app.db)
            .await
            .unwrap_or_default();

        let (cookies, html) = visit(app, &cookies, "/admin/config/site", &ip).await;
        let form = common::form_in(&html, "site_settings_form").expect("the settings form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        for name in [
            "site_name",
            "site_slogan",
            "site_mail",
            "front_page",
            "items_per_page",
            "registration_mode",
            "notify_admin_on_register",
            "update_check",
            "count_content_views",
        ] {
            assert!(form.contains(&format!(r#"name="{name}""#)), "{name}");
        }
        assert!(common::form_in(&html, "site_test_email_form").is_some());
        assert!(common::form_in(&html, "site_maintenance_form").is_some());

        let (status, text) = submit(
            app,
            &cookies,
            "/admin/config/site",
            &ip,
            &html,
            "site_settings_form",
            &[
                ("site_name", "B83c site"),
                ("site_mail", "not-an-address"),
                ("registration_mode", "open"),
            ],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = form_of(&text, "site_settings_form");
        assert!(
            form.contains(r#"id="site_mail-error""#)
                && form.contains(r#"aria-invalid="true""#)
                && form.contains("Please enter a valid email address."),
            "the refusal is shown on the field: {form}"
        );
        assert_eq!(
            trovato_kernel::models::SiteConfig::site_mail(&app.db)
                .await
                .unwrap_or_default(),
            before,
            "a refused submission saves nothing"
        );

        assert_expired_without_build_id(
            app,
            &cookies,
            "/admin/config/site",
            &ip,
            form,
            "site_name=B83c&site_mail=b83c%40example.test&registration_mode=open",
        )
        .await;
        let (cookies, html) = visit(app, &cookies, "/admin/config/site", &ip).await;
        assert_expired_without_build_id(
            app,
            &cookies,
            "/admin/config/site/test-email",
            &ip,
            form_of(&html, "site_test_email_form"),
            "op=",
        )
        .await;
    });
}

/// The search settings form is a pipeline form; a fraction in a whole
/// number field is shown on that field; a post without the build id is
/// refused as expired.
#[test]
fn b83c_the_search_settings_form_is_a_pipeline_form() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83c_search").await;
        let ip = common::test_ip_for("b83c_search");
        let (cookies, html) = visit(app, &cookies, "/admin/config/search", &ip).await;
        let form = common::form_in(&html, "search_settings_form").expect("the settings form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        assert!(form.contains(r#"name="results_per_page""#), "{form}");
        assert!(form.contains(r#"name="priority_keyword""#), "{form}");

        let (status, text) = submit(
            app,
            &cookies,
            "/admin/config/search",
            &ip,
            &html,
            "search_settings_form",
            &[("results_per_page", "2.5")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = form_of(&text, "search_settings_form");
        assert!(
            form.contains(r#"id="results_per_page-error""#)
                && form.contains(r#"aria-invalid="true""#)
                && form.contains("Results per page must be a whole number in range."),
            "the refusal is shown on the field: {form}"
        );

        assert_expired_without_build_id(
            app,
            &cookies,
            "/admin/config/search",
            &ip,
            form,
            "results_per_page=10",
        )
        .await;
    });
}

/// The timers listing's filter and sort are GET pipeline forms and its row
/// buttons submit one pipeline form; the edit form shows a bad time on its
/// field; the throttles form and the row buttons refuse a post without the
/// build id.
#[test]
fn b83c_the_timers_forms_are_pipeline_forms() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83c_timers").await;
        let ip = common::test_ip_for("b83c_timers");
        let owner = format!("b83c_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let db = app.db.clone();
        let o = owner.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM scheduled_timer WHERE owner = $1")
                .bind(o)
                .execute(&db)
                .await;
        });
        let request = trovato_kernel::timer::TimerRequest {
            name: "b83c:probe".to_string(),
            run_at: chrono::Utc::now().timestamp() + 3600,
            repeat_secs: None,
            payload: json!({}),
        };
        let settings = trovato_kernel::timer::TimerSettings {
            max_per_plugin: 100_000,
            ..trovato_kernel::timer::TimerSettings::default()
        };
        let id = trovato_kernel::timer::set(&app.db, &owner, &request, &settings)
            .await
            .unwrap()
            .id;

        let list = format!("/admin/reports/timers?owner={owner}");
        let (cookies, html) = visit(app, &cookies, &list, &ip).await;
        assert_get_pipeline_form(&html, "list-filter");
        assert_get_pipeline_form(&html, "list-sort");
        let filter = common::form_in(&html, "list-filter").unwrap();
        assert!(filter.contains(r#"name="owner""#) && filter.contains(r#"name="status""#));
        assert!(common::form_in(&html, "timer_actions_form").is_some());
        assert!(
            html.contains(&format!(
                r#"form="timer_actions_form" formaction="/admin/reports/timers/{id}/pause""#
            )),
            "{html}"
        );

        let edit = format!("/admin/reports/timers/{id}/edit");
        let (cookies, html) = visit(app, &cookies, &edit, &ip).await;
        assert!(
            common::form_in(&html, "timer_edit_form").is_some(),
            "{html}"
        );
        let (status, text) = submit(
            app,
            &cookies,
            &edit,
            &ip,
            &html,
            "timer_edit_form",
            &[("run_at", "not a time"), ("repeat_secs", "")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = form_of(&text, "timer_edit_form");
        assert!(
            form.contains(r#"id="run_at-error""#)
                && form.contains(r#"aria-invalid="true""#)
                && form.contains("Enter the next run as a date and time."),
            "the refusal is shown on the field: {form}"
        );

        let (cookies, html) = visit(app, &cookies, "/admin/reports/timers/settings", &ip).await;
        assert_expired_without_build_id(
            app,
            &cookies,
            "/admin/reports/timers/settings",
            &ip,
            form_of(&html, "timer_settings_form"),
            "max_concurrent=1",
        )
        .await;
        // A row button without the form's build id changes nothing.
        let (cookies, html) = visit(app, &cookies, &list, &ip).await;
        assert_expired_without_build_id(
            app,
            &cookies,
            &format!("/admin/reports/timers/{id}/pause"),
            &ip,
            form_of(&html, "timer_actions_form"),
            "op=",
        )
        .await;
        let status: String = sqlx::query_scalar("SELECT status FROM scheduled_timer WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(status, "scheduled");
    });
}

/// The site log's and the audit log's filter and sort are GET pipeline
/// forms.
#[test]
fn b83c_the_log_filters_are_pipeline_forms() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83c_logs").await;
        let ip = common::test_ip_for("b83c_logs");
        let (cookies, log) = visit(app, &cookies, "/admin/reports/log", &ip).await;
        assert_get_pipeline_form(&log, "list-filter");
        assert_get_pipeline_form(&log, "list-sort");
        let filter = common::form_in(&log, "list-filter").unwrap();
        assert!(filter.contains(r#"name="level""#) && filter.contains(r#"name="type""#));
        let (_, audit) = visit(app, &cookies, "/admin/reports/audit", &ip).await;
        assert_get_pipeline_form(&audit, "list-filter");
        assert_get_pipeline_form(&audit, "list-sort");
    });
}

/// The plugin list's buttons submit one pipeline form, which refuses a post
/// without its build id.
#[test]
fn b83c_the_plugin_toggle_form_is_a_pipeline_form() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83c_plugins").await;
        let ip = common::test_ip_for("b83c_plugins");
        let (cookies, html) = visit(app, &cookies, "/admin/plugins", &ip).await;
        let form = common::form_in(&html, "plugin_toggle_form").expect("the toggle form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        assert!(
            html.contains(r#"form="plugin_toggle_form" name="disable" value="#)
                || html.contains(r#"form="plugin_toggle_form" name="enable" value="#),
            "each button submits the one form: {html}"
        );
        assert_expired_without_build_id(
            app,
            &cookies,
            "/admin/plugins/toggle",
            &ip,
            form,
            "disable=trovato_redirects",
        )
        .await;
    });
}

/// The dashboard's log out button is drawn by the form renderer, carries only
/// its token (log out checks nothing else), and pressing it signs the user
/// out.
#[test]
fn b83c_the_dashboard_log_out_button_is_a_pipeline_form_and_signs_out() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83c_logout").await;
        let ip = common::test_ip_for("b83c_logout");
        let (cookies, html) = visit(app, &cookies, "/admin", &ip).await;
        let form = common::form_in(&html, "dashboard_logout_form").expect("the log out form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        assert!(form.contains(r#"action="/user/logout""#), "{form}");
        assert!(
            !form.contains("_form_build_id"),
            "log out saves no form state: {form}"
        );
        let token = common::input_value_in(form, "_token").expect("the token");
        let response = app
            .request_with_cookies(
                Request::post("/user/logout")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(format!(
                        "_token={}",
                        urlencoding::encode(&token)
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let response = app
            .request_with_cookies(
                Request::get("/admin")
                    .header("x-forwarded-for", &ip)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_ne!(response.status(), StatusCode::OK, "signed out");
    });
}

/// A form left open in one tab still submits after the user has read several
/// pages in another: each page view mints tokens of its own (its forms, its
/// meta tag, its Log out form), and they must not push the open form's token
/// out of the session.
#[test]
fn an_open_form_outlives_browsing_in_another_tab() {
    run(|app| async move {
        // The access rule form is one the fixture may be told to refuse.
        common::hold_until_cleanup(B83B.lock().await);
        let (_, cookies) = admin(app, "open_form_tab").await;
        let ip = common::test_ip_for("open_form_tab");
        let pattern = format!("opentab{}%", Uuid::new_v4().simple());
        let db = app.db.clone();
        let p = pattern.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM access_rule WHERE pattern = $1")
                .bind(p)
                .execute(&db)
                .await;
        });
        let uri = "/admin/people/rules/add";
        let (cookies, html) = visit(app, &cookies, uri, &ip).await;
        // Eight ordinary pages: each spends a token on its meta tag and one
        // on its Log out form.
        for _ in 0..8 {
            let _ = visit(app, &cookies, "/", &ip).await;
        }
        let (status, text) = submit(
            app,
            &cookies,
            uri,
            &ip,
            &html,
            "access_rule_form",
            &[
                ("status", "deny"),
                ("rule_type", "username"),
                ("pattern", &pattern),
            ],
        )
        .await;
        assert!(status.is_redirection(), "{status}: {text}");
    });
}

/// A signed-in page view saves no form state for the header's log out form,
/// which log out would never read, and the form still signs the user out.
#[test]
fn a_signed_in_page_view_saves_no_log_out_state() {
    run(|app| async move {
        let (_, cookies) = admin(app, "logout_no_state").await;
        let ip = common::test_ip_for("logout_no_state");
        // Counted before and after, so rows an older build left in a reused
        // database do not count against this one.
        let saved = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM form_state_cache \
                 WHERE form_id IN ('site_logout_form', 'dashboard_logout_form')",
            )
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        let before = saved().await;
        let (_, html) = visit(app, &cookies, "/user/profile", &ip).await;
        let (_, dashboard) = visit(app, &cookies, "/admin", &ip).await;
        let form = common::form_in(&html, "site_logout_form").expect("the header's log out form");
        assert!(common::input_value_in(form, "_token").is_some(), "{form}");
        assert!(!form.contains("_form_build_id"), "{form}");
        assert!(
            common::form_in(&dashboard, "dashboard_logout_form").is_some(),
            "the dashboard's log out form"
        );
        assert_eq!(saved().await, before, "no log out form saves state");
    });
}

// =============================================================================
// B83c: the people screens (users, an account's cancel and delete, roles,
// permissions), an account's sessions, the recovery settings and the admin
// preferences go through the same pipeline
// =============================================================================

/// POST `uri` with the CSRF token of `form` (a pipeline form shown on the
/// page) and `fields`, but not its build id: what a form whose saved state is
/// gone sends.
async fn post_without_build_id(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    ip: &str,
    form: &str,
    fields: &str,
) -> (StatusCode, String) {
    let token = common::input_value_in(form, "_token").expect("the form carries a token");
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ACCEPT, "text/html")
                .header("x-forwarded-for", ip)
                .body(Body::from(format!(
                    "_token={}{fields}",
                    urlencoding::encode(&token)
                )))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// `form_id` on `text` shows `message` on its field `field`.
fn assert_field_error(text: &str, form_id: &str, field: &str, message: &str) {
    let form = form_of(text, form_id);
    assert!(
        form.contains(&format!(r#"id="{field}-error""#))
            && form.contains(r#"aria-invalid="true""#)
            && form.contains(message),
        "{form_id}: {message:?} is not shown on {field}: {form}"
    );
}

/// The user and role forms are pipeline forms that show a missing name on
/// their name field, and refuse a submission without a build id as expired,
/// saving nothing.
#[test]
fn b83c_the_user_and_role_forms_are_pipeline_forms() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83cpeople").await;
        let ip = common::test_ip_for("b83cpeople");
        let name = common::username("b83cpeoplenew");
        let role = format!("B83cRole{}", &Uuid::new_v4().simple().to_string()[..12]);

        let cases = [
            (
                "user_form",
                "/admin/people/add",
                format!("&name={name}&mail={name}%40test.local&password=correct-horse-battery"),
                "Username is required.",
            ),
            (
                "role_form",
                "/admin/people/roles/add",
                format!("&name={role}"),
                "Role name is required.",
            ),
        ];
        for (form_id, uri, valid, required) in cases {
            let (cookies, html) = visit(app, &cookies, uri, &ip).await;
            assert!(
                common::form_in(&html, form_id).is_some(),
                "{form_id} is built: {html}"
            );
            let (status, text) =
                submit(app, &cookies, uri, &ip, &html, form_id, &[("name", "")]).await;
            assert_eq!(status, StatusCode::OK, "{form_id}: {text}");
            assert_field_error(&text, form_id, "name", required);

            let (status, text) =
                post_without_build_id(app, &cookies, uri, &ip, form_of(&text, form_id), &valid)
                    .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{form_id}: {text}");
            assert!(text.contains("expired"), "{form_id}: {text}");
        }
        let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let roles: i64 = sqlx::query_scalar("SELECT count(*) FROM roles WHERE name = $1")
            .bind(&role)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(
            (users, roles),
            (0, 0),
            "an expired submission saves nothing"
        );
    });
}

/// A user's and a role's delete buttons are links to a confirmation at the
/// delete address, whose pipeline form deletes; one posted without its build
/// id is refused as expired and deletes nothing.
#[test]
fn b83c_user_and_role_deletes_confirm_on_a_pipeline_form() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83cdeletes").await;
        let ip = common::test_ip_for("b83cdeletes");
        let (victim, _, _) = b83b_user(app, "b83cdelvictim", &[]).await;
        let role = common::create_test_role(
            app,
            &format!("B83cDel{}", &Uuid::new_v4().simple().to_string()[..12]),
        )
        .await;

        let cases = [
            (
                "user_delete_form",
                format!("/admin/people/{victim}/delete"),
                "SELECT count(*) FROM users WHERE id = $1",
                victim,
            ),
            (
                "role_delete_form",
                format!("/admin/people/roles/{role}/delete"),
                "SELECT count(*) FROM roles WHERE id = $1",
                role,
            ),
        ];
        for (form_id, uri, exists_sql, id) in cases {
            let exists = || async {
                sqlx::query_scalar::<_, i64>(exists_sql)
                    .bind(id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap()
            };
            if form_id == "role_delete_form" {
                let (_, listing) = visit(app, &cookies, "/admin/people/roles", &ip).await;
                assert!(
                    listing.contains(&format!(r#"href="{uri}""#)),
                    "{form_id}: the list links to the confirmation: {listing}"
                );
            }
            let (cookies, html) = visit(app, &cookies, &uri, &ip).await;
            let form = common::form_in(&html, form_id)
                .unwrap_or_else(|| panic!("{form_id} is built: {html}"));

            let (status, text) = post_without_build_id(app, &cookies, &uri, &ip, form, "").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{form_id}: {text}");
            assert!(text.contains("expired"), "{form_id}: {text}");
            assert_eq!(exists().await, 1, "{form_id}: an expired delete deleted");

            // A fresh page: each token is used once.
            let (cookies, html) = visit(app, &cookies, &uri, &ip).await;
            let (status, text) = submit(app, &cookies, &uri, &ip, &html, form_id, &[]).await;
            assert!(status.is_redirection(), "{form_id}: {status}: {text}");
            assert_eq!(exists().await, 0, "{form_id}: the confirmed delete did not");
        }
    });
}

/// The account cancel form shows a missing choice on its field and refuses
/// a submission without a build id as expired, cancelling nothing.
#[test]
fn b83c_the_account_cancel_form_is_a_pipeline_form() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83ccancel").await;
        let ip = common::test_ip_for("b83ccancel");
        let (target, _, _) = b83b_user(app, "b83ccanceltarget", &[]).await;
        let uri = format!("/admin/people/{target}/cancel");
        let status = || async {
            sqlx::query_scalar::<_, i16>("SELECT status FROM users WHERE id = $1")
                .bind(target)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let before = status().await;

        let (cookies, html) = visit(app, &cookies, &uri, &ip).await;
        assert!(
            common::form_in(&html, "user_cancel_form").is_some(),
            "{html}"
        );
        let (code, text) = submit(app, &cookies, &uri, &ip, &html, "user_cancel_form", &[]).await;
        assert_eq!(code, StatusCode::OK, "{text}");
        assert_field_error(
            &text,
            "user_cancel_form",
            "method",
            "Choose how to cancel the account.",
        );

        let (code, text) = post_without_build_id(
            app,
            &cookies,
            &uri,
            &ip,
            form_of(&text, "user_cancel_form"),
            "&method=block",
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
        assert_eq!(status().await, before, "an expired cancel changed nothing");
    });
}

/// The permissions grid keeps its checkboxes, which join the pipeline form
/// with `form=`; a save without the form's build id is refused as expired.
#[test]
fn b83c_the_permissions_grid_submits_a_pipeline_form() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83cperms").await;
        let ip = common::test_ip_for("b83cperms");
        let uri = "/admin/people/permissions";

        let (cookies, html) = visit(app, &cookies, uri, &ip).await;
        let form = common::form_in(&html, "permissions_form").expect("the form is built");
        assert!(
            html.contains(r#"form="permissions_form""#),
            "the grid's inputs join the form: {html}"
        );

        let (status, text) = post_without_build_id(app, &cookies, uri, &ip, form, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
    });
}

/// The admin preferences form shows an unknown language on its field and
/// refuses a submission without a build id as expired; the sign out button
/// joins it with `form=`, so the page has no other form.
#[test]
fn b83c_the_admin_preferences_form_is_a_pipeline_form() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83cprefs").await;
        let ip = common::test_ip_for("b83cprefs");
        let uri = "/admin/preferences";
        let form_id = "admin_preferences_form";

        let (cookies, html) = visit(app, &cookies, uri, &ip).await;
        assert!(common::form_in(&html, form_id).is_some(), "{html}");
        assert!(
            html.contains(&format!(r#"form="{form_id}" formaction="/user/logout""#)),
            "the sign out button sends this form's token: {html}"
        );

        let (status, text) = submit(
            app,
            &cookies,
            uri,
            &ip,
            &html,
            form_id,
            &[("theme", "dark"), ("language", "zz-nowhere")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_field_error(
            &text,
            form_id,
            "language",
            "Choose one of the languages listed.",
        );

        let (status, text) = post_without_build_id(
            app,
            &cookies,
            uri,
            &ip,
            form_of(&text, form_id),
            "&theme=dark&language=en",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
    });
}

/// The recovery settings form and an account's sessions form (one form,
/// each revoke button posting it to its own address) are pipeline forms that
/// refuse a submission without a build id as expired. Neither has a field
/// that can be wrong: the recovery paths are checkboxes, a revoke has none.
#[test]
fn b83c_the_recovery_and_sessions_forms_are_pipeline_forms() {
    run(|app| async move {
        let (_, cookies) = admin(app, "b83crecovery").await;
        let ip = common::test_ip_for("b83crecovery");
        let (subject, subject_cookies, _) = b83b_user(app, "b83csessions", &[]).await;
        // A session is listed from its first request after the sign in.
        visit(app, &subject_cookies, "/user/profile", &ip).await;

        let (cookies, html) = visit(app, &cookies, "/admin/recovery", &ip).await;
        let form = common::form_in(&html, "admin_recovery_form").expect("the form is built");
        let (status, text) =
            post_without_build_id(app, &cookies, "/admin/recovery", &ip, form, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");

        let sessions = || async { app.state.session_registry().list(subject).await.unwrap() };
        let device = sessions().await[0].device_id;
        let page = format!("/admin/users/{subject}/sessions");
        let revoke = format!("/admin/users/{subject}/sessions/{device}/revoke");
        let (cookies, html) = visit(app, &cookies, &page, &ip).await;
        let form = common::form_in(&html, "admin_sessions_form").expect("the form is built");
        assert!(
            html.contains(&format!(
                r#"form="admin_sessions_form" formaction="{revoke}""#
            )),
            "each button posts the one form to its session: {html}"
        );
        let (status, text) = post_without_build_id(app, &cookies, &revoke, &ip, form, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
        assert_eq!(
            sessions().await.len(),
            1,
            "an expired revoke signs nobody out"
        );

        let (cookies, html) = visit(app, &cookies, &page, &ip).await;
        let (status, text) = submit(
            app,
            &cookies,
            &revoke,
            &ip,
            &html,
            "admin_sessions_form",
            &[],
        )
        .await;
        assert!(status.is_redirection(), "{status}: {text}");
        assert!(
            sessions().await.is_empty(),
            "the revoke signs the session out"
        );
    });
}

// =============================================================================
// B83c: the site-wide and front-end GET forms: a gather's exposed filters,
// the site search (its page and the page-not-found page), and the admin
// banner search, command palette and search results page. Each is a GET
// pipeline form: built through FormService (so `tap_form_alter` runs) with no
// token and no saved state. The installer's two POST forms are tested in
// zz_operator_cli_test, which runs a site that is not yet installed.
// =============================================================================

/// The GET forms of this block; none may ever have a saved state.
const GET_FORMS: [&str; 5] = [
    "gather_exposed_filters",
    "search_form",
    "admin_search_form",
    "admin_palette_form",
    "admin_search_page_form",
];

/// `id`'s form on `html`, asserted to be a GET pipeline form with no token
/// or build id.
fn get_form<'a>(html: &'a str, id: &str) -> &'a str {
    let form = common::form_in(html, id).unwrap_or_else(|| panic!("no form {id}: {html}"));
    assert!(form.contains(r#"method="get""#), "{id}: {form}");
    assert!(form.contains("data-form-pipeline"), "{id}: {form}");
    assert!(
        !form.contains(r#"name="_token""#) && !form.contains(r#"name="_form_build_id""#),
        "{id}: a GET form carries no token and no build id: {form}"
    );
    form
}

/// How many saved states the GET forms have: building one saves nothing.
async fn get_form_states(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM form_state_cache WHERE form_id = ANY($1)")
        .bind(GET_FORMS.map(str::to_string).to_vec())
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A gather's exposed filters are a GET pipeline form to the listing, the
/// filter named as the gather reads it and holding the value asked for, with
/// Apply and a Clear link.
#[test]
fn b83c_a_gathers_exposed_filters_are_a_get_pipeline_form() {
    run(|app| async move {
        let (_, cookies, _) = b83b_user(app, "b83c_gather", &["access content"]).await;
        let ip = common::test_ip_for("b83c_gather");
        let query: trovato_kernel::gather::types::GatherQuery = serde_json::from_value(json!({
            "query_id": "b83c_exposed_probe",
            "label": "Exposed probe",
            "definition": {
                "base_table": "item",
                "item_type": "conference",
                "filters": [{
                    "field": "title",
                    "operator": "contains",
                    "value": "",
                    "exposed": true,
                    "exposed_label": "Title contains"
                }],
                "sorts": [{ "field": "title", "direction": "asc", "nulls": null }]
            },
            "display": { "format": "list", "items_per_page": 2, "pager": { "enabled": true, "zero_based": false } },
            "plugin": "core"
        }))
        .expect("gather deserializes");
        app.state
            .gather()
            .register_query(query)
            .await
            .expect("register gather");
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ =
                sqlx::query("DELETE FROM site_gather_query WHERE query_id = 'b83c_exposed_probe'")
                    .execute(&pool)
                    .await;
        });

        let (_, html) = visit(
            app,
            &cookies,
            "/gather/b83c_exposed_probe?title=Zed&op=Apply",
            &ip,
        )
        .await;
        let form = get_form(&html, "gather_exposed_filters");
        assert!(
            form.contains(r#"action="/gather/b83c_exposed_probe""#),
            "{form}"
        );
        assert!(form.contains("gather-exposed-filters"), "{form}");
        assert!(form.contains(r#"for="title""#) && form.contains("Title contains"));
        assert!(
            form.contains(r#"name="title""#) && form.contains(r#"value="Zed""#),
            "the filter keeps its value: {form}"
        );
        assert!(form.contains("Apply"), "{form}");
        assert!(
            form.contains(r#"href="/gather/b83c_exposed_probe" class="btn btn--secondary">Clear"#),
            "{form}"
        );
        assert_eq!(get_form_states(app).await, 0);
    });
}

/// The search page's box and the page-not-found page's are the one search
/// form, a GET pipeline form to `/search`.
#[test]
fn b83c_the_site_search_forms_are_get_pipeline_forms() {
    run(|app| async move {
        let (_, cookies, _) = b83b_user(app, "b83c_search", &["search content"]).await;
        let ip = common::test_ip_for("b83c_search");

        let (_, html) = visit(app, &cookies, "/search?q=b83c+probe", &ip).await;
        let form = get_form(&html, "search_form");
        assert!(form.contains(r#"action="/search""#), "{form}");
        assert!(form.contains("search-form"), "{form}");
        assert!(
            form.contains(r#"type="search""#)
                && form.contains(r#"name="q""#)
                && form.contains(r#"value="b83c probe""#)
                && form.contains(r#"placeholder="Search...""#)
                && form.contains(r#"aria-label="Search""#),
            "the query is kept in the search field: {form}"
        );

        let response = app
            .request_with_cookies(
                Request::get("/b83c-no-such-page")
                    .header(header::ACCEPT, "text/html")
                    .header("x-forwarded-for", &ip)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let html = body_string(response).await.replace("&#x2F;", "/");
        let form = get_form(&html, "search_form");
        assert!(
            form.contains("error-page__search") && form.contains(r#"role="search""#),
            "{form}"
        );
        assert!(form.contains("Search this site"), "{form}");
        assert_eq!(get_form_states(app).await, 0);
    });
}

/// Every admin page's banner search and command palette are GET pipeline
/// forms that keep the ids the palette script drives, and the search results
/// page asks again through its own; none of them saves a state.
#[test]
fn b83c_the_admin_search_forms_are_get_pipeline_forms() {
    run_refusing(|app| async move {
        let (_, cookies, _) =
            b83b_user(app, "b83c_admin_search", &["access administration pages"]).await;
        let ip = common::test_ip_for("b83c_admin_search");

        let (_, html) = visit(app, &cookies, "/admin/search?q=menu", &ip).await;
        let banner = get_form(&html, "admin_search_form");
        assert!(banner.contains(r#"action="/admin/search""#), "{banner}");
        assert!(banner.contains("admin-search"), "{banner}");
        assert!(
            banner.contains(r#"id="admin-search-q""#) && banner.contains(r#"value="menu""#),
            "the banner keeps the query: {banner}"
        );
        let palette = get_form(&html, "admin_palette_form");
        for id in [
            "admin-palette-q",
            "admin-palette-results",
            "admin-palette-count",
        ] {
            assert!(
                palette.contains(&format!(r#"id="{id}""#)),
                "{id}: {palette}"
            );
        }
        assert!(palette.contains("data-palette-close"), "{palette}");
        let page = get_form(&html, "admin_search_page_form");
        assert!(
            page.contains("search-page-form") && page.contains(r#"aria-label="Search again""#),
            "{page}"
        );
        assert!(
            page.contains(r#"name="q""#) && page.contains("Search for"),
            "{page}"
        );
        assert_eq!(get_form_states(app).await, 0);
    });
}

// =============================================================================
// What plugins hear: inputs drawn outside a form's own elements, a confirmed
// submission, the settings saved without a field of their own, AJAX saves,
// and refusals on forms with nothing to show them beside
// =============================================================================

/// The values the fixture's `tap_form_submit` last recorded for `form_id`,
/// and how many submissions it has recorded for it.
async fn last_submit(app: &TestApp, form_id: &str) -> (i64, Value) {
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM b83b_form_submits WHERE form_id = $1")
            .bind(form_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    let values: Option<String> = sqlx::query_scalar(
        "SELECT submitted_values FROM b83b_form_submits WHERE form_id = $1 \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(form_id)
    .fetch_optional(&app.db)
    .await
    .unwrap();
    (
        count,
        values
            .map(|v| serde_json::from_str(&v).unwrap())
            .unwrap_or(Value::Null),
    )
}

/// The name, value pairs a browser would post for the inputs on `html` that
/// join the form `form_id` through their `form` attribute: hidden inputs, and
/// checkboxes that are checked.
fn associated_inputs(html: &str, form_id: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("<input") {
        let end = rest[at..].find('>').unwrap() + at;
        let tag = &rest[at..=end];
        rest = &rest[end..];
        if !tag.contains(&format!(r#"form="{form_id}""#)) {
            continue;
        }
        let attr = |name: &str| {
            let needle = format!(r#"{name}=""#);
            tag.find(&needle).map(|i| {
                let v = &tag[i + needle.len()..];
                v[..v.find('"').unwrap()].to_string()
            })
        };
        let (Some(name), Some(value)) = (attr("name"), attr("value")) else {
            continue;
        };
        if tag.contains(r#"type="checkbox""#) && !tag.contains(" checked") {
            continue;
        }
        out.push((name, value));
    }
    out
}

/// The row checkboxes of the content list and the permission grid sit
/// outside their forms' own elements and join them with `form=`; a plugin's
/// `tap_form_submit` still hears what they posted. So does a bulk delete that
/// went through the confirmation page.
#[test]
fn inputs_drawn_outside_the_form_and_a_confirmed_submission_reach_plugins() {
    run_refusing(|app| async move {
        ensure_types(app).await;
        let (uid, cookies) = admin(app, "outside_inputs").await;
        let ip = common::test_ip_for("outside_inputs");
        let tag = Uuid::new_v4().simple().to_string();
        let a = seed_titled(
            app,
            PROBE,
            uid,
            &format!("Outside A {tag}"),
            json!({}),
            None,
        )
        .await;
        let b = seed_titled(
            app,
            PROBE,
            uid,
            &format!("Outside B {tag}"),
            json!({}),
            None,
        )
        .await;
        let ids = [a.to_string(), b.to_string()];

        // A bulk action done at once.
        let uri = format!("/admin/content?q={tag}");
        let (cookies, html) = visit(app, &cookies, &uri, &ip).await;
        let (before, _) = last_submit(app, "content_bulk_form").await;
        let (status, text) = submit(
            app,
            &cookies,
            "/admin/content/bulk?confirm=delete",
            &ip,
            &html,
            "content_bulk_form",
            &[
                ("action", "unpublish"),
                ("ids[]", &ids[0]),
                ("ids[]", &ids[1]),
            ],
        )
        .await;
        assert!(status.is_redirection(), "{status}: {text}");
        let (after, values) = last_submit(app, "content_bulk_form").await;
        assert_eq!(after, before + 1);
        assert_eq!(values["action"], "unpublish", "{values}");
        assert_eq!(values["ids"], json!(ids), "{values}");

        // A bulk delete, asked first and then confirmed.
        let (cookies, html) = visit(app, &cookies, &uri, &ip).await;
        let (status, _) = submit(
            app,
            &cookies,
            "/admin/content/bulk?confirm=delete",
            &ip,
            &html,
            "content_bulk_form",
            &[("action", "delete"), ("ids[]", &ids[0]), ("ids[]", &ids[1])],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "it asks first");
        let (cookies, confirm) = visit(app, &cookies, "/admin/confirm", &ip).await;
        let (status, text) = submit(
            app,
            &cookies,
            "/admin/content/bulk",
            &ip,
            &confirm,
            "content_bulk_form",
            &[("action", "delete"), ("ids[]", &ids[0]), ("ids[]", &ids[1])],
        )
        .await;
        assert!(status.is_redirection(), "{status}: {text}");
        let (_, values) = last_submit(app, "content_bulk_form").await;
        assert_eq!(values["action"], "delete", "the confirmed delete: {values}");
        assert_eq!(values["ids"], json!(ids), "{values}");

        // The permission grid, saved as it stands, so nothing changes.
        let uri = "/admin/people/permissions";
        let (cookies, html) = visit(app, &cookies, uri, &ip).await;
        let grid = associated_inputs(&html, "permissions_form");
        assert!(!grid.is_empty(), "the grid's inputs join the form");
        let fields: Vec<(&str, &str)> =
            grid.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let (before, _) = last_submit(app, "permissions_form").await;
        let (status, text) =
            submit(app, &cookies, uri, &ip, &html, "permissions_form", &fields).await;
        assert!(status.is_redirection(), "{status}: {text}");
        let (after, values) = last_submit(app, "permissions_form").await;
        assert_eq!(after, before + 1);
        let (name, value) = &grid[0];
        assert_eq!(values[name], json!(value), "{values}");
    });
}

/// Saving maintenance mode or the built-in cron scheduler's interval is heard
/// of by `tap_form_submit`, as every other saved admin form is.
#[test]
fn settings_saved_without_a_field_form_reach_tap_form_submit() {
    run_refusing(|app| async move {
        let (_, cookies) = admin(app, "settings_submit").await;
        let ip = common::test_ip_for("settings_submit");
        let key = "cron_interval_secs";
        let saved: Option<Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1")
                .bind(key)
                .fetch_optional(&app.db)
                .await
                .unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = match saved {
                Some(value) => {
                    sqlx::query("UPDATE site_config SET value = $2 WHERE key = $1")
                        .bind(key)
                        .bind(value)
                        .execute(&db)
                        .await
                }
                None => {
                    sqlx::query("DELETE FROM site_config WHERE key = $1")
                        .bind(key)
                        .execute(&db)
                        .await
                }
            };
        });

        let cases: [(&str, &str, &str, Vec<(&str, &str)>); 2] = [
            (
                "/admin/config/site",
                "/admin/config/site/maintenance",
                "site_maintenance_form",
                vec![("maintenance_message", "")],
            ),
            (
                "/admin/reports/cron",
                "/admin/reports/cron/scheduler",
                "cron_scheduler_settings_form",
                vec![("interval_secs", "0")],
            ),
        ];
        for (page, uri, form_id, fields) in cases {
            let (cookies, html) = visit(app, &cookies, page, &ip).await;
            let (before, _) = last_submit(app, form_id).await;
            let (status, text) = submit(app, &cookies, uri, &ip, &html, form_id, &fields).await;
            assert!(status.is_redirection(), "{form_id}: {status}: {text}");
            let (after, _) = last_submit(app, form_id).await;
            assert_eq!(after, before + 1, "{form_id}: tap_form_submit ran once");
        }
    });
}

/// A plugin's refusal of a form with no field to show it beside (a delete
/// button) reaches the administrator as the plugin wrote it, not as "the form
/// has expired", which reloading would never mend.
#[test]
fn a_plugin_refusal_of_a_delete_is_shown_as_written() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let (_, cookies) = admin(app, "refused_delete").await;
        let ip = common::test_ip_for("refused_delete");
        let alias = format!("/refused-{}", Uuid::new_v4().simple());
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO url_alias (id, source, alias, language, created) \
             VALUES (gen_random_uuid(), '/refused-source', $1, 'en', 0) RETURNING id",
        )
        .bind(&alias)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });

        let form_id = "url_alias_delete_form";
        let uri = format!("/admin/structure/aliases/{id}/delete");
        let (cookies, html) = visit(app, &cookies, &uri, &ip).await;
        refuse(app, form_id).await;
        let (status, text) = submit(app, &cookies, &uri, &ip, &html, form_id, &[]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains(&refusal(form_id)), "{text}");
        assert!(!text.contains("expired"), "{text}");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM url_alias WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 1, "a refused delete deletes nothing");
    });
}

/// "Add field" on a content type's field screen, sent by its script to
/// `/system/ajax`, is checked by `tap_form_validate` and heard of by
/// `tap_form_submit`, as the same form posted without the script is.
#[test]
fn adding_a_field_by_ajax_goes_through_the_form_taps() {
    run_refusing(|app| async move {
        common::hold_until_cleanup(B83B.lock().await);
        let machine = format!("ajaxfield{}", &Uuid::new_v4().simple().to_string()[..8]);
        let settings = json!({ "fields": [] });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, '', true, 'Title', 'b71_test', $2)",
        )
        .bind(&machine)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(&machine, &machine, None, settings)
            .await
            .ok();
        let db = app.db.clone();
        let m = machine.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(m)
                .execute(&db)
                .await;
        });
        let form_id: &'static str = Box::leak(format!("manage_fields_{machine}").into_boxed_str());
        let (_, cookies) = admin(app, "ajax_field").await;
        let html = get_page(
            app,
            &cookies,
            &format!("/admin/structure/types/{machine}/fields"),
        )
        .await;
        // The field screen's script sends the form's own token (it has no
        // AJAX token of its own) and its build id.
        let form = form_of(&html, form_id);
        let token = input_value(form, "_token").expect("the form's token");
        let build_id = input_value(form, "_form_build_id").expect("the form's build id");
        let add = |token: String| {
            let payload = json!({
                "form_build_id": build_id,
                "trigger": "add_field",
                "values": {"label": "Ajax note", "name": "field_ajax_note", "field_type": "text"},
            });
            let cookies = cookies.clone();
            async move {
                let response = app
                    .request_with_cookies(
                        Request::post("/system/ajax")
                            .header(header::CONTENT_TYPE, "application/json")
                            .header("X-CSRF-Token", token)
                            .body(Body::from(payload.to_string()))
                            .unwrap(),
                        &cookies,
                    )
                    .await;
                let next = response
                    .headers()
                    .get("X-CSRF-Token")
                    .and_then(|v| v.to_str().ok())
                    .map(String::from);
                (next, body_string(response).await)
            }
        };
        let has_field = || async {
            app.state
                .content_types()
                .get(&machine)
                .map(|t| t.fields.iter().any(|f| f.field_name == "field_ajax_note"))
                .unwrap_or(false)
        };

        refuse(app, form_id).await;
        let (next, body) = add(token).await;
        assert!(body.contains(&refusal(form_id)), "{body}");
        assert!(!has_field().await, "a refused field is not added");

        accept(app, form_id).await;
        let (before, _) = last_submit(app, form_id).await;
        let (_, body) = add(next.expect("the next token")).await;
        assert!(has_field().await, "{body}");
        let (after, values) = last_submit(app, form_id).await;
        assert_eq!(after, before + 1, "tap_form_submit ran once");
        assert_eq!(values["name"], "field_ajax_note", "{values}");
    });
}

/// A plugin cannot turn a GET form into a POST one: whether a form carries a
/// token and saved state is decided by its method before alteration, so the
/// changed method would draw a form that could never be submitted.
#[test]
fn a_plugin_cannot_change_a_forms_method() {
    run(|app| async move {
        let (_, cookies) = admin(app, "method_lock").await;
        let html = get_page(app, &cookies, "/admin/content").await;
        let form = form_of(&html, "list-filter");
        assert!(
            form.contains(&probe("list-filter")),
            "the plugin altered it"
        );
        assert!(form.contains(r#"method="get""#), "{form}");
        assert!(!form.contains("_token"), "{form}");
    });
}

/// The two factor forms go through the pipeline, so plugins hear them, but the
/// typed code is taken out first: what a plugin was handed is no code.
#[test]
fn plugins_never_hear_a_two_factor_code() {
    run_refusing(|app| async move {
        use trovato_kernel::services::totp;

        const PAGE: &str = "/user/two-factor";
        let (uid, cookies) = admin(app, "two_factor_taps").await;
        let ip = common::test_ip_for("two_factor_taps");
        let post = async |form_id: &str, code: Option<&str>| {
            let (_, html) = visit(app, &cookies, PAGE, &ip).await;
            let uri = format!("{PAGE}/{}", form_id.trim_start_matches("user_two_factor_"));
            let secret = code.map_or(("current_password", "correct-horse-battery-staple"), |c| {
                ("code", c)
            });
            let fields = [secret];
            let (before, _) = last_submit(app, form_id).await;
            let (status, html) = submit(app, &cookies, &uri, &ip, &html, form_id, &fields).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {html}");
            let (after, heard) = last_submit(app, form_id).await;
            assert_eq!(after, before + 1, "{form_id} was heard");
            assert!(heard.get(secret.0).is_none(), "{form_id}: {heard}");
            assert!(!heard.to_string().contains(secret.1), "{form_id}: {heard}");
            html
        };
        post("user_two_factor_setup", None).await;
        let row = trovato_kernel::models::UserTotp::find(&app.db, uid)
            .await
            .unwrap()
            .unwrap();
        let sealed_box = app.state.secret_box().unwrap();
        let secret = totp::unseal_secret(sealed_box, uid, &row.secret).unwrap();
        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let code = totp::build_totp(Some(secret), "x", "x")
            .unwrap()
            .generate(now)
            .to_string();
        let html = post("user_two_factor_confirm", Some(&code)).await;
        let list = html.split(r#"id="two-factor-codes""#).nth(1).unwrap();
        let recovery = list.split("<code>").nth(1).unwrap();
        let recovery = recovery.split('<').next().unwrap().to_string();

        // Nor when it is sent by AJAX, which the page never does, or to
        // another form's address, whose refusal still asks
        // `tap_form_validate`: both go by what the saved form lists.
        let (_, html) = visit(app, &cookies, PAGE, &ip).await;
        let form = form_of(&html, "user_two_factor_remove");
        let build_id = input_value(form, "_form_build_id").unwrap();
        let token = input_value(form, "_token").unwrap();
        let payload = json!({
            "form_build_id": build_id,
            "trigger": "b350d_echo",
            "values": {"code": recovery, "code[]": recovery},
        });
        let response = app
            .request_with_cookies(
                Request::post("/system/ajax")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("X-CSRF-Token", token)
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let echo = body_string(response).await;
        assert!(echo.contains("heard {}"), "{echo}");
        let state: Value =
            sqlx::query_scalar("SELECT state FROM form_state_cache WHERE form_build_id = $1")
                .bind(&build_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(state["rendered_fields"], json!([]), "{state}");
        post("user_two_factor_remove", Some(&recovery)).await;
    });
}

/// Nor the code of a sign in: the plugin hears that the form was sent, once
/// somebody is signed in, and no code.
#[test]
fn plugins_never_hear_the_code_of_a_sign_in() {
    run_refusing(|app| async move {
        use trovato_kernel::models::UserTotp;
        use trovato_kernel::services::totp;

        const VERIFY: &str = "/user/login/verify";
        const FORM: &str = "user_login_verify";
        let (id, _, name) = b83b_user(app, "b352heard", &[]).await;
        let factor = totp::build_totp(None, "x", "x").unwrap();
        let sealed = totp::seal_secret(app.state.secret_box().unwrap(), id, &factor);
        assert!(UserTotp::start_setup(&app.db, id, &sealed).await.unwrap());
        assert!(UserTotp::confirm(&app.db, id, &sealed).await.unwrap());

        let ip = common::test_ip_for(&name);
        let (cookies, html) = visit(app, "", "/user/login", &ip).await;
        let tokens = form_tokens(form_of(&html, "user_login"));
        let response = app
            .request_with_cookies(
                Request::post("/user/login")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(format!(
                        "{tokens}&username={}&password=test-password-123",
                        urlencoding::encode(&name)
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.headers().get(header::LOCATION).unwrap(), VERIFY);
        let cookies = common::extract_cookies(&response);

        let now = u64::try_from(chrono::Utc::now().timestamp()).unwrap();
        let code = factor.generate(now).to_string();
        let wrong = if code == "123456" { "654321" } else { "123456" };
        let (before, _) = last_submit(app, FORM).await;
        let (_, html) = visit(app, &cookies, VERIFY, &ip).await;
        assert_not_altered(&html, FORM);
        let sent = [("code", wrong)];
        let (status, _) = submit(app, &cookies, VERIFY, &ip, &html, FORM, &sent).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(last_submit(app, FORM).await.0, before, "heard too early");

        let (_, html) = visit(app, &cookies, VERIFY, &ip).await;
        let sent = [("code", code.as_str())];
        let (status, html) = submit(app, &cookies, VERIFY, &ip, &html, FORM, &sent).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        let (after, heard) = last_submit(app, FORM).await;
        assert_eq!(after, before + 1);
        assert!(heard.get("code").is_none(), "{heard}");
        assert!(!heard.to_string().contains(&code), "{heard}");
    });
}
