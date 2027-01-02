#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `form.human_check` slot (B317a, `docs/design/slots.md`).
//!
//! With `SLOT_FORM_HUMAN_CHECK=plugin:test_human_check`, the forms the kernel
//! marks carry the widget the provider describes, the page's policy allows the
//! provider's sources, and an anonymous submission is accepted only when the
//! provider answers `pass`. With `builtin`, nothing changes.
//!
//! One contract suite (`contract_*`), run against both providers of the slot:
//! the `test_human_check` fixture plugin and `trovato_captcha`, which verifies
//! with Cloudflare Turnstile (B317b). Each one's verify step calls a mock on
//! `127.0.0.1` (reached through `allow_loopback_http_for_tests`). The
//! fixture's description is changed through its site variable `describe`, and
//! every test of this file takes one turn (`TURN`), held across processes, so
//! no test sees another's variables.
//!
//! Needs PostgreSQL and Redis, and the plugins built by
//! `scripts/ci-build-plugins.sh`.

mod common;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use common::{TestApp, defer_cleanup, extract_cookies, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::plugin::status;
use trovato_kernel::slots::SlotChoices;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const FIXTURE: &str = "test_human_check";
const CONTACT: &str = "trovato_contact";
const SETTING: &str = "SLOT_FORM_HUMAN_CHECK";

/// What the fixture describes.
const SCRIPT: &str = "https://challenge.human-check.test/api.js";
const CHALLENGE: &str = "https://challenge.human-check.test";
const VERIFIER: &str = "https://verify.human-check.test";
const TOKEN_FIELD: &str = "test-human-check-token";
const ELEMENT: &str = r#"class="test-human-check""#;

const CAPTCHA: &str = "trovato_captcha";
/// What `trovato_captcha` describes.
const TURNSTILE_SCRIPT: &str = "https://challenges.cloudflare.com/turnstile/v0/api.js";
const TURNSTILE: &str = "https://challenges.cloudflare.com";
const TURNSTILE_FIELD: &str = "cf-turnstile-response";
const TURNSTILE_ELEMENT: &str = r#"class="cf-turnstile""#;
/// The keys these tests set. The mock reads them; Cloudflare never does.
const TURNSTILE_SITE_KEY: &str = "b317b-site-key";
const TURNSTILE_SECRET: &str = "b317b-secret&key";

/// The token the mock passes.
const GOOD: &str = "good-token";

/// What the kernel says when it could not ask, or the provider could not
/// answer.
const TRY_AGAIN: &str = "try again";
/// The fixture's own words for a wrong token.
const WRONG: &str = "The fixture says this token is wrong.";

/// The fixture's variables are site wide: one test of this file at a time,
/// in every process.
static TURN: common::SiteLock = common::SiteLock::new("human_check_slot_test");

/// `trovato_captcha`'s variables are site wide too, and `plugin_settings_test`
/// writes its secret under the same name.
static CAPTCHA_SETTINGS: common::SiteLock = common::SiteLock::new("trovato_captcha_settings");

/// One provider of the slot, as the contract suite sees it.
struct Case {
    /// The process's app with this provider chosen.
    app: fn() -> &'static TestApp,
    /// The challenge script and element the kernel renders.
    script: &'static str,
    element: &'static str,
    site_key: &'static str,
    token_field: &'static str,
    /// What the provider says of a token its verifier refuses.
    wrong: &'static str,
    /// Tokens the provider gets no usable verdict for.
    broken: &'static [&'static str],
}

const FIXTURE_CASE: Case = Case {
    app: provider_app,
    script: SCRIPT,
    element: ELEMENT,
    site_key: "fixture-site-key",
    token_field: TOKEN_FIELD,
    wrong: WRONG,
    broken: &["trap", "slow", "junk"],
};

const CAPTCHA_CASE: Case = Case {
    app: captcha_app,
    script: TURNSTILE_SCRIPT,
    element: TURNSTILE_ELEMENT,
    site_key: TURNSTILE_SITE_KEY,
    token_field: TURNSTILE_FIELD,
    wrong: "CAPTCHA verification failed",
    // `down`: an HTTP 500 whose body claims success.
    broken: &["junk", "down"],
};

/// The provider app's `HUMAN_CHECK_FORMS`: the default four forms and the
/// set-password form, which only an operator's list marks.
const MARKED: &str = "comment_form,user_register,user_password_reset_request,\
     trovato_contact_message,user_password_reset";

/// Item type the comment cases post to.
const ITEM_TYPE: &str = "human_check_slot_test";
const TYPE_SEED_LOCK: i64 = 0x_B317_A000_0001;

// ---------------------------------------------------------------------------
// The mock verifier
// ---------------------------------------------------------------------------

/// A verifier on `127.0.0.1`: `good-token` passes, `slow` answers after three
/// seconds (past the fixture's one second timeout), `junk` answers a body that
/// is not JSON, `down` answers a 500 that claims success, anything else fails.
/// Records every request. `url` speaks the fixture's JSON, `siteverify_url`
/// Turnstile's form.
struct Mock {
    url: String,
    siteverify_url: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Mock {
    async fn start() -> Self {
        let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .route("/verify", post(Self::answer))
            .route("/siteverify", post(Self::siteverify))
            .with_state(Arc::clone(&seen));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}/verify");
        trovato_kernel::host::allow_loopback_http_for_tests(&url);
        let siteverify_url = format!("http://{addr}/siteverify");
        trovato_kernel::host::allow_loopback_http_for_tests(&siteverify_url);
        Self {
            url,
            siteverify_url,
            seen,
        }
    }

