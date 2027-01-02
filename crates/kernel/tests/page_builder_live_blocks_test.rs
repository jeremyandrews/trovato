#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B651: live blocks, the page builder components a plugin's code draws on
//! every view.
//!
//! `plugins/test_page_builder_components` declares `LiveCounter` (a number
//! from its own table), `LiveSignup` (a small form that stores what was sent)
//! and `LiveProbe` (misbehaves the way its `act` field says). These run the
//! real app with the plugin enabled and both page caches on, and check what a
//! visitor, an editor and a hosted site get:
//!
//! - the number on the page is the one in the table, on every view, and a page
//!   with a live block is stored by neither cache while an ordinary one is;
//! - a good submission is stored once, a bad one comes back on its own page,
//!   and two copies of one form do not mix;
//! - markup the plugin should not send does not reach the page;
//! - a block that fails takes nothing else with it;
//! - a page costs one call to the plugin, however many blocks it holds;
//! - the editor's preview draws the block and changes nothing;
//! - a site that does not run the plugin never calls it.
//!
//! Requires Postgres, Redis and the `test_page_builder_components` fixture
//! `.wasm` (built by CI before the test job).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::content::PageBuilderInvalid;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const PLUGIN: &str = "test_page_builder_components";
/// Another plugin with a live block, `RecentPeople`.
const OTHER_PLUGIN: &str = "trovato_display_example";
const TYPE: &str = "pb_landing";
const HOST: &str = "live-blocks.test";
const NETWORK_HOST: &str = "network.b651-live-blocks-test.invalid";
const BASE_DOMAIN: &str = "b651-live-blocks-test.invalid";
const CACHE_HEADER: &str = "x-trovato-page-cache";
const ACTION: &str = "/pb-live/signup";

// =============================================================================
// Apps
// =============================================================================

/// The address of this process's own database, with the fixture in its
/// catalogue for the operator to assign. Both apps use it: which site runs a
/// plugin is one snapshot for the process. Nothing else sees it, so no other
/// process can take the fixture or its content type away while a test uses
/// them, and it is dropped whole when the process exits.
async fn own_database() -> &'static str {
    static URL: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    URL.get_or_init(|| async {
        let db = common::migrated_db::migrated_scratch_db("b651_live").await;
        for plugin in [PLUGIN, OTHER_PLUGIN] {
            trovato_kernel::plugin::status::install_plugin(db.pool(), plugin, "1.0.0")
                .await
                .expect("put the plugin in the catalogue");
        }
        site_plugins::set_policy(db.pool(), PLUGIN, SitePolicy::OperatorAssigned)
            .await
            .expect("set its policy");
        let url = db.url();
        db.keep_until_exit().await;
        url
    })
    .await
}

/// An app on [`own_database`] with the fixture loaded and its tables made.
fn build(customize: impl FnOnce(&mut trovato_kernel::config::Config) + Send + 'static) -> TestApp {
    let handle = common::shared_runtime_handle();
    let app = std::thread::spawn(move || {
        handle.block_on(async {
            let url = own_database().await;
            TestApp::with_config(|config| {
                config.database_url = url.to_string();
                config.plugins_dirs = vec![common::project_root().join("plugins")];
                customize(config);
            })
            .await
        })
    })
    .join()
    .expect("live blocks app init thread panicked");
    common::ensure_plugin_tables(&app, PLUGIN);
    app
}

fn app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        build(|config| {
            config.runtime.page_cache.ttl_secs = 300;
            config.runtime.edge_cache.max_age = 60;
            config.runtime.edge_cache.s_maxage = 600;
        })
    })
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

// =============================================================================
// Pages
// =============================================================================

fn unique(label: &str) -> String {
    format!("{label}-{}", Uuid::now_v7().simple())
}

fn counter(name: &str) -> Value {
    json!({ "type": "LiveCounter", "props": {
        "id": unique("LiveCounter"), "label": "People signed up", "counter": name, "look": "boxed"
    } })
}

fn signup(name: &str) -> Value {
    json!({ "type": "LiveSignup", "props": {
        "id": unique("LiveSignup"), "heading": "Join us", "button": "Sign up", "counter": name
    } })
}

fn probe(act: &str, marker: &str) -> Value {
    json!({ "type": "LiveProbe", "props": {
        "id": unique("LiveProbe"), "act": act, "marker": marker
    } })
}

fn text(content: &str) -> Value {
    json!({ "type": "TextBlock", "props": { "id": unique("TextBlock"), "content": content } })
}

fn page(content: Vec<Value>) -> Value {
    json!({ "root": { "title": "Live" }, "content": content })
}

async fn create_on(app: &TestApp, author: Uuid, page: Value) -> anyhow::Result<Uuid> {
    create_with(app, TYPE, author, json!({ "field_layout": page })).await
}

/// A published item of `item_type`, removed when the test ends.
async fn create_with(
    app: &TestApp,
    item_type: &str,
    author: Uuid,
    fields: Value,
) -> anyhow::Result<Uuid> {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: unique("Live"),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("B651 live blocks test".to_string()),
            },
            &admin(),
        )
        .await?
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    Ok(id)
}

/// A change of an item's fields alone.
fn fields_update(fields: Value) -> UpdateItem {
    UpdateItem {
        title: None,
        log: Some("B651 live blocks test".to_string()),
        status: None,
        promote: None,
        sticky: None,
        fields: Some(fields),
        stage_id: None,
        author_id: None,
        created: None,
    }
}

