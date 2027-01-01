//! People, browsers, factors, passkeys and an external provider for the tests
//! about signing in with a second factor, shared by `second_factor_login_test`
//! and `second_factor_required_test` through `#[path]`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::common::{self, TestApp, defer_cleanup};
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use serde_json::{Value, json};
use tower_sessions::session::Id;
use tower_sessions::session_store::SessionStore;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{SiteConfig, UserTotp, WebauthnCredential};
use trovato_kernel::secret_box::SecretBox;
use trovato_kernel::services::second_factor::{self, Confirmed};
use trovato_kernel::services::totp;
use uuid::Uuid;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

pub const LOGIN: &str = "/user/login";
pub const JSON_LOGIN: &str = "/user/login/json";
pub const VERIFY: &str = "/user/login/verify";
pub const LOGIN_FORM: &str = "user_login";
pub const VERIFY_FORM: &str = "user_login_verify";
pub const TWO_FACTOR: &str = "/user/two-factor";
pub const RESET_FORM: &str = "user_second_factor_reset_form";
pub const PASSWORD: &str = "correct-horse-battery-staple";
pub const KEY: [u8; 32] = [7; 32];
/// The session key of a sign in that waits for its code.
pub const PENDING: &str = "pending_sign_in";
pub const SUCCEEDED: &str = "auth.login_succeeded";
pub const FAILED: &str = "auth.login_failed";

static APP: OnceLock<TestApp> = OnceLock::new();

/// The app of this file: the shared one's settings, with an `ENCRYPTION_KEY`.
pub fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(|c| {
                c.encryption_key = Some(KEY.into());
            }))
        })
        .join()
        .expect("second factor app init thread panicked")
    })
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

/// An account of the test's own, removed when it ends.
pub struct Account {
    pub app: &'static TestApp,
    pub id: Uuid,
    pub name: String,
    pub mail: String,
}

/// An authenticator app and its ten recovery codes.
pub struct Factor {
    pub secret: Vec<u8>,
    pub recovery: Vec<String>,
}

impl Factor {
    /// The code the app shows, `steps` from now.
    pub fn code(&self, steps: i64) -> String {
        let now = chrono::Utc::now().timestamp() + steps * 30;
        totp::build_totp(Some(self.secret.clone()), "x", "x")
            .unwrap()
            .generate(u64::try_from(now).unwrap())
            .to_string()
    }

    /// A six digit code that is not one of the app's for minutes to come.
    pub fn wrong(&self) -> String {
        let near: Vec<String> = (-3..10).map(|n| self.code(n)).collect();
        (0..100)
            .map(|n| format!("{n:06}"))
            .find(|c| !near.contains(c))
            .unwrap()
    }
}

impl Account {
    pub async fn new(prefix: &str) -> Self {
        Self::on(app(), prefix, false).await
    }

    pub async fn on(app: &'static TestApp, prefix: &str, admin: bool) -> Self {
        let name = common::username(prefix);
        let mail = format!("{name}@test.local");
        if admin {
            app.create_test_admin(&name, PASSWORD, &mail).await;
        } else {
            app.create_test_user(&name, PASSWORD, &mail).await;
        }
        let id = common::user_id_of(app, &name).await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        Self {
            app,
            id,
            name,
            mail,
        }
    }

    /// Set a factor up, confirmed, with every code of its window unspent.
    pub async fn enrol(&self) -> Factor {
        self.enrol_under(KEY).await
    }

    pub async fn enrol_under(&self, key: [u8; 32]) -> Factor {
        let sealed_box = SecretBox::new(key);
        let db = &self.app.db;
        second_factor::start(db, &sealed_box, self.id, "x", "x")
            .await
            .unwrap()
            .expect("no factor yet");
        let row = UserTotp::find(db, self.id).await.unwrap().unwrap();
        let mut factor = Factor {
            secret: totp::unseal_secret(&sealed_box, self.id, &row.secret).unwrap(),
            recovery: Vec::new(),
        };
        let confirmed = second_factor::confirm(
            db,
            &sealed_box,
            self.app.state.security_audit(),
            self.id,
            &factor.code(0),
            "192.0.2.1",
        )
        .await
        .unwrap();
        let Confirmed::Now(codes) = confirmed else {
            panic!("the factor was not confirmed");
        };
        factor.recovery = codes;
        self.unspend().await;
        factor
    }