    /// Cloudflare's siteverify: a form in, `{"success", "error-codes"}` out.
    /// Records the posted pairs in order, so a test sees a parameter sent
    /// twice.
    async fn siteverify(
        State(seen): State<Arc<Mutex<Vec<Value>>>>,
        body: String,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let value = |name: &str| {
            pairs
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        };
        let token = value("response").unwrap_or_default();
        let secret = value("secret").unwrap_or_default();
        seen.lock().unwrap().push(json!({
            "token": token,
            "client_address": value("remoteip"),
            "pairs": pairs,
        }));
        let refused = |code: &str| {
            axum::Json(json!({"success": false, "error-codes": [code]})).into_response()
        };
        match token.as_str() {
            _ if secret != TURNSTILE_SECRET => refused("invalid-input-secret"),
            GOOD => axum::Json(json!({"success": true, "error-codes": []})).into_response(),
            "junk" => "this is not json".into_response(),
            "down" => (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"success": true})),
            )
                .into_response(),
            _ => refused("invalid-input-response"),
        }
    }

    async fn answer(
        State(seen): State<Arc<Mutex<Vec<Value>>>>,
        body: String,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        seen.lock().unwrap().push(request.clone());
        match request["token"].as_str().unwrap_or_default() {
            GOOD => axum::Json(json!({"success": true})).into_response(),
            "slow" => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                axum::Json(json!({"success": true})).into_response()
            }
            "junk" => "this is not json".into_response(),
            _ => axum::Json(json!({"success": false})).into_response(),
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

/// The process's mock, started once on the shared runtime.
fn mock() -> &'static Mock {
    static MOCK: OnceLock<Mock> = OnceLock::new();
    MOCK.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(Mock::start()))
            .join()
            .expect("mock start thread panicked")
    })
}

// ---------------------------------------------------------------------------
// Apps
// ---------------------------------------------------------------------------

/// The slot choice with `plugin` chosen.
fn chosen(plugin: &str) -> SlotChoices {
    SlotChoices::from_settings(|k| (k == SETTING).then(|| format!("plugin:{plugin}"))).unwrap()
}

/// An app with `provider` chosen and the contact plugin enabled. Both
/// plugins' status rows are put back once it is built; the app keeps what it
/// loaded.
async fn build_provider_app(provider: &'static str) -> TestApp {
    common::plugin_turns::in_plugin_status_turns_put_back(&[provider, CONTACT], async {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
        common::ensure_database_migrated(&url).await;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        for plugin in [provider, CONTACT] {
            status::install_plugin(&pool, plugin, "0.108.0")
                .await
                .unwrap();
            status::set_status(&pool, plugin, status::STATUS_ENABLED)
                .await
                .unwrap();
        }
        pool.close().await;
        TestApp::with_config(|c| {
            c.plugins_dirs = vec![common::project_root().join("plugins")];
            c.slots = chosen(provider);
            c.human_check_forms =
                trovato_kernel::services::human_check::forms_from_setting(Some(MARKED)).unwrap();
        })
        .await
    })
    .await
}

/// The process's app with the fixture chosen, built once off thread (its
/// future is not `Send`).
fn provider_app() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_provider_app(FIXTURE)))
            .join()
            .expect("provider app init thread panicked")
    })
}

/// The process's app with `trovato_captcha` chosen. The policy gains the
/// provider's sources at startup, so the caller has set the site key
/// ([`captcha_keys`]) before the first use.
fn captcha_app() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_provider_app(CAPTCHA)))
            .join()
            .expect("captcha app init thread panicked")
    })
}

// ---------------------------------------------------------------------------
// Site state, each piece put back by the test that changed it
// ---------------------------------------------------------------------------

/// Set the fixture's site variable `name` for this test.
async fn set_variable(db: &sqlx::PgPool, name: &str, value: &str) {
    set_plugin_variable(db, FIXTURE, name, value).await;
}

/// Set the site variable `name` of `plugin` for this test.
async fn set_plugin_variable(db: &sqlx::PgPool, plugin: &str, name: &str, value: &str) {
    let key = format!("plugin.{plugin}.{name}");
    SiteConfig::set(db, &key, json!(value)).await.unwrap();
    let db = db.clone();
    defer_cleanup(move || async move {
        let _ = SiteConfig::delete(&db, &key).await;
    });
}

/// Point the fixture at `url` for this test.
async fn verify_at(db: &sqlx::PgPool, url: &str) {
    set_variable(db, "verify_url", url).await;
}

/// Hold `trovato_captcha`'s settings for this test, with both Turnstile keys
/// set and siteverify at the mock.
async fn captcha_keys() {
    CAPTCHA_SETTINGS.hold().await;
    let db = &shared_app().await.db;
    for (name, value) in [
        ("turnstile_site_key", TURNSTILE_SITE_KEY),
        ("turnstile_secret_key", TURNSTILE_SECRET),
        ("turnstile_verify_url", mock().siteverify_url.as_str()),
    ] {
        set_plugin_variable(db, CAPTCHA, name, value).await;
    }
}

/// Take `trovato_captcha`'s variable `name` away; [`captcha_keys`] cleans up.
async fn unset_captcha(db: &sqlx::PgPool, name: &str) {
    SiteConfig::delete(db, &format!("plugin.{CAPTCHA}.{name}"))
        .await
        .unwrap();
}

/// Open registration for this test, putting the setting back after.
async fn open_registration(db: &sqlx::PgPool) {
    common::USER_REGISTRATION.hold().await;
    let mut saved = Vec::new();
    for key in ["user_registration", "allow_user_registration"] {
        saved.push((key, SiteConfig::get(db, key).await.ok().flatten()));
    }
    let pool = db.clone();
    defer_cleanup(move || async move {
        for (key, value) in saved {
            match value {
                Some(value) => {
                    let _ = SiteConfig::set(&pool, key, value).await;
                }
                None => {
                    let _ = SiteConfig::delete(&pool, key).await;
                }
            }
        }
    });
    trovato_kernel::models::RegistrationMode::Open
        .save(db)
        .await
        .unwrap();
}