async fn create(content: Vec<Value>) -> Uuid {
    create_on(app(), Uuid::nil(), page(content))
        .await
        .expect("the page saves")
}

/// A counter of this test's own, set to `value`, removed with what was signed
/// up to it.
async fn seed_counter(app: &TestApp, value: i64) -> String {
    let name = unique("c");
    set_counter(app, &name, value).await;
    let (pool, mine) = (app.db.clone(), name.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM pb_live_counter WHERE name = $1",
            "DELETE FROM pb_live_signup WHERE counter = $1",
        ] {
            let _ = sqlx::query(sql).bind(&mine).execute(&pool).await;
        }
    });
    name
}

async fn set_counter(app: &TestApp, name: &str, value: i64) {
    sqlx::query(
        "INSERT INTO pb_live_counter (name, value) VALUES ($1, $2) \
         ON CONFLICT (name) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(name)
    .bind(value)
    .execute(&app.db)
    .await
    .expect("set the counter");
}

async fn signups(app: &TestApp, counter: &str) -> Vec<(String, String)> {
    sqlx::query_as("SELECT email, note FROM pb_live_signup WHERE counter = $1 ORDER BY id")
        .bind(counter)
        .fetch_all(&app.db)
        .await
        .expect("read the signups")
}

/// How often the plugin recorded a call carrying `marker`.
async fn calls(app: &TestApp, marker: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pb_live_call WHERE marker = $1")
        .bind(marker)
        .fetch_one(&app.db)
        .await
        .expect("count the recorded calls")
}

/// A marker of this test's own, whose recorded calls are removed.
fn own_marker(app: &TestApp) -> String {
    let marker = unique("m");
    let (pool, mine) = (app.db.clone(), marker.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM pb_live_call WHERE marker = $1")
            .bind(mine)
            .execute(&pool)
            .await;
    });
    marker
}

// =============================================================================
// Requests
// =============================================================================

async fn body_of(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read the body");
    String::from_utf8_lossy(&bytes).into_owned()
}

fn header_of(response: &Response, name: &str) -> String {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn get(path: &str, cookies: &str) -> Response {
    app()
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await
}

/// The page at `path` as `cookies` sees it: 200, and its HTML.
async fn view(path: &str, cookies: &str) -> String {
    let response = get(path, cookies).await;
    let status = response.status();
    let html = body_of(response).await;
    assert_eq!(status, StatusCode::OK, "{path}: {html}");
    html
}

/// The `<form>` tags of `html` that post to the fixture's route, in order.
fn signup_forms(html: &str) -> Vec<&str> {
    html.split("<form ")
        .skip(1)
        .filter_map(|rest| rest.split("</form>").next())
        .filter(|form| {
            let tag = form.split('>').next().unwrap_or_default();
            tag.replace("&#x2F;", "/")
                .contains(&format!(r#"{ACTION}""#))
        })
        .collect()
}

/// What a browser posts for `form` beside what the visitor types: its hidden
/// inputs.
fn hidden_fields(form: &str) -> String {
    ["_token", "_form_build_id", "counter", "back"]
        .iter()
        .filter_map(|name| {
            let value = common::input_value_in(form, name)?;
            Some(format!("{name}={}", urlencoding::encode(&value)))
        })
        .collect::<Vec<_>>()
        .join("&")
}

async fn post(cookies: &str, body: String) -> Response {
    app()
        .request_with_cookies(
            Request::post(ACTION)
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await
}

// =============================================================================
// Never stale
// =============================================================================

/// The number changes in the table and the next view shows it, signed out,
/// with both caches on, which neither store the page; a page without a live
/// block is stored by both as ever.
#[test]
fn a_live_block_shows_what_the_plugin_says_now_and_no_cache_keeps_it() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 41).await;
        let live = create(vec![text("Before."), counter(&name)]).await;
        let plain = create(vec![text("No live block here.")]).await;

        let live_path = format!("/it/item/{live}?u={}", Uuid::now_v7().simple());
        for value in [41, 42, 43] {
            set_counter(app, &name, value).await;
            let response = get(&live_path, "").await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                header_of(&response, "cache-control"),
                "private, no-store",
                "a CDN does not keep it"
            );
            assert_ne!(header_of(&response, CACHE_HEADER), "hit");
            let html = body_of(response).await;
            assert!(
                html.contains(&format!(r#"<p class="live-counter__value">{value}</p>"#)),
                "{html}"
            );
            assert!(html.contains("Before."), "{html}");
        }

        let plain_path = format!("/it/item/{plain}?u={}", Uuid::now_v7().simple());
        let first = get(&plain_path, "").await;
        assert!(
            header_of(&first, "cache-control").contains("s-maxage=600"),
            "{:?}",
            first.headers()
        );
        assert_eq!(header_of(&first, CACHE_HEADER), "miss");
        let second = get(&plain_path, "").await;
        assert_eq!(header_of(&second, CACHE_HEADER), "hit");
    });
}

/// The component's stylesheets and scripts are linked once, its variant class
/// is on the block, and the plugin is told whose view it is and of which page.
#[test]
fn a_live_block_is_styled_scripted_and_told_who_looks() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 1).await;
        let id = create(vec![counter(&name), counter(&name), probe("echo", "here")]).await;
        let html = view(&format!("/item/{id}"), "").await;
        let plain = html.replace("&#x2F;", "/");
        assert_eq!(
            plain
                .matches(&format!("/static/plugins/{PLUGIN}/live-blocks.css"))
                .count(),
            1,
            "{html}"
        );
        assert_eq!(
            plain
                .matches(&format!("/static/plugins/{PLUGIN}/live-blocks.js"))
                .count(),
            1,
            "{html}"
        );
        assert_eq!(html.matches("live-counter--boxed").count(), 2, "{html}");
        assert!(
            html.contains(&format!(
                "probe here: 3 blocks, path /item/{id}, language en, item {id}, user {}, \
                 signed in false",
                Uuid::nil()
            )),
            "{html}"
        );

        let (viewer, cookies) = common::user_holding(app, "live-viewer", &["access content"]).await;
        let html = view(&format!("/item/{id}"), &cookies).await;
        assert!(
            html.contains(&format!("user {viewer}, signed in true")),
            "{html}"
        );
    });
}