    /// Let the codes of this moment be used again: a test has no time to wait
    /// for the next one.
    pub async fn unspend(&self) {
        sqlx::query("UPDATE user_totp SET last_used_step = 0 WHERE user_id = $1")
            .bind(self.id)
            .execute(&self.app.db)
            .await
            .unwrap();
    }

    pub async fn has_factor(&self) -> bool {
        second_factor::is_on(&self.app.db, self.id).await.unwrap()
    }

    /// The `details` of the account's events of one kind, oldest first.
    pub async fn events(&self, kind: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT details FROM security_audit_log WHERE user_id = $1 AND kind = $2 ORDER BY id",
        )
        .bind(self.id)
        .bind(kind)
        .fetch_all(&self.app.db)
        .await
        .unwrap()
    }

    /// How each successful sign in was made, oldest first.
    pub async fn methods(&self) -> Vec<String> {
        self.events(SUCCEEDED)
            .await
            .iter()
            .map(|d| d["method"].as_str().unwrap().to_string())
            .collect()
    }

    /// Whether a sign in was ever recorded, which is also when
    /// `tap_user_login` runs (`UserService::record_login` does both).
    pub async fn login_recorded(&self) -> bool {
        sqlx::query_scalar("SELECT login IS NOT NULL FROM users WHERE id = $1")
            .bind(self.id)
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    /// Start the account's password limit over, for a test about another one.
    pub async fn forget_attempts(&self) {
        self.app
            .state
            .rate_limiter()
            .reset("password", &self.id.to_string())
            .await
            .unwrap();
    }

    pub async fn sql(&self, sql: &'static str) {
        sqlx::query(sql)
            .bind(self.id)
            .execute(&self.app.db)
            .await
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// Browsers
// ---------------------------------------------------------------------------

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub html: String,
}

impl Answer {
    pub fn location(&self) -> Option<&str> {
        self.headers
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap())
    }

    /// The answer redirects to `path`.
    #[track_caller]
    pub fn goes_to(&self, path: &str) {
        assert_eq!(self.status, StatusCode::SEE_OTHER, "{}", self.html);
        assert_eq!(self.location(), Some(path));
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.html).unwrap_or(Value::Null)
    }
}

/// Somebody at a browser, at an address of their own.
#[derive(Clone)]
pub struct Browser {
    pub app: &'static TestApp,
    pub host: Option<String>,
    pub ip: String,
    pub cookies: String,
}