/// Remove the account `name` if a test made it.
fn forget_account(db: &sqlx::PgPool, name: &str) {
    let (db, name) = (db.clone(), name.to_string());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&name)
            .execute(&db)
            .await;
    });
}

async fn account_exists(db: &sqlx::PgPool, name: &str) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users WHERE name = $1")
        .bind(name)
        .fetch_one(db)
        .await
        .unwrap()
        > 0
}

/// A published item comments may be posted on, removed after the test with
/// its comments.
async fn item_for_comments(app: &TestApp) -> Uuid {
    app.ensure_plugin_enabled("trovato_comments").await;
    let mut tx = app.db.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Human Check Slot Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let id = app
        .state
        .items()
        .create(
            trovato_kernel::models::CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: "Human check slot".to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("human check slot test".to_string()),
            },
            &admin,
        )
        .await
        .unwrap()
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query(common::comments::REMOVE_ON)
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        // The type goes too once no item of it is left; the lock keeps a
        // test seeding it at the same time from losing it.
        if let Ok(mut tx) = pool.begin().await {
            let _ = sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(TYPE_SEED_LOCK)
                .execute(&mut *tx)
                .await;
            let _ = sqlx::query(
                "DELETE FROM item_type WHERE type = $1 \
                 AND NOT EXISTS (SELECT 1 FROM item WHERE type = $1)",
            )
            .bind(ITEM_TYPE)
            .execute(&mut *tx)
            .await;
            let _ = tx.commit().await;
        }
    });
    id
}