// =============================================================================
// Forms
// =============================================================================

/// A good submission is stored once and a second one with its spent token is
/// not; a bad one comes back on the same page under 422 with the error and
/// what was typed, the other blocks intact; one without a token is refused.
#[test]
fn a_live_form_stores_a_good_submission_and_shows_a_bad_one_on_its_page() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 7).await;
        let id = create(vec![text("Other block."), counter(&name), signup(&name)]).await;
        let path = format!("/item/{id}");

        let response = get(&path, "").await;
        let cookies = common::extract_cookies(&response);
        let html = body_of(response).await;
        let forms = signup_forms(&html);
        assert_eq!(forms.len(), 1, "{html}");
        let hidden = hidden_fields(forms[0]);

        // No token.
        let bare = hidden
            .split('&')
            .filter(|pair| !pair.starts_with("_token="))
            .collect::<Vec<_>>()
            .join("&");
        let refused = post(&cookies, format!("{bare}&email=a%40b.test")).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);

        // A bad one: the plugin's own check.
        let response = post(
            &cookies,
            format!("{hidden}&email=not-an-address&note=typed+%3Cb%3Enote"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(header_of(&response, "cache-control"), "private, no-store");
        let html = body_of(response).await;
        assert!(html.contains("Other block."), "{html}");
        assert!(
            html.contains(r#"<p class="live-counter__value">7</p>"#),
            "{html}"
        );
        let forms = signup_forms(&html);
        assert_eq!(forms.len(), 1, "{html}");
        assert!(forms[0].contains("Enter a full email address."), "{html}");
        assert!(forms[0].contains(r#"value="not-an-address""#), "{html}");
        assert!(forms[0].contains("typed &lt;b&gt;note"), "{html}");
        assert!(signups(app, &name).await.is_empty());

        // And an empty one: the kernel's own check, from the form just shown.
        let again = hidden_fields(forms[0]);
        assert_ne!(again, hidden, "a fresh token");
        let response = post(&cookies, format!("{again}&email=+&note=")).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body_of(response).await;
        assert!(html.contains("Email address is required."), "{html}");

        // A good one, from the form shown with the error.
        let good = format!(
            "{}&email=ann%40example.test&note=hello",
            hidden_fields(signup_forms(&html)[0])
        );
        let response = post(&cookies, good.clone()).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(header_of(&response, "location"), path);
        let spent = post(&cookies, good).await;
        assert_eq!(spent.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            signups(app, &name).await,
            [("ann@example.test".to_string(), "hello".to_string())]
        );
        let html = view(&path, &cookies).await;
        assert!(
            html.contains(r#"<p class="live-counter__value">8</p>"#),
            "{html}"
        );
    });
}

/// Two copies of one form on a page: each has ids of its own, and a bad
/// submission of the second shows its errors and its text in the second only.
#[test]
fn two_copies_of_one_form_do_not_mix() {
    run_test(async {
        let app = app();
        let (one, two) = (seed_counter(app, 0).await, seed_counter(app, 0).await);
        let id = create(vec![signup(&one), signup(&two)]).await;

        let response = get(&format!("/item/{id}"), "").await;
        let cookies = common::extract_cookies(&response);
        let html = body_of(response).await;
        let forms = signup_forms(&html);
        assert_eq!(forms.len(), 2, "{html}");
        let mut ids: Vec<&str> = forms
            .iter()
            .flat_map(|form| form.split(r#"id=""#).skip(1))
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all, "an id is on the page twice: {html}");
        for form in &forms {
            let label = form.split(r#"<label for=""#).nth(1).unwrap();
            let target = label.split('"').next().unwrap();
            assert!(
                form.contains(&format!(r#"id="{target}""#)),
                "the label names its own copy's input: {form}"
            );
        }

        let second = hidden_fields(forms[1]);
        let response = post(&cookies, format!("{second}&email=wrong&note=second")).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body_of(response).await;
        let forms = signup_forms(&html);
        assert_eq!(forms.len(), 2, "{html}");
        assert!(!forms[0].contains("Enter a full email address."), "{html}");
        assert!(!forms[0].contains("wrong"), "{html}");
        assert!(forms[1].contains("Enter a full email address."), "{html}");
        assert!(forms[1].contains(r#"value="wrong""#), "{html}");

        // The first copy still works, and stores under its own counter.
        let first = hidden_fields(forms[0]);
        let response = post(&cookies, format!("{first}&email=x%40y.test")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(signups(app, &one).await.len(), 1);
        assert!(signups(app, &two).await.is_empty());
    });
}

/// An editor may type any id. One that reads as the place of another block
/// keeps the two apart, in what they draw and in what comes back.
#[test]
fn an_id_that_names_another_blocks_place_mixes_nothing() {
    run_test(async {
        let app = app();
        let (one, two) = (seed_counter(app, 0).await, seed_counter(app, 0).await);
        let (mut first, mut second) = (signup(&one), signup(&two));
        first["props"]["id"] = json!("0:content[1]");
        second["props"].as_object_mut().unwrap().remove("id");
        let id = create(vec![first, second]).await;

        let response = get(&format!("/item/{id}"), "").await;
        let cookies = common::extract_cookies(&response);
        let html = body_of(response).await;
        let forms = signup_forms(&html);
        assert_eq!(forms.len(), 2, "{html}");
        for (form, name) in forms.iter().zip([&one, &two]) {
            assert_eq!(common::input_value_in(form, "counter").as_ref(), Some(name));
        }
        let hidden = hidden_fields(forms[1]);
        let response = post(&cookies, format!("{hidden}&email=wrong")).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body_of(response).await;
        let forms = signup_forms(&html);
        assert!(!forms[0].contains(r#"value="wrong""#), "{html}");
        assert!(forms[1].contains(r#"value="wrong""#), "{html}");
    });
}

/// `form`'s hidden fields, sent with the token of `other`: what someone
/// holding another visitor's build id can send.
fn with_token_of(form: &str, other: &str) -> String {
    hidden_fields(form).replace(
        &common::input_value_in(form, "_token").expect("a token"),
        &common::input_value_in(other, "_token").expect("a token"),
    )
}

/// A form is its visitor's: another anonymous session cannot send it with a
/// token of its own, and is shown nothing of the page it was on.
#[test]
fn another_visitors_form_is_refused() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 0).await;
        let id = create(vec![text("Where Ann was."), signup(&name)]).await;
        let path = format!("/item/{id}");
        let ann = body_of(get(&path, "").await).await;
        let response = get(&path, "").await;
        let bo_cookies = common::extract_cookies(&response);
        let bo = body_of(response).await;
        let stolen = with_token_of(signup_forms(&ann)[0], signup_forms(&bo)[0]);
        for email in ["wrong", "bo%40example.test"] {
            let html = body_of(post(&bo_cookies, format!("{stolen}&email={email}")).await).await;
            assert!(!html.contains("Where Ann was."), "{html}");
            assert!(signups(app, &name).await.is_empty());
        }
    });
}

/// Signups at the same moment all count.
#[test]
fn signups_at_once_are_all_counted() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 0).await;
        let id = create(vec![signup(&name)]).await;
        let mut ready = Vec::new();
        for n in 0..8 {
            let response = get(&format!("/item/{id}"), "").await;
            let cookies = common::extract_cookies(&response);
            let html = body_of(response).await;
            let hidden = hidden_fields(signup_forms(&html)[0]);
            ready.push((cookies, format!("{hidden}&email=v{n}%40example.test")));
        }
        let sent: Vec<_> = ready
            .into_iter()
            .map(|(cookies, body)| tokio::spawn(async move { post(&cookies, body).await }))
            .collect();
        for response in sent {
            let response = response.await.expect("the submission is answered");
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
        }
        assert_eq!(signups(app, &name).await.len(), 8);
        let value: i64 = sqlx::query_scalar("SELECT value FROM pb_live_counter WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("read the counter");
        assert_eq!(value, 8);
    });
}

/// A visitor who may no longer see the page gets the answer the page itself
/// gives, not the page; one who may gets it in the address they were on.
#[test]
fn a_failed_submission_shows_only_what_the_page_shows_now() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 0).await;
        let id = create(vec![text("Secret plan."), signup(&name)]).await;
        let path = format!("/it/item/{id}");

        let response = get(&path, "").await;
        let cookies = common::extract_cookies(&response);
        let html = body_of(response).await;
        let hidden = hidden_fields(signup_forms(&html)[0]);
        let response = post(&cookies, format!("{hidden}&email=wrong")).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body_of(response).await;
        assert!(html.contains("Secret plan."), "{html}");
        let hidden = hidden_fields(signup_forms(&html)[0]);

        app.state
            .items()
            .update(
                id,
                UpdateItem {
                    status: Some(0),
                    fields: None,
                    ..fields_update(Value::Null)
                },
                &admin(),
            )
            .await
            .expect("unpublish");
        let own_answer = get(&path, &cookies).await.status();
        assert!(own_answer.is_client_error(), "{own_answer}");
        let response = post(&cookies, format!("{hidden}&email=wrong")).await;
        assert_eq!(response.status(), own_answer);
        let html = body_of(response).await;
        assert!(!html.contains("Secret plan."), "{html}");
    });
}

// =============================================================================
// Safety
// =============================================================================

/// What a plugin should not send does not reach the page, in the body or in
/// the form; a form that posts anywhere but one of the plugin's own routes,
/// or under another's id, is not drawn.
#[test]
fn markup_a_plugin_should_not_send_does_not_reach_the_page() {
    run_test(async {
        let id = create(vec![probe("markup", "one"), probe("dirty form", "two")]).await;
        let html = view(&format!("/item/{id}"), "").await;
        assert!(html.contains("probe one"), "{html}");
        assert!(html.contains("probe two"), "{html}");
        assert!(html.contains("<b>kept</b>"), "{html}");
        for bad in [
            "probeAttack",
            "probe-attack",
            "onclick",
            "onfocus",
            "formaction",
        ] {
            assert!(!html.contains(bad), "{bad} reached the page: {html}");
        }

        for act in ["foreign action", "no action", "foreign form"] {
            let id = create(vec![text("Still here."), probe(act, "refused")]).await;
            let html = view(&format!("/item/{id}"), "").await;
            assert!(html.contains("Still here."), "{act}: {html}");
            assert!(!html.contains("probe refused"), "{act}: {html}");
            assert!(!html.contains(r#"name="word""#), "{act}: {html}");
        }
    });
}

// =============================================================================
// Failure
// =============================================================================

/// Each way a block can fail: a visitor sees the rest of the page, another
/// plugin's live block with it, and nothing of the block, and an account that may edit layouts sees a note there.
#[test]
fn a_block_that_fails_hides_only_itself() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 5).await;
        let (_, editor) =
            common::user_holding(app, "live-editor", &["access content", "use page builder"]).await;
        // The plugin is called once for the page, so what it cannot answer at
        // all (a trap, a timeout, an unreadable answer) takes its own blocks;
        // what it answers wrongly for one block takes that block.
        for (act, keeps_siblings) in [
            ("trap", false),
            ("loop", false),
            ("bad answer", false),
            ("bad entry", true),
            ("missing", true),
            ("no action", true),
        ] {
            let mut blocks = vec![text("Still here."), probe(act, "failed"), counter(&name)];
            blocks.push(json!({ "type": "RecentPeople", "props": {
                "id": unique("RecentPeople"), "heading": "Another plugin"
            } }));
            blocks.push(json!({ "type": "PromoCards", "props": {
                "id": unique("PromoCards"), "heading": "A card list",
                "cards": [{ "title": "One" }]
            } }));
            let id = create(blocks).await;
            let html = view(&format!("/item/{id}"), "").await;
            assert!(html.contains("Still here."), "{act}: {html}");
            assert!(html.contains("A card list"), "{act}: {html}");
            assert!(html.contains("Another plugin"), "{act}: {html}");
            assert!(!html.contains("probe failed"), "{act}: {html}");
            assert!(!html.contains("pb-render-error"), "{act}: {html}");
            assert_eq!(
                html.contains(r#"<p class="live-counter__value">5</p>"#),
                keeps_siblings,
                "{act}: {html}"
            );
            // One page is enough for the editor's note, and the loop is slow.
            if act == "bad entry" {
                let html = view(&format!("/item/{id}"), &editor).await;
                assert_eq!(html.matches("pb-render-error").count(), 1, "{act}: {html}");
            }
        }
    });
}

// =============================================================================
// Cost
// =============================================================================

/// Ten live blocks of one plugin are one call to it, in zones and out of them.
#[test]
fn ten_live_blocks_are_one_call() {
    run_test(async {
        let mut blocks: Vec<Value> = (0..8).map(|n| probe("echo", &format!("n{n}"))).collect();
        blocks.push(json!({
            "type": "Columns",
            "props": { "id": unique("Columns"), "layout": "1/2+1/2" },
            "zones": {
                "zone-0": [probe("echo", "left")],
                "zone-1": [probe("echo", "right")]
            }
        }));
        let id = create(blocks).await;
        let html = view(&format!("/item/{id}"), "").await;
        assert_eq!(html.matches(": 10 blocks,").count(), 10, "{html}");
        let (left, right) = (html.find("probe left"), html.find("probe right"));
        assert!(
            left.is_some() && left < right,
            "each in its own place: {html}"
        );
    });
}

/// Twenty save, twenty one are refused with a message.
#[test]
fn a_page_holds_at_most_twenty_live_blocks() {
    run_test(async {
        let blocks = |n: usize| page((0..n).map(|_| probe("echo", "x")).collect());
        create_on(app(), Uuid::nil(), blocks(20))
            .await
            .expect("twenty save");
        let refused = create_on(app(), Uuid::nil(), blocks(21))
            .await
            .expect_err("twenty one do not");
        let invalid = refused
            .downcast_ref::<PageBuilderInvalid>()
            .unwrap_or_else(|| panic!("not a field level refusal: {refused:#}"));
        assert!(
            invalid
                .0
                .iter()
                .any(|(_, e)| e.message.contains("at most 20 live blocks")),
            "{:?}",
            invalid.0
        );
    });
}

/// The page that shows an item draws all its page builder fields, so they
/// count together, whichever of them a save changes.
#[test]
fn the_limit_is_for_all_the_fields_of_a_page() {
    run_test(async {
        let app = app();
        let item_type = format!("b651_{}", &Uuid::now_v7().simple().to_string()[20..]);
        app.cleanup_content_type_on_exit(&item_type);
        let fields = ["field_top", "field_end"].map(|name| {
            trovato_sdk::types::FieldDefinition::new(
                name,
                trovato_sdk::types::FieldType::PageBuilder,
            )
        });
        app.state
            .content_types()
            .replace(
                &item_type,
                "Two layouts",
                None,
                json!({ "fields": serde_json::to_value(fields).unwrap() }),
            )
            .await
            .expect("a type with two layouts");
        let blocks = |n: usize| page((0..n).map(|_| probe("echo", "x")).collect());
        let save = |top: usize, end: usize| {
            create_with(
                app,
                &item_type,
                Uuid::nil(),
                json!({ "field_top": blocks(top), "field_end": blocks(end) }),
            )
        };
        let refusals = |error: anyhow::Error| {
            let invalid = error
                .downcast_ref::<PageBuilderInvalid>()
                .unwrap_or_else(|| panic!("not a field level refusal: {error:#}"));
            invalid
                .0
                .iter()
                .map(|(field, e)| format!("{field}: {}", e.message))
                .collect::<Vec<_>>()
        };
        let id = save(12, 8).await.expect("twenty save");
        assert_eq!(
            refusals(save(12, 12).await.expect_err("twenty four do not")),
            ["field_end: a page may hold at most 20 live blocks (this one holds 24)"]
        );

        let stored = app.state.items().load(id).await.unwrap().unwrap().fields;
        let mut changed = stored.clone();
        changed["field_top"] = blocks(13);
        let refused = app
            .state
            .items()
            .update(id, fields_update(changed), &admin())
            .await
            .expect_err("nor does a save of one field that makes twenty one");
        assert_eq!(
            refusals(refused),
            ["field_top: a page may hold at most 20 live blocks (this one holds 21)"]
        );
        let html = view(&format!("/item/{id}"), "").await;
        assert_eq!(html.matches("20 blocks, path").count(), 20, "{html}");
    });
}

// =============================================================================
// The editor
// =============================================================================

/// The registry says which components are live, the preview draws them as the
/// editor sees them with the form switched off, one batch is one call, and a
/// preview saves nothing.
#[test]
fn the_canvas_shows_the_real_block_and_changes_nothing() {
    run_test(async {
        let app = app();
        let name = seed_counter(app, 12).await;
        let (editor, cookies) =
            common::user_holding(app, "live-canvas", &["access content", "use page builder"]).await;

        let list: Value =
            serde_json::from_str(&view("/api/v1/page-builder/components", &cookies).await).unwrap();
        let find = |name: &str| {
            list["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["type_name"] == name)
                .cloned()
                .unwrap_or_else(|| panic!("{name} is not in the registry"))
        };
        assert_eq!(find("LiveCounter")["live"], true);
        assert_eq!(
            find("LiveCounter")["scripts"],
            json!([format!("/static/plugins/{PLUGIN}/live-blocks.js")])
        );
        assert_eq!(find("LiveProbe")["in_editor"], false);
        assert_ne!(find("PromoCards")["live"], true);

        let states = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM form_state_cache WHERE state->>'user_id' = $1",
            )
            .bind(editor.to_string())
            .fetch_one(&app.db)
            .await
            .expect("count the editor's forms")
        };
        let before = states().await;
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/page-builder/preview")
                    .header(header::HOST, HOST)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "components": [
                            counter(&name), signup(&name), probe("echo", "canvas"), text("Plain."),
                        ] })
                        .to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let answer: Value = serde_json::from_str(&body_of(response).await).unwrap();
        let html = |n: usize| answer["results"][n]["html"].as_str().unwrap().to_string();
        assert!(html(0).contains(">12</p>"), "{answer}");
        assert!(html(1).contains("Join us"), "{answer}");
        assert!(html(1).contains(r#"name="email""#), "{answer}");
        assert!(!html(1).contains("_token"), "no token is minted: {answer}");
        assert!(!html(1).contains("_form_build_id"), "{answer}");
        for control in ["<input", "<textarea", "<button"] {
            let (all, off) = html(1)
                .split(control)
                .skip(1)
                .filter_map(|rest| rest.split('>').next())
                .filter(|tag| !tag.contains(r#"type="hidden""#))
                .fold((0, 0), |(all, off), tag| {
                    (all + 1, off + usize::from(tag.contains("disabled")))
                });
            assert!(all > 0, "{control}: {answer}");
            assert_eq!(all, off, "{control} is switched off: {answer}");
        }
        assert!(
            html(2).contains("3 blocks, path") && html(2).contains(&editor.to_string()),
            "one call, as the editor: {answer}"
        );
        assert!(html(3).contains("Plain."), "{answer}");
        assert_eq!(states().await, before, "a preview saves no form");

        // The editor of a page in another language asks under its prefix.
        let response = app
            .request_with_cookies(
                Request::post("/it/api/v1/page-builder/preview")
                    .header(header::HOST, HOST)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "components": [probe("echo", "canvas")] }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        let answer = body_of(response).await;
        assert!(answer.contains("language it"), "{answer}");
        let (_, writer) = common::user_holding(
            app,
            "live-writer",
            &["access content", "edit any content", "use page builder"],
        )
        .await;
        let id = create(vec![text("Ciao.")]).await;
        let form = view(&format!("/it/item/{id}/edit"), &writer).await;
        let named = form.replace("&#x2F;", "/");
        assert!(
            named.contains(r#"data-preview-url="/it/api/v1/page-builder/preview""#),
            "{form}"
        );

        // Typing in a field sends each version of the block: more of them than
        // a page may hold, each shown alone, and still one call.
        let typed: Vec<Value> = (0..30)
            .map(|n| probe("echo", &format!("typed {n}")))
            .collect();
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/page-builder/preview")
                    .header(header::HOST, HOST)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({ "components": typed }).to_string()))
                    .unwrap(),
                &cookies,
            )
            .await;
        let answer: Value = serde_json::from_str(&body_of(response).await).unwrap();
        for n in 0..30 {
            let html = answer["results"][n]["html"].as_str().unwrap();
            assert!(
                html.contains(&format!("typed {n}: 30 blocks")),
                "{n}: {html}"
            );
        }
    });
}

// =============================================================================
// A hosted network
// =============================================================================

fn host_app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        build(|config| {
            config.runtime.tenant_resolution = TenantResolution::Host;
            config.runtime.network_host = Some(NETWORK_HOST.to_string());
            config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
            config.runtime.edge_cache.max_age = 60;
            config.runtime.edge_cache.s_maxage = 600;
        })
    })
}