impl Browser {
    pub fn new(app: &'static TestApp) -> Self {
        Self {
            app,
            host: None,
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    pub async fn send(&mut self, mut request: Request<Body>) -> Answer {
        let headers = request.headers_mut();
        headers
            .entry(header::ACCEPT)
            .or_insert("text/html".parse().unwrap());
        headers.insert("x-forwarded-for", self.ip.parse().unwrap());
        if let Some(host) = &self.host {
            headers.insert(header::HOST, host.parse().unwrap());
        }
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let set = common::extract_cookies(&response);
        if !set.is_empty() {
            self.cookies = set;
        }
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024).await.unwrap();
        Answer {
            status: parts.status,
            headers: parts.headers,
            html: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub async fn get(&mut self, path: &str) -> Answer {
        self.send(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    pub async fn post(&mut self, path: &str, body: String) -> Answer {
        self.send(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
    }

    pub async fn post_json(&mut self, path: &str, body: Value) -> Answer {
        self.send(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    /// Send the sign in form with `more` fields after the name and password.
    pub async fn sign_in(&mut self, name: &str, password: &str, more: &str) -> Answer {
        let page = self.get(LOGIN).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        let form = common::form_fields(&page.html, LOGIN_FORM);
        self.post(
            LOGIN,
            format!(
                "{form}&username={}&password={}{more}",
                urlencoding::encode(name),
                urlencoding::encode(password)
            ),
        )
        .await
    }

    /// Type the right password of `account` and stop where the code is asked.
    pub async fn stopped(app: &'static TestApp, account: &Account) -> Self {
        let mut browser = Self::new(app);
        let answer = browser.sign_in(&account.name, PASSWORD, "").await;
        answer.goes_to(VERIFY);
        browser
    }

    /// The fields of the code form, which the page must show.
    pub async fn code_form(&mut self) -> String {
        let page = self.get(VERIFY).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        common::form_fields(&page.html, VERIFY_FORM)
    }

    pub async fn type_code(&mut self, code: &str) -> Answer {
        let form = self.code_form().await;
        self.post(VERIFY, format!("{form}&code={code}")).await
    }

    /// Whose session this is: `None` while nobody is signed in.
    pub async fn signed_in(&self) -> bool {
        let mut look = self.clone();
        look.get("/user/profile").await.status == StatusCode::OK
    }

    /// Nobody is signed in, whichever door is tried.
    pub async fn is_nobody(&self) {
        for path in [
            "/user/profile",
            "/user/two-factor",
            "/user/sessions",
            "/user/tokens",
            "/admin",
            "/admin/people",
        ] {
            let mut look = self.clone();
            let answer = look.get(path).await;
            assert!(
                matches!(
                    answer.status,
                    StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED | StatusCode::SEE_OTHER
                ),
                "{path} answered {}",
                answer.status
            );
        }
        let mut look = self.clone();
        let answer = look
            .post_json("/api/v1/tools/user_unlock", json!({"id": Uuid::nil()}))
            .await;
        assert!(answer.status.is_client_error(), "{}", answer.status);
        assert!(!self.record().await.contains_key("user_id"));
    }

    /// The code step is over for this browser: its page leads back to the
    /// sign in form and nobody is signed in.
    pub async fn starts_over(&self) {
        let mut look = self.clone();
        look.get(VERIFY).await.goes_to(LOGIN);
        self.is_nobody().await;
    }

    pub fn session_id(&self) -> Option<Id> {
        self.cookies
            .split("; ")
            .find_map(|c| c.strip_prefix("id="))?
            .parse()
            .ok()
    }

    /// What the server keeps under this browser's session.
    pub async fn record(&self) -> HashMap<String, Value> {
        let Some(id) = self.session_id() else {
            return HashMap::new();
        };
        sessions()
            .await
            .load(&id)
            .await
            .unwrap()
            .map(|record| record.data)
            .unwrap_or_default()
    }

    pub async fn waits(&self) -> bool {
        self.record().await.contains_key(PENDING)
    }
}

pub type Sessions = tower_sessions_redis_store::RedisStore<fred::clients::Pool>;

/// The session store the apps here write to.
pub async fn sessions() -> Sessions {
    let url = trovato_test_utils::env::redis_url();
    let pool = trovato_kernel::session::create_session_pool(&url)
        .await
        .unwrap();
    Sessions::new(pool)
}

/// A provider on this machine whose answer the test chooses.
pub struct Provider {
    pub key: String,
    /// What names this provider beside a subject.
    pub issuer: String,
    pub claims: Arc<Mutex<Value>>,
}

impl Provider {
    pub async fn start(trusted: bool) -> Self {
        use axum::routing::{get, post};
        let app = app();
        app.state.set_plugin_enabled("trovato_oidc_login", true);
        common::ensure_plugin_tables(app, "trovato_oidc_login");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        for path in ["/authorize", "/token", "/user"] {
            trovato_kernel::host::allow_loopback_http_for_tests(&format!("{base}{path}"));
        }
        let claims = Arc::new(Mutex::new(Value::Null));
        let answer = claims.clone();
        let router = axum::Router::new()
            .route(
                "/token",
                post(|| async { axum::Json(json!({"access_token": "issued"})) }),
            )
            .route(
                "/user",
                get(move || async move { axum::Json(answer.lock().unwrap().clone()) }),
            );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        defer_cleanup(move || async move {
            server.abort();
        });
        let key = format!("b352{:020x}", Uuid::new_v4().as_u128() >> 48);
        let config_key = format!("plugin.trovato_oidc_login.provider_{key}");
        let settings = json!({
            "kind": "oauth2", "enabled": true, "label": "Example", "client_id": "test",
            "scopes": "profile", "trusted_email": trusted,
            "authorize_url": format!("{base}/authorize"),
            "token_url": format!("{base}/token"),
            "userinfo_url": format!("{base}/user"),
            "subject_claim": "sub", "name_claim": "name", "email_claim": "email",
            "verified_claim": "email_verified",
        });
        SiteConfig::set(&app.db, &config_key, json!(settings.to_string()))
            .await
            .unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_config WHERE key = $1 AND tenant_id = $2")
                .bind(config_key)
                .bind(DEFAULT_TENANT_ID)
                .execute(&db)
                .await;
        });
        Self {
            key,
            issuer: format!("{base}/user"),
            claims,
        }
    }

    /// Come back from the provider as `subject`, whose address is `mail`.
    pub async fn sign_in(&self, browser: &mut Browser, subject: &str, mail: &str) -> Answer {
        *self.claims.lock().unwrap() = json!({
            "sub": subject, "name": "somebody", "email": mail, "email_verified": true,
        });
        let start = browser
            .get(&format!(
                "/user/external/{}/start?destination=/welcome",
                self.key
            ))
            .await;
        assert_eq!(start.status, StatusCode::SEE_OTHER, "{}", start.html);
        let target = url::Url::parse(start.location().unwrap()).unwrap();
        let state = target
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        browser
            .get(&format!(
                "/user/external/{}/callback?state={state}&code=issued",
                self.key
            ))
            .await
    }

    pub async fn links(&self, account: &Account) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM external_identity WHERE user_id = $1 AND provider = $2",
        )
        .bind(account.id)
        .bind(&self.key)
        .fetch_one(&account.app.db)
        .await
        .unwrap()
    }
}

/// Register a passkey for the account signed in at `browser`.
pub async fn register_passkey(browser: &mut Browser) -> WebauthnAuthenticator<SoftPasskey> {
    register_passkey_with(browser, json!({"current_password": PASSWORD})).await
}

/// [`register_passkey`], with `proof` as the proof that the account is its
/// owner's (B674): `current_password`, `code` or `passkey`.
pub async fn register_passkey_with(
    browser: &mut Browser,
    proof: Value,
) -> WebauthnAuthenticator<SoftPasskey> {
    let (passkey, token, body) = start_passkey_with(browser, proof).await;
    let done = finish_passkey(browser, &token, body).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.html);
    passkey
}

/// The first half of a registration: the passkey, and the token and the body
/// that [`finish_passkey`] sends.
pub async fn start_passkey(
    browser: &mut Browser,
) -> (WebauthnAuthenticator<SoftPasskey>, String, Value) {
    start_passkey_with(browser, json!({"current_password": PASSWORD})).await
}

/// [`start_passkey`], with `proof` as the proof.
pub async fn start_passkey_with(
    browser: &mut Browser,
    proof: Value,
) -> (WebauthnAuthenticator<SoftPasskey>, String, Value) {
    let token = page_token(browser).await;
    let started = browser
        .send(passkey_request(
            "/user/webauthn/register/start",
            &token,
            &proof,
        ))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.html);
    let started = started.json();
    let mut passkey = WebauthnAuthenticator::new(SoftPasskey::new(true));
    let credential = passkey
        .do_registration(
            relying_party(browser.app),
            serde_json::from_value(started["options"].clone()).unwrap(),
        )
        .unwrap();
    let token = started["csrf_token"].as_str().unwrap().to_string();
    (passkey, token, json!({"credential": credential}))
}

/// The CSRF token of the passkeys page.
pub async fn page_token(browser: &mut Browser) -> String {
    let page = browser.get("/user/passkeys").await.html;
    let marker = r#"name="csrf-token" content=""#;
    let from = page.find(marker).unwrap() + marker.len();
    page[from..].split('"').next().unwrap().to_string()
}

/// The assertion `passkey` gives to the proof ceremony of `purpose`, for the
/// body of the request it proves the account for.
pub async fn passkey_proof(
    browser: &mut Browser,
    passkey: &mut WebauthnAuthenticator<SoftPasskey>,
    purpose: &str,
) -> Value {
    let token = page_token(browser).await;
    let started = browser
        .send(passkey_request(
            "/user/webauthn/proof/start",
            &token,
            &json!({"purpose": purpose}),
        ))
        .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.html);
    let assertion = passkey
        .do_authentication(
            relying_party(browser.app),
            serde_json::from_value(started.json()["options"].clone()).unwrap(),
        )
        .unwrap();
    serde_json::to_value(assertion).unwrap()
}

pub async fn finish_passkey(browser: &mut Browser, token: &str, body: Value) -> Answer {
    browser
        .send(passkey_request(
            "/user/webauthn/register/finish",
            token,
            &body,
        ))
        .await
}

fn passkey_request(path: &str, token: &str, body: &Value) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-csrf-token", token)
        .body(Body::from(body.to_string()))
        .unwrap()
}

pub fn relying_party(app: &TestApp) -> url::Url {
    app.state
        .webauthn()
        .expect("passkeys are configured")
        .get_allowed_origins()
        .first()
        .unwrap()
        .clone()
}

pub async fn passkeys(account: &Account) -> usize {
    WebauthnCredential::list_for_user(&account.app.db, account.id)
        .await
        .unwrap()
        .len()
}

/// Run the real binary, with no `ENCRYPTION_KEY`: a server that lost its key
/// is when this is needed.
pub async fn cli(args: &[&str]) -> (Option<i32>, String) {
    let work = tempfile::tempdir().unwrap();
    let root = common::project_root();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}