/// Whether `html` is the reset request page's answer, the step after the
/// check: the generic answer, or the one a site without mail gives.
fn reset_answered(html: &str) -> bool {
    html.contains(r#"role="status">If an account with that email exists"#)
        || html.contains(r#"role="status">This site cannot send email right now"#)
}

/// Whether `html` is what the contact plugin's submit handler answers: the
/// message sent, or (on a site without mail) the error it gives after trying.
fn contact_answered(html: &str) -> bool {
    html.contains("contact-sent") || html.contains("contact-error")
}

// ---------------------------------------------------------------------------
// Visiting and posting
// ---------------------------------------------------------------------------

/// A browser: its cookies and its address.
struct Visitor {
    cookies: String,
    ip: String,
}

impl Visitor {
    fn anonymous(tag: &str) -> Self {
        Self {
            cookies: String::new(),
            ip: common::test_ip_for(&format!("b317a-{tag}-{}", Uuid::now_v7())),
        }
    }

    async fn signed_in(app: &TestApp) -> Self {
        let name = common::username("b317a");
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        forget_account(&app.db, &name);
        Self {
            cookies,
            ip: common::test_ip_for(&name),
        }
    }

    fn keep(&mut self, response: &axum::response::Response) {
        let cookies = extract_cookies(response);
        if !cookies.is_empty() {
            self.cookies = cookies;
        }
    }

    /// GET `path`: the status, the policy served and the page.
    async fn get(&mut self, app: &TestApp, path: &str) -> (StatusCode, String, String) {
        let response = app
            .request_with_cookies(
                Request::get(path)
                    .header("x-forwarded-for", &self.ip)
                    .body(Body::empty())
                    .unwrap(),
                &self.cookies,
            )
            .await;
        self.keep(&response);
        let status = response.status();
        let csp = response
            .headers()
            .get("content-security-policy")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (status, csp, String::from_utf8_lossy(&bytes).to_string())
    }

    /// Post the form `form_id` of `html` to `path` with its tokens and
    /// `fields`.
    async fn post(
        &mut self,
        app: &TestApp,
        path: &str,
        html: &str,
        form_id: &str,
        fields: &[(&str, &str)],
    ) -> (StatusCode, String) {
        let form = common::form_in(html, form_id).unwrap_or_else(|| panic!("no {form_id} form"));
        let mut body = String::new();
        for name in ["_token", "_form_build_id"] {
            if let Some(value) = common::input_value_in(form, name) {
                body.push_str(&format!("{name}={}&", urlencoding::encode(&value)));
            }
        }
        for (name, value) in fields {
            body.push_str(&format!(
                "{}={}&",
                urlencoding::encode(name),
                urlencoding::encode(value)
            ));
        }
        let response = app
            .request_with_cookies(
                Request::post(path)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::ACCEPT, "text/html")
                    .header("x-forwarded-for", &self.ip)
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        self.keep(&response);
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }
}

/// The public forms the slot marks by default, the page each is on and the
/// fields a valid submission fills (`{n}` is replaced by a fresh name).
struct PublicForm {
    form_id: &'static str,
    path: &'static str,
    fields: &'static [(&'static str, &'static str)],
}

const REGISTER: PublicForm = PublicForm {
    form_id: "user_register",
    path: "/user/register",
    fields: &[
        ("username", "{n}"),
        ("mail", "{n}@example.com"),
        ("password", "b317a-Password-123!"),
        ("confirm_password", "b317a-Password-123!"),
    ],
};

const RESET: PublicForm = PublicForm {
    form_id: "user_password_reset_request",
    path: "/user/password-reset",
    fields: &[("email", "{n}@example.com")],
};

const CONTACT_FORM: PublicForm = PublicForm {
    form_id: "trovato_contact_message",
    path: "/contact",
    fields: &[
        ("name", "B317a visitor"),
        ("email", "{n}@example.com"),
        ("subject", "Hello"),
        ("message", "A message from the human check test."),
    ],
};

fn fields_for(form: &PublicForm, name: &str) -> Vec<(&'static str, String)> {
    form.fields
        .iter()
        .map(|(k, v)| (*k, v.replace("{n}", name)))
        .collect()
}

/// Post `form` as a fresh anonymous visitor with `token` in the fixture's
/// token field (`None`: the field is not posted at all).
async fn post_public(
    app: &TestApp,
    form: &PublicForm,
    name: &str,
    token: Option<&str>,
) -> (StatusCode, String) {
    post_public_in(app, form, name, TOKEN_FIELD, token).await
}

/// [`post_public`] with the token in `token_field`.
async fn post_public_in(
    app: &TestApp,
    form: &PublicForm,
    name: &str,
    token_field: &str,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut visitor = Visitor::anonymous(form.form_id);
    let (status, _, html) = visitor.get(app, form.path).await;
    assert_eq!(status, StatusCode::OK, "{}: {html}", form.path);
    let owned = fields_for(form, name);
    let mut fields: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
    if let Some(token) = token {
        fields.push((token_field, token));
    }
    visitor
        .post(app, form.path, &html, form.form_id, &fields)
        .await
}

/// The widget's element and script are on the form `form_id` of `html`, the
/// element above the form's submit button.
fn assert_widget(case: &Case, html: &str, form_id: &str) {
    let (script, site_key) = (case.script, case.site_key);
    let form = common::form_in(html, form_id).unwrap_or_else(|| panic!("no {form_id} form"));
    let element = form
        .find(case.element)
        .unwrap_or_else(|| panic!("{form_id}: no widget element in {form}"));
    assert!(
        form.contains(&format!(r#"data-sitekey="{site_key}""#)),
        "{form_id}: the element's data attribute"
    );
    assert!(
        form.contains(&format!(r#"<script src="{script}" async defer></script>"#)),
        "{form_id}: the provider's script, async and deferred: {form}"
    );
    assert!(
        !form.contains("integrity=") || !form[element..].contains("integrity="),
        "{form_id}: the provider's script carries no integrity hash"
    );
    let submit = form
        .find(r#"type="submit""#)
        .unwrap_or_else(|| panic!("{form_id}: no submit button"));
    assert!(
        element < submit,
        "{form_id}: the widget is above the button"
    );
}

/// No widget anywhere on `html`.
fn assert_no_widget(html: &str, what: &str) {
    assert!(!html.contains(ELEMENT), "{what}: a widget element");
    assert!(!html.contains(SCRIPT), "{what}: the provider's script");
    assert!(!html.contains("human-check"), "{what}: human check markup");
}

/// The policy carries the fixture's sources in the right directives.
fn assert_sources(csp: &str) {
    let directive = |name: &str| {
        csp.split(';')
            .map(str::trim)
            .find(|d| d.starts_with(&format!("{name} ")))
            .unwrap_or_else(|| panic!("no {name} in {csp}"))
            .to_string()
    };
    assert!(directive("script-src").contains(CHALLENGE), "{csp}");
    assert_eq!(
        directive("frame-src"),
        format!("frame-src 'self' {CHALLENGE}")
    );
    assert!(directive("connect-src").contains(VERIFIER), "{csp}");
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    assert!(!csp.contains('*'), "{csp}");
}

/// The policy served with `builtin`, byte for byte what it was before the
/// slot.
const TODAYS_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
     style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; \
     object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// The refusal shown beside the widget, as the element's error.
fn assert_refused_beside_widget(html: &str, form_id: &str, words: &str) {
    let form = common::form_in(html, form_id).unwrap_or_else(|| panic!("no {form_id} form"));
    let widget = form
        .find("form-item--human-check")
        .unwrap_or_else(|| panic!("{form_id}: no widget on the form shown again: {form}"));
    let rest = &form[widget..];
    let at = rest
        .to_lowercase()
        .find(&words.to_lowercase())
        .unwrap_or_else(|| panic!("{form_id}: '{words}' is not beside the widget: {rest}"));
    let submit = rest.find(r#"type="submit""#).unwrap_or(rest.len());
    assert!(at < submit, "{form_id}: the refusal is with the widget");
}

// ---------------------------------------------------------------------------
// (a) Which forms carry the widget, and the policy
// ---------------------------------------------------------------------------

/// Every marked public form carries the widget; `assert_policy` checks the
/// policy each page is served with.
async fn contract_widget(case: &Case, assert_policy: fn(&str)) {
    let app = (case.app)();
    open_registration(&app.db).await;
    for form in [&REGISTER, &RESET, &CONTACT_FORM] {
        let mut visitor = Visitor::anonymous(form.form_id);
        let (status, csp, html) = visitor.get(app, form.path).await;
        assert_eq!(status, StatusCode::OK, "{}: {html}", form.path);
        assert_widget(case, &html, form.form_id);
        assert_policy(&csp);
    }
}

#[test]
fn the_marked_public_forms_carry_the_widget_and_the_policy_its_sources() {
    run_test(async {
        TURN.hold().await;
        contract_widget(&FIXTURE_CASE, assert_sources).await;
    });
}

#[test]
fn captcha_the_marked_public_forms_carry_turnstile_and_the_policy_only_its_origin() {
    run_test(async {
        TURN.hold().await;
        captcha_keys().await;
        contract_widget(&CAPTCHA_CASE, |csp| {
            // Today's policy, Cloudflare's origin in two directives, and not
            // one thing more.
            let expected = TODAYS_CSP.replace(
                "'wasm-unsafe-eval'",
                &format!("'wasm-unsafe-eval' {TURNSTILE}"),
            );
            assert_eq!(csp, format!("{expected}; frame-src 'self' {TURNSTILE}"));
        })
        .await;
    });
}

#[test]
fn login_admin_forms_and_the_comment_form_carry_no_widget() {
    run_test(async {
        TURN.hold().await;
        let app = provider_app();
        // Sign in is left out: its lockout already limits guessing.
        let mut visitor = Visitor::anonymous("login");
        let (status, _, html) = visitor.get(app, "/user/login").await;
        assert_eq!(status, StatusCode::OK);
        assert!(common::form_in(&html, "user_login").is_some(), "{html}");
        assert_no_widget(&html, "user_login");

        // An admin form, as an administrator, is never challenged.
        let mut admin = Visitor::signed_in(app).await;
        for path in ["/admin/config/site", "/admin/structure/types/add"] {
            let (status, _, html) = admin.get(app, path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_no_widget(&html, path);
        }

        // Anonymous visitors cannot comment on this kernel (the form needs a
        // signed in viewer), so the anonymous item page has no comment form
        // at all, and the signed in one has it without the widget.
        let item = item_for_comments(app).await;
        let mut anonymous = Visitor::anonymous("comment");
        let (status, _, html) = anonymous.get(app, &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(common::form_in(&html, "comment_form").is_none());
        assert_no_widget(&html, "anonymous item page");
        let (status, _, html) = admin.get(app, &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(common::form_in(&html, "comment_form").is_some(), "{html}");
        assert_no_widget(&html, "signed in item page");
    });
}

// ---------------------------------------------------------------------------
// (b) The token decides
// ---------------------------------------------------------------------------

/// A token the verifier accepts sends every marked form on, and the provider
/// is asked once per submission. Returns what the verifier heard of the
/// registration.
async fn contract_valid_token(case: &Case) -> Value {
    let app = (case.app)();
    let mock = mock();
    open_registration(&app.db).await;
    let name = common::username("b317a-pass");
    forget_account(&app.db, &name);
    let before = mock.requests().len();
    let (status, html) = post_public_in(app, &REGISTER, &name, case.token_field, Some(GOOD)).await;
    assert!(
        status.is_success() || status.is_redirection(),
        "{status}: {html}"
    );
    assert!(account_exists(&app.db, &name).await, "registered: {html}");
    let asked = mock.requests();
    assert_eq!(
        asked.len(),
        before + 1,
        "verify is asked once per submission"
    );
    let last = asked.last().unwrap().clone();
    assert_eq!(last["token"], GOOD);
    assert!(
        last["client_address"]
            .as_str()
            .is_some_and(|a| !a.is_empty()),
        "{last}"
    );

    // The other forms pass with the same token.
    for form in [&RESET, &CONTACT_FORM] {
        let (status, html) = post_public_in(app, form, &name, case.token_field, Some(GOOD)).await;
        // Past the check, the handler answered: the reset request's
        // answer page, the contact plugin's own answer.
        if form.form_id == RESET.form_id {
            assert_eq!(status, StatusCode::OK, "{html}");
            assert!(reset_answered(&html), "the reset was asked: {html}");
        } else {
            assert!(contact_answered(&html), "the message was handled: {html}");
        }
        assert!(!html.contains(case.wrong), "{}: {html}", form.form_id);
        assert!(
            !html.to_lowercase().contains("complete the human check"),
            "{}: {html}",
            form.form_id
        );
        // The kernel's own refusal, not the page's other "try again"
        // strings (an upload's, the assistant's).
        assert!(
            !html.contains("The human check could not be completed"),
            "{}: {html}",
            form.form_id
        );
    }
    last
}

#[test]
fn a_valid_token_passes_and_the_provider_hears_the_form_and_address() {
    run_test(async {
        TURN.hold().await;
        verify_at(&provider_app().db, &mock().url).await;
        let heard = contract_valid_token(&FIXTURE_CASE).await;
        assert_eq!(heard["form_id"], "user_register");
    });
}

#[test]
fn captcha_a_token_siteverify_accepts_passes_every_marked_form() {
    run_test(async {
        TURN.hold().await;
        captcha_keys().await;
        let heard = contract_valid_token(&CAPTCHA_CASE).await;
        // The secret's own `&` arrives inside its value.
        assert_eq!(
            heard["pairs"],
            json!([
                ["secret", TURNSTILE_SECRET],
                ["response", GOOD],
                ["remoteip", heard["client_address"]],
            ])
        );
    });
}

/// A missing, empty or wrong token is refused beside the widget on every
/// marked form, and nothing is saved.
async fn contract_refused_token(case: &Case) {
    let app = (case.app)();
    open_registration(&app.db).await;
    for (token, words) in [
        (None, "complete the human check"),
        (Some(""), "complete the human check"),
        (Some("wrong-token"), case.wrong),
    ] {
        let name = common::username("b317a-refused");
        forget_account(&app.db, &name);
        let (_, html) = post_public_in(app, &REGISTER, &name, case.token_field, token).await;
        assert_refused_beside_widget(&html, "user_register", words);
        assert!(
            !account_exists(&app.db, &name).await,
            "{token:?} registered"
        );

        let (_, html) = post_public_in(app, &CONTACT_FORM, &name, case.token_field, token).await;
        assert_refused_beside_widget(&html, "trovato_contact_message", words);
        assert!(!contact_answered(&html), "{token:?}: {html}");

        let (_, html) = post_public_in(app, &RESET, &name, case.token_field, token).await;
        assert_refused_beside_widget(&html, "user_password_reset_request", words);
        assert!(!reset_answered(&html), "{token:?}: the reset was asked");
    }
}

#[test]
fn a_missing_empty_or_wrong_token_is_refused_beside_the_widget_and_nothing_is_saved() {
    run_test(async {
        TURN.hold().await;
        verify_at(&provider_app().db, &mock().url).await;
        contract_refused_token(&FIXTURE_CASE).await;
    });
}

#[test]
fn captcha_a_missing_empty_or_wrong_token_is_refused_and_nothing_is_saved() {
    run_test(async {
        TURN.hold().await;
        captcha_keys().await;
        contract_refused_token(&CAPTCHA_CASE).await;
    });
}

/// The token is the visitor's: parameters written into it stay one value of
/// `response`, so they neither replace the secret nor shorten the token.
#[test]
fn captcha_a_token_holding_form_parameters_arrives_as_one_response() {
    run_test(async {
        TURN.hold().await;
        captcha_keys().await;
        let app = captcha_app();
        open_registration(&app.db).await;
        let name = common::username("b317b-inject");
        forget_account(&app.db, &name);
        let token = format!("x&secret=x&response={GOOD}");
        let before = mock().requests().len();
        let (_, html) = post_public_in(app, &REGISTER, &name, TURNSTILE_FIELD, Some(&token)).await;
        assert_refused_beside_widget(&html, "user_register", CAPTCHA_CASE.wrong);
        assert!(!account_exists(&app.db, &name).await);
        let asked = mock().requests();
        assert_eq!(asked.len(), before + 1);
        let pairs = asked.last().unwrap()["pairs"].clone();
        assert_eq!(pairs.as_array().unwrap().len(), 3, "{pairs}");
        assert_eq!(pairs[0], json!(["secret", TURNSTILE_SECRET]));
        assert_eq!(pairs[1], json!(["response", token]));
    });
}

// ---------------------------------------------------------------------------
// (c) A provider that cannot answer refuses the submission
// ---------------------------------------------------------------------------

/// A provider that gets no usable verdict (its broken tokens, then nothing
/// listening at its variable `plugin`.`url_variable`) refuses with "try again".
async fn contract_no_verdict(case: &Case, plugin: &str, url_variable: &str) {
    let app = (case.app)();
    open_registration(&app.db).await;
    for token in case.broken {
        let name = common::username("b317a-broken");
        forget_account(&app.db, &name);
        let (_, html) = post_public_in(app, &REGISTER, &name, case.token_field, Some(token)).await;
        assert_refused_beside_widget(&html, "user_register", TRY_AGAIN);
        assert!(!account_exists(&app.db, &name).await, "{token} registered");
    }

    // Nothing listening where the verifier should be.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let nowhere = format!("http://{closed}/verify");
    trovato_kernel::host::allow_loopback_http_for_tests(&nowhere);
    let key = format!("plugin.{plugin}.{url_variable}");
    SiteConfig::set(&app.db, &key, json!(nowhere))
        .await
        .unwrap();
    let name = common::username("b317a-down");
    forget_account(&app.db, &name);
    let (_, html) = post_public_in(app, &REGISTER, &name, case.token_field, Some(GOOD)).await;
    assert_refused_beside_widget(&html, "user_register", TRY_AGAIN);
    assert!(!account_exists(&app.db, &name).await);
}

#[test]
fn a_trap_timeout_unreadable_answer_or_unreachable_verifier_refuses_with_try_again() {
    run_test(async {
        TURN.hold().await;
        verify_at(&provider_app().db, &mock().url).await;
        contract_no_verdict(&FIXTURE_CASE, FIXTURE, "verify_url").await;
    });
}

#[test]
fn captcha_an_unreadable_failed_or_unreachable_siteverify_refuses_with_try_again() {
    run_test(async {
        TURN.hold().await;
        captcha_keys().await;
        contract_no_verdict(&CAPTCHA_CASE, CAPTCHA, "turnstile_verify_url").await;
    });
}

#[test]
fn captcha_with_either_key_missing_every_submission_is_refused_and_nothing_is_asked() {
    run_test(async {
        TURN.hold().await;
        captcha_keys().await;
        let app = captcha_app();
        open_registration(&app.db).await;
        let before = mock().requests().len();

        // No secret: the widget shows, and no token can be verified.
        unset_captcha(&app.db, "turnstile_secret_key").await;
        let name = common::username("b317b-nosecret");
        forget_account(&app.db, &name);
        let (_, html) = post_public_in(app, &REGISTER, &name, TURNSTILE_FIELD, Some(GOOD)).await;
        assert_widget(&CAPTCHA_CASE, &html, "user_register");
        assert_refused_beside_widget(&html, "user_register", TRY_AGAIN);
        assert!(!account_exists(&app.db, &name).await);

        // No site key: no widget, and the form says so.
        set_plugin_variable(&app.db, CAPTCHA, "turnstile_secret_key", TURNSTILE_SECRET).await;
        unset_captcha(&app.db, "turnstile_site_key").await;
        let mut visitor = Visitor::anonymous("b317b-nokey");
        let (status, _, html) = visitor.get(app, "/user/register").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let form = common::form_in(&html, "user_register").unwrap();
        assert!(!form.contains("<script"), "{form}");
        assert!(!form.contains(TURNSTILE_ELEMENT), "{form}");
        assert!(
            form.contains("The human check is not available right now"),
            "{form}"
        );
        let (_, html) = post_public_in(app, &REGISTER, &name, TURNSTILE_FIELD, Some(GOOD)).await;
        assert_refused_beside_widget(&html, "user_register", TRY_AGAIN);
        assert!(!account_exists(&app.db, &name).await);
        assert_eq!(mock().requests().len(), before, "nothing was asked");
    });
}

// ---------------------------------------------------------------------------
// (d) A signed in viewer is never challenged
// ---------------------------------------------------------------------------

#[test]
fn a_signed_in_viewer_is_never_challenged() {
    run_test(async {
        TURN.hold().await;
        let app = provider_app();
        let mock = mock();
        verify_at(&app.db, &mock.url).await;
        let before = mock.requests().len();
        let mut member = Visitor::signed_in(app).await;
        let (status, _, html) = member.get(app, "/contact").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_no_widget(&html, "signed in contact form");
        let owned = fields_for(&CONTACT_FORM, "b317a-member");
        let fields: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (_, answer) = member
            .post(app, "/contact", &html, CONTACT_FORM.form_id, &fields)
            .await;
        assert!(!answer.contains("human-check"), "{answer}");
        assert!(!answer.to_lowercase().contains("complete the human check"));
        assert!(
            contact_answered(&answer),
            "the message was handled: {answer}"
        );

        let item = item_for_comments(app).await;
        let (_, _, page) = member.get(app, &format!("/item/{item}")).await;
        let (status, answer) = member
            .post(
                app,
                &format!("/api/v1/item/{item}/comments"),
                &page,
                "comment_form",
                &[("body", "B317a signed in comment"), ("parent_id", "")],
            )
            .await;
        assert!(
            status.is_redirection() || status.is_success(),
            "{status}: {answer}"
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE host_id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(count, 1, "the signed in comment was saved");
        assert_eq!(mock.requests().len(), before, "nothing was verified");
    });
}

// ---------------------------------------------------------------------------
// (e) builtin changes nothing
// ---------------------------------------------------------------------------

#[test]
fn with_builtin_no_form_carries_a_widget_and_the_policy_is_todays() {
    run_test(async {
        TURN.hold().await;
        let app = shared_app().await;
        assert!(
            app.state.slots().providers("form.human_check").len() <= 1,
            "one provider at most"
        );
        open_registration(&app.db).await;
        for path in ["/user/register", "/user/password-reset", "/user/login"] {
            let mut visitor = Visitor::anonymous("builtin");
            let (status, csp, html) = visitor.get(app, path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_no_widget(&html, path);
            assert_eq!(csp, TODAYS_CSP, "{path}");
        }
        // A registration with no token at all goes through as before.
        let name = common::username("b317a-builtin");
        forget_account(&app.db, &name);
        let (status, html) = post_public(app, &REGISTER, &name, None).await;
        assert!(status.is_success() || status.is_redirection(), "{status}");
        assert!(account_exists(&app.db, &name).await, "{html}");
        let (_, html) = post_public(app, &RESET, &name, None).await;
        assert!(!html.contains("human-check"), "{html}");
    });
}

// ---------------------------------------------------------------------------
// (f) and (g) What the slot refuses at load and at startup
// ---------------------------------------------------------------------------

/// A manifest offering the slot, declaring `interfaces`.
fn manifest(interfaces: &str) -> String {
    format!(
        r#"name = "b317a_offer"
description = "offers the human check"
version = "0.108.0"
api_version = "0.108"
default_enabled = false
dependencies = []

[taps]
implements = ["tap_slot_form_human_check"]

[slots]
provides = ["form.human_check"]

[capabilities]
host_interfaces = [{interfaces}]
"#
    )
}

#[test]
fn a_provider_declaring_db_or_mail_is_refused_at_load() {
    let path = std::path::Path::new("b317a_offer.info.toml");
    let parse = |interfaces: &str| {
        trovato_kernel::plugin::PluginInfo::parse_str(&manifest(interfaces), path)
    };
    parse(r#""http", "logging", "variables""#).expect("an allowed provider loads");
    for bad in ["db", "mail"] {
        let e = parse(&format!(r#""http", "{bad}""#))
            .unwrap_err()
            .to_string();
        assert!(e.contains("form.human_check"), "{e}");
        assert!(e.contains(&format!("'{bad}'")), "{e}");
    }
}

#[test]
fn a_list_in_the_setting_refuses_to_start() {
    let e =
        SlotChoices::from_settings(|k| (k == SETTING).then(|| format!("plugin:{FIXTURE},builtin")))
            .unwrap_err();
    assert!(e.to_string().contains("exactly one provider"), "{e}");
    assert!(e.to_string().contains(SETTING), "{e}");
    let one = chosen(FIXTURE);
    assert_eq!(
        one.providers("form.human_check"),
        [trovato_kernel::slots::Provider::Plugin(FIXTURE.to_string())]
    );
}

// ---------------------------------------------------------------------------
// (h) A description the kernel refuses fails the form closed
// ---------------------------------------------------------------------------

#[test]
fn a_refused_description_shows_no_widget_and_refuses_every_submission() {
    run_test(async {
        TURN.hold().await;
        let app = provider_app();
        let mock = mock();
        verify_at(&app.db, &mock.url).await;
        open_registration(&app.db).await;
        for mode in ["http_script", "bad_tag", "bad_attr", "bad_field", "bad_csp"] {
            let key = format!("plugin.{FIXTURE}.describe");
            SiteConfig::set(&app.db, &key, json!(mode)).await.unwrap();
            let db = app.db.clone();
            defer_cleanup(move || async move {
                let _ = SiteConfig::delete(&db, &key).await;
            });
            let mut visitor = Visitor::anonymous(mode);
            let (status, _, html) = visitor.get(app, "/user/register").await;
            assert_eq!(status, StatusCode::OK, "{mode}");
            let form = common::form_in(&html, "user_register").unwrap();
            assert!(
                !form.contains("<script"),
                "{mode}: a script was rendered: {form}"
            );
            assert!(!form.contains("onload"), "{mode}: {form}");
            assert!(!form.contains("<iframe"), "{mode}: {form}");
            assert!(form.contains("form-item--human-check"), "{mode}: {form}");

            let name = common::username("b317a-closed");
            forget_account(&app.db, &name);
            let (_, html) = post_public(app, &REGISTER, &name, Some(GOOD)).await;
            assert_refused_beside_widget(&html, "user_register", TRY_AGAIN);
            assert!(!account_exists(&app.db, &name).await, "{mode}: registered");
        }
    });
}

#[test]
fn a_refused_description_at_startup_adds_nothing_to_the_policy() {
    run_test(async {
        TURN.hold().await;
        let db = shared_app().await.db.clone();
        set_variable(&db, "describe", "bad_csp").await;
        // Built off thread: its future is not `Send`.
        let handle = common::shared_runtime_handle();
        let app = std::thread::spawn(move || handle.block_on(build_provider_app(FIXTURE)))
            .join()
            .expect("app init thread panicked");
        let mut visitor = Visitor::anonymous("startup");
        let (status, csp, _) = visitor.get(&app, "/user/password-reset").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(csp, TODAYS_CSP);
    });
}

// ---------------------------------------------------------------------------
// JSON requests, a form only the operator's list marks, and the token field
// ---------------------------------------------------------------------------

/// POST `body` as JSON to `path` from `visitor`: the status and the body.
async fn post_json(
    app: &TestApp,
    visitor: &Visitor,
    path: &str,
    body: Value,
) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json")
                .header("x-forwarded-for", &visitor.ip)
                .body(Body::from(body.to_string()))
                .unwrap(),
            &visitor.cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[test]
fn a_json_reset_request_is_checked_for_an_anonymous_caller_only() {
    run_test(async {
        TURN.hold().await;
        let app = provider_app();
        let mock = mock();
        verify_at(&app.db, &mock.url).await;
        let email = format!("{}@example.com", common::username("b317a-json"));

        let anonymous = Visitor::anonymous("json-reset");
        let before = mock.requests().len();
        let (status, body) = post_json(
            app,
            &anonymous,
            "/user/password-reset",
            json!({"email": email}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("Complete the human check"), "{body}");
        assert_eq!(mock.requests().len(), before, "no token, nothing asked");

        let (status, body) = post_json(
            app,
            &anonymous,
            "/user/password-reset",
            json!({"email": email, TOKEN_FIELD: GOOD}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains(r#""success":true"#), "{body}");
        let asked = mock.requests();
        assert_eq!(asked.len(), before + 1);
        assert_eq!(asked.last().unwrap()["form_id"], RESET.form_id);

        // A caller the session signs in sends no token and is not asked.
        let member = Visitor::signed_in(app).await;
        let before = mock.requests().len();
        let (status, body) = post_json(
            app,
            &member,
            "/user/password-reset",
            json!({"email": email}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            mock.requests().len(),
            before,
            "a signed in caller is not checked"
        );
    });
}

#[test]
fn a_form_the_operators_list_marks_is_checked_as_a_page_and_as_json() {
    run_test(async {
        TURN.hold().await;
        let app = provider_app();
        let mock = mock();
        verify_at(&app.db, &mock.url).await;
        let name = common::username("b317a-setpw");
        app.create_test_user(
            &name,
            "b317a-Old-Password-1!",
            &format!("{name}@example.com"),
        )
        .await;
        forget_account(&app.db, &name);
        let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let (_, token) =
            trovato_kernel::models::password_reset::PasswordResetToken::create(&app.db, user)
                .await
                .unwrap();
        let link = format!("/user/password-reset/{token}");

        // `user_password_reset` is not a default form; the list marks it.
        let mut visitor = Visitor::anonymous("set-password");
        let (status, csp, html) = visitor.get(app, &link).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_widget(&FIXTURE_CASE, &html, "user_password_reset");
        assert_sources(&csp);

        // As JSON: refused without a token, and the link is not spent.
        let password = "b317a-New-Password-2!";
        let (status, body) = post_json(app, &visitor, &link, json!({"password": password})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("Complete the human check"), "{body}");
        let (status, body) = post_json(
            app,
            &visitor,
            &link,
            json!({"password": password, TOKEN_FIELD: GOOD}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the link still works: {body}");
        assert!(body.contains("Password has been reset"), "{body}");
    });
}

#[test]
fn a_token_field_naming_one_of_the_forms_inputs_is_never_read() {
    run_test(async {
        TURN.hold().await;
        let app = provider_app();
        let mock = mock();
        verify_at(&app.db, &mock.url).await;
        open_registration(&app.db).await;
        set_variable(&app.db, "describe", "password_field").await;

        // The page: no widget to fill, the form refused.
        let mut visitor = Visitor::anonymous("password-field");
        let (status, _, html) = visitor.get(app, "/user/register").await;
        assert_eq!(status, StatusCode::OK);
        let form = common::form_in(&html, "user_register").unwrap();
        assert!(form.contains("form-item--human-check"), "{form}");
        assert!(!form.contains("<script"), "{form}");

        // A registration whose password is a token the verifier would pass:
        // never sent to the provider, and refused.
        let before = mock.requests().len();
        let name = common::username("b317a-pwfield");
        forget_account(&app.db, &name);
        let mail = format!("{name}@example.com");
        let fields = [
            ("username", name.as_str()),
            ("mail", mail.as_str()),
            ("password", GOOD),
            ("confirm_password", GOOD),
        ];
        let (_, answer) = visitor
            .post(app, "/user/register", &html, "user_register", &fields)
            .await;
        assert_refused_beside_widget(&answer, "user_register", TRY_AGAIN);
        assert!(!account_exists(&app.db, &name).await);

        // As JSON: the request reads its own password, so the token field
        // finds nothing.
        let (status, body) = post_json(
            app,
            &Visitor::anonymous("password-field-json"),
            "/user/register/json",
            json!({"username": name, "mail": mail, "password": GOOD, "confirm_password": GOOD}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("Complete the human check"), "{body}");
        assert!(!account_exists(&app.db, &name).await);
        assert_eq!(
            mock.requests().len(),
            before,
            "nothing, the password least of all, reached the provider"
        );
    });
}