/// A site made through the production service and removed with its rows: its
/// machine name, id and address.
async fn seed_site(app: &TestApp, owner: Uuid) -> (String, Uuid, String) {
    let machine = format!("b651-{}", &Uuid::now_v7().simple().to_string()[20..]);
    let (db, mine) = (app.db.clone(), machine.clone());
    defer_cleanup(move || async move {
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                .bind(&mine)
                .fetch_optional(&db)
                .await
                .ok()
                .flatten();
        let Some(tenant) = tenant else { return };
        for sql in [
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM plugin_tenant WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant_domain WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        let _ = site_plugins::reload(&db).await;
    });
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        "B651 site",
        &machine,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create the site");
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(
            std::time::Instant::now() < deadline,
            "{host} never routed to its site"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    (machine, created.tenant.id, host)
}

/// A site of this test's own that runs the fixture.
struct RunningSite {
    machine: String,
    host: String,
    owner: Uuid,
    scope: Scope,
}

/// A new site that runs the fixture, until the test ends.
async fn running_site(app: &TestApp) -> RunningSite {
    let owner = common::username("b651-owner");
    app.create_test_user(&owner, "test-password-123", &format!("{owner}@example.com"))
        .await;
    let owner = common::user_id_of(app, &owner).await;
    let (machine, tenant, host) = seed_site(app, owner).await;
    site_plugins::set_for_site(&app.db, &machine, PLUGIN, true)
        .await
        .expect("run it on the site");
    RunningSite {
        machine,
        host,
        owner,
        scope: Scope {
            tenant,
            network_host: false,
        },
    }
}

/// A site that runs the plugin gets its blocks; on one that no longer does,
/// the same kind of page shows the rest, no note to anyone, and the plugin is
/// never called.
#[test]
fn a_site_that_does_not_run_the_plugin_never_calls_it() {
    run_test(async {
        let app = host_app();
        let site = running_site(app).await;
        let marker = own_marker(app);
        let id = tenant_scope::scope(
            site.scope,
            Box::pin(create_on(
                app,
                site.owner,
                page(vec![text("On the site."), probe("record", &marker)]),
            )),
        )
        .await
        .expect("the page saves");
        let view = || async {
            let response = app
                .request(
                    Request::get(format!("/item/{id}"))
                        .header(header::HOST, &site.host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            let status = response.status();
            let cached = header_of(&response, "cache-control");
            let html = body_of(response).await;
            assert_eq!(status, StatusCode::OK, "{html}");
            assert!(html.contains("On the site."), "{html}");
            (html, cached)
        };
        let (html, cached) = view().await;
        assert!(html.contains(&format!("probe {marker}")), "{html}");
        assert_eq!(cached, "private, no-store");
        assert_eq!(calls(app, &marker).await, 1);

        site_plugins::set_for_site(&app.db, &site.machine, PLUGIN, false)
            .await
            .expect("stop running it on the site");
        let (html, cached) = view().await;
        assert!(!html.contains("probe"), "{html}");
        assert_ne!(
            cached, "private, no-store",
            "with nothing live drawn, no cache is told to leave the page"
        );
        assert!(!html.contains("pb-render-error"), "{html}");
        assert_eq!(calls(app, &marker).await, 1, "the plugin was not called");
    });
}

/// A form sent from the site's front page comes back on the front page.
#[test]
fn a_failed_submission_from_the_front_page_comes_back_there() {
    run_test(async {
        let app = host_app();
        let site = running_site(app).await;
        let name = seed_counter(app, 3).await;
        tenant_scope::scope(
            site.scope,
            Box::pin(async {
                let id = create_on(
                    app,
                    site.owner,
                    page(vec![text("Welcome in."), counter(&name), signup(&name)]),
                )
                .await
                .expect("the page saves");
                trovato_kernel::models::SiteConfig::set_here(
                    &app.db,
                    "site_front_page",
                    json!(format!("/item/{id}")),
                )
                .await
                .expect("make it the front page");
            }),
        )
        .await;

        let response = app
            .request(
                Request::get("/")
                    .header(header::HOST, &site.host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let cookies = common::extract_cookies(&response);
        let html = body_of(response).await;
        assert!(html.contains("Welcome in."), "{html}");
        let send = |body: String| async {
            app.request_with_cookies(
                Request::post(ACTION)
                    .header(header::HOST, &site.host)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(&cookies))
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await
        };
        let hidden = hidden_fields(signup_forms(&html)[0]);
        let response = send(format!("{hidden}&email=wrong")).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let html = body_of(response).await;
        assert!(html.contains("Welcome in."), "{html}");
        let forms = signup_forms(&html);
        assert!(forms[0].contains("Enter a full email address."), "{html}");
        assert!(forms[0].contains(r#"value="wrong""#), "{html}");

        let good = format!("{}&email=ann%40example.test", hidden_fields(forms[0]));
        let response = send(good).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(header_of(&response, "location"), "/");
        assert_eq!(signups(app, &name).await.len(), 1);
    });
}

/// A form served on one site is not taken on another that runs the same
/// plugin, whoever sends it.
#[test]
fn a_form_of_another_site_is_refused() {
    run_test(async {
        let app = host_app();
        let (here, there) = (running_site(app).await, running_site(app).await);
        let name = seed_counter(app, 0).await;
        let mut pages = Vec::new();
        for site in [&here, &there] {
            let id = tenant_scope::scope(
                site.scope,
                Box::pin(create_on(app, site.owner, page(vec![signup(&name)]))),
            )
            .await
            .expect("the page saves");
            let response = app
                .request(
                    Request::get(format!("/item/{id}"))
                        .header(header::HOST, &site.host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            let cookies = common::extract_cookies(&response);
            pages.push((cookies, body_of(response).await));
        }
        let (cookies, there_html) = &pages[1];
        let foreign = with_token_of(signup_forms(&pages[0].1)[0], signup_forms(there_html)[0]);
        let response = app
            .request_with_cookies(
                Request::post(ACTION)
                    .header(header::HOST, &there.host)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", common::test_ip_for(cookies))
                    .body(Body::from(format!("{foreign}&email=x%40example.test")))
                    .unwrap(),
                cookies,
            )
            .await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);
        assert!(signups(app, &name).await.is_empty());
    });
}

/// A component file with a live block holding a listing, for a registry of
/// this test's own.
const LISTING: &str = r#"
type = "LiveListing"
label = "Live listing"
category = "content"
live = true
[[fields]]
name = "listing"
type = "reference"
target = "gather"
label = "Listing"
"#;

/// A block of a plugin the site does not run refers to nothing there, so its
/// listings are not read and take none of the page's allowance.
#[test]
fn a_block_not_drawn_here_refers_to_nothing() {
    use trovato_kernel::content::page_builder::{PuckPage, collect_references};
    use trovato_kernel::content::page_builder_components::{
        ComponentRegistry, PluginComponentSource,
    };
    run_test(async {
        let app = host_app();
        let site = running_site(app).await;
        let dir = tempfile::tempdir().expect("a directory");
        std::fs::create_dir(dir.path().join("components")).unwrap();
        std::fs::write(
            dir.path().join("components/live-listing.component.toml"),
            LISTING,
        )
        .unwrap();
        let registry = ComponentRegistry::load(&[PluginComponentSource {
            name: PLUGIN.to_string(),
            dir: dir.path().to_path_buf(),
        }])
        .expect("the component loads");
        let holds: PuckPage = serde_json::from_value(page(vec![json!({
            "type": "LiveListing",
            "props": { "id": "a", "listing": Uuid::now_v7().to_string() }
        })]))
        .unwrap();
        let count = || {
            tenant_scope::scope(
                site.scope,
                Box::pin(async { collect_references(&holds, &registry).len() }),
            )
        };
        assert_eq!(count().await, 1, "while the site runs the plugin");
        site_plugins::set_for_site(&app.db, &site.machine, PLUGIN, false)
            .await
            .expect("stop running it on the site");
        assert_eq!(count().await, 0, "once it does not");
    });
}

/// A plugin whose manifest lists `tap_component` and whose module has none
/// stops the start, naming the component file.
#[test]
fn a_module_without_the_tap_stops_the_start() {
    const NAME: &str = "b651_no_tap";
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("b651_no_tap").await;
        trovato_kernel::plugin::status::install_plugin(db.pool(), NAME, "1.0.0")
            .await
            .expect("enable the plugin");
        let plugins = tempfile::tempdir().expect("a directory");
        let dir = plugins.path().join(NAME);
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::write(
            dir.join(format!("{NAME}.info.toml")),
            format!(
                "name = \"{NAME}\"\ndescription = \"test\"\nversion = \"1.0.0\"\n\
                 api_version = \"{}.{}\"\n[taps]\nimplements = [\"tap_component\"]\n",
                trovato_kernel::plugin::KERNEL_API_VERSION.0,
                trovato_kernel::plugin::KERNEL_API_VERSION.1,
            ),
        )
        .unwrap();
        // A module that holds nothing.
        std::fs::write(dir.join(format!("{NAME}.wasm")), b"\0asm\x01\0\0\0").unwrap();
        std::fs::write(
            dir.join("components/seats.component.toml"),
            "type = \"Seats\"\nlabel = \"Seats\"\ncategory = \"c\"\nlive = true\n",
        )
        .unwrap();
        let mut config = trovato_kernel::config::Config::from_env().expect("load the config");
        config.database_url = db.url();
        config.plugins_dirs = vec![plugins.path().to_path_buf()];
        let started = Box::pin(trovato_kernel::state::AppState::new(&config)).await;
        let message = format!("{:#}", started.err().expect("the start is refused"));
        for part in ["seats.component.toml", "tap_component", "exports none"] {
            assert!(message.contains(part), "{message}");
        }
    });
}
