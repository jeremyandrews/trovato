#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Signing in to an account with a second factor (B352).
//!
//! What must hold: a right password, an external sign in and an account
//! recovery each stop at `/user/login/verify`, where nobody is signed in yet;
//! only a right code, or an unused recovery code, makes the session, once;
//! everything that would have refused the sign in is asked again there; wrong
//! codes count toward the account's lockout and typing the password again
//! does not start the count over; a server that cannot check a code lets
//! nobody in; an administrator, and the command line, can take a factor off.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{SiteLock, TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use tower_sessions::session::Id;
use tower_sessions::session_store::SessionStore;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{SiteConfig, User, UserTotp, WebauthnCredential};
use trovato_kernel::secret_box::SecretBox;
use trovato_kernel::services::access_rule::{self, RuleStatus, RuleType};
use trovato_kernel::services::second_factor::{self, Confirmed};
use trovato_kernel::services::totp;
use uuid::Uuid;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

const LOGIN: &str = "/user/login";
const JSON_LOGIN: &str = "/user/login/json";
const VERIFY: &str = "/user/login/verify";
const LOGIN_FORM: &str = "user_login";
const VERIFY_FORM: &str = "user_login_verify";
const TWO_FACTOR: &str = "/user/two-factor";
const RESET_FORM: &str = "user_second_factor_reset_form";
const PASSWORD: &str = "correct-horse-battery-staple";
const KEY: [u8; 32] = [7; 32];
/// The session key of a sign in that waits for its code.
const PENDING: &str = "pending_sign_in";
const SUCCEEDED: &str = "auth.login_succeeded";
const FAILED: &str = "auth.login_failed";

static APP: OnceLock<TestApp> = OnceLock::new();

/// The app of this file: the shared one's settings, with an `ENCRYPTION_KEY`.
fn app() -> &'static TestApp {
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
struct Account {
    app: &'static TestApp,
    id: Uuid,
    name: String,
    mail: String,
}

/// An authenticator app and its ten recovery codes.
struct Factor {
    secret: Vec<u8>,
    recovery: Vec<String>,
}

impl Factor {
    /// The code the app shows, `steps` from now.
    fn code(&self, steps: i64) -> String {
        let now = chrono::Utc::now().timestamp() + steps * 30;
        totp::build_totp(Some(self.secret.clone()), "x", "x")
            .unwrap()
            .generate(u64::try_from(now).unwrap())
            .to_string()
    }

    /// A six digit code that is not one of the app's for minutes to come.
    fn wrong(&self) -> String {
        let near: Vec<String> = (-3..10).map(|n| self.code(n)).collect();
        (0..100)
            .map(|n| format!("{n:06}"))
            .find(|c| !near.contains(c))
            .unwrap()
    }
}

impl Account {
    async fn new(prefix: &str) -> Self {
        Self::on(app(), prefix, false).await
    }

    async fn on(app: &'static TestApp, prefix: &str, admin: bool) -> Self {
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
    async fn enrol(&self) -> Factor {
        self.enrol_under(KEY).await
    }

    async fn enrol_under(&self, key: [u8; 32]) -> Factor {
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
    async fn unspend(&self) {
        sqlx::query("UPDATE user_totp SET last_used_step = 0 WHERE user_id = $1")
            .bind(self.id)
            .execute(&self.app.db)
            .await
            .unwrap();
    }

    async fn has_factor(&self) -> bool {
        second_factor::is_on(&self.app.db, self.id).await.unwrap()
    }

    /// The `details` of the account's events of one kind, oldest first.
    async fn events(&self, kind: &str) -> Vec<Value> {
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
    async fn methods(&self) -> Vec<String> {
        self.events(SUCCEEDED)
            .await
            .iter()
            .map(|d| d["method"].as_str().unwrap().to_string())
            .collect()
    }

    /// Whether a sign in was ever recorded, which is also when
    /// `tap_user_login` runs (`UserService::record_login` does both).
    async fn login_recorded(&self) -> bool {
        sqlx::query_scalar("SELECT login IS NOT NULL FROM users WHERE id = $1")
            .bind(self.id)
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    /// Start the account's password limit over, for a test about another one.
    async fn forget_attempts(&self) {
        self.app
            .state
            .rate_limiter()
            .reset("password", &self.id.to_string())
            .await
            .unwrap();
    }

    async fn sql(&self, sql: &'static str) {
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

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    html: String,
}

impl Answer {
    fn location(&self) -> Option<&str> {
        self.headers
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap())
    }

    /// The answer redirects to `path`.
    #[track_caller]
    fn goes_to(&self, path: &str) {
        assert_eq!(self.status, StatusCode::SEE_OTHER, "{}", self.html);
        assert_eq!(self.location(), Some(path));
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.html).unwrap_or(Value::Null)
    }
}

/// Somebody at a browser, at an address of their own.
#[derive(Clone)]
struct Browser {
    app: &'static TestApp,
    host: Option<String>,
    ip: String,
    cookies: String,
}

impl Browser {
    fn new(app: &'static TestApp) -> Self {
        Self {
            app,
            host: None,
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    async fn send(&mut self, mut request: Request<Body>) -> Answer {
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

    async fn get(&mut self, path: &str) -> Answer {
        self.send(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    async fn post(&mut self, path: &str, body: String) -> Answer {
        self.send(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
    }

    async fn post_json(&mut self, path: &str, body: Value) -> Answer {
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
    async fn sign_in(&mut self, name: &str, password: &str, more: &str) -> Answer {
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
    async fn stopped(app: &'static TestApp, account: &Account) -> Self {
        let mut browser = Self::new(app);
        let answer = browser.sign_in(&account.name, PASSWORD, "").await;
        answer.goes_to(VERIFY);
        browser
    }

    /// The fields of the code form, which the page must show.
    async fn code_form(&mut self) -> String {
        let page = self.get(VERIFY).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        common::form_fields(&page.html, VERIFY_FORM)
    }

    async fn type_code(&mut self, code: &str) -> Answer {
        let form = self.code_form().await;
        self.post(VERIFY, format!("{form}&code={code}")).await
    }

    /// Whose session this is: `None` while nobody is signed in.
    async fn signed_in(&self) -> bool {
        let mut look = self.clone();
        look.get("/user/profile").await.status == StatusCode::OK
    }

    /// Nobody is signed in, whichever door is tried.
    async fn is_nobody(&self) {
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
    async fn starts_over(&self) {
        let mut look = self.clone();
        look.get(VERIFY).await.goes_to(LOGIN);
        self.is_nobody().await;
    }

    fn session_id(&self) -> Option<Id> {
        self.cookies
            .split("; ")
            .find_map(|c| c.strip_prefix("id="))?
            .parse()
            .ok()
    }

    /// What the server keeps under this browser's session.
    async fn record(&self) -> HashMap<String, Value> {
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

    async fn waits(&self) -> bool {
        self.record().await.contains_key(PENDING)
    }
}

type Sessions = tower_sessions_redis_store::RedisStore<fred::clients::Pool>;

/// The session store the apps here write to.
async fn sessions() -> Sessions {
    let url = trovato_test_utils::env::redis_url();
    let pool = trovato_kernel::session::create_session_pool(&url)
        .await
        .unwrap();
    Sessions::new(pool)
}

// ---------------------------------------------------------------------------
// The password form
// ---------------------------------------------------------------------------

/// The whole step: a right password signs nobody in and records nothing, a
/// wrong code is refused on the page, a right one signs in where the visitor
/// was going, under a new session id each time.
#[test]
fn a_right_password_waits_for_the_code() {
    run_test(async {
        let account = Account::new("b352_form").await;
        let factor = account.enrol().await;
        let mut browser = Browser::new(app());
        browser.get(LOGIN).await;
        let before = browser.cookies.clone();
        let answer = browser
            .sign_in(
                &account.name,
                PASSWORD,
                "&remember_me=1&destination=%2Fuser%2Fprofile%3Ftab%3D1",
            )
            .await;
        answer.goes_to(VERIFY);
        let waiting = browser.cookies.clone();
        assert_ne!(before, waiting, "the session id did not change");
        browser.is_nobody().await;
        assert!(browser.waits().await);
        assert!(!account.login_recorded().await);
        assert!(account.methods().await.is_empty());
        assert!(account.events(FAILED).await.is_empty());

        let page = browser.get(VERIFY).await;
        assert_eq!(page.status, StatusCode::OK);
        let cache = page.headers[header::CACHE_CONTROL].to_str().unwrap();
        assert!(cache.contains("no-store"), "{cache}");
        let form = common::form_in(&page.html, VERIFY_FORM).expect("the code form");
        assert!(form.contains(r#"autocomplete="one-time-code""#), "{form}");
        assert!(!page.html.contains(&account.name), "{}", page.html);

        let refused = browser.type_code(&factor.wrong()).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            refused.html.contains("That code is not correct"),
            "{}",
            refused.html
        );
        assert!(common::form_in(&refused.html, VERIFY_FORM).is_some());
        browser.is_nobody().await;
        let failed = account.events(FAILED).await;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0]["reason"], "second_factor");
        assert_eq!(failed[0]["method"], "password");
        assert!(!account.login_recorded().await);

        // Typed the way apps show it, in two groups.
        let code = factor.code(0);
        let typed = format!("{}+{}", &code[..3], &code[3..]);
        let done = browser.type_code(&typed).await;
        done.goes_to("/user/profile?tab=1");
        assert_ne!(browser.cookies, waiting, "the session id did not change");
        assert!(browser.signed_in().await);
        let record = browser.record().await;
        assert_eq!(record["remember_me"], json!(true));
        assert!(!record.contains_key(PENDING), "the marker outlived its use");
        assert!(account.login_recorded().await);
        assert_eq!(account.methods().await, ["password+totp"]);

        // The session that waited is worth nothing now.
        let mut old = browser.clone();
        old.cookies = waiting;
        old.starts_over().await;
    });
}

/// A destination on another site never survives, and a sign in without one
/// goes to the front page.
#[test]
fn an_unsafe_destination_is_dropped() {
    run_test(async {
        let account = Account::new("b352_dest").await;
        let factor = account.enrol().await;
        for more in [
            "",
            "&destination=https%3A%2F%2Fevil.example",
            "&destination=%2F%2Fevil.example",
            "&destination=%2F%5Cevil.example",
        ] {
            let mut browser = Browser::new(app());
            let answer = browser.sign_in(&account.name, PASSWORD, more).await;
            answer.goes_to(VERIFY);
            account.unspend().await;
            account.forget_attempts().await;
            browser.type_code(&factor.code(0)).await.goes_to("/");
            assert_eq!(browser.record().await["remember_me"], json!(false));
        }
    });
}

/// A recovery code stands in for the app, once.
#[test]
fn a_recovery_code_signs_in_once() {
    run_test(async {
        let account = Account::new("b352_recovery").await;
        let factor = account.enrol().await;
        let typed = factor.recovery[0].to_lowercase().replace('-', "+");
        let mut browser = Browser::stopped(app(), &account).await;
        browser.type_code(&typed).await.goes_to("/");
        assert!(browser.signed_in().await);
        assert_eq!(account.methods().await, ["password+recovery_code"]);
        let used = account.events("totp.recovery_code_used").await;
        assert_eq!(used.len(), 1);
        assert_eq!(used[0]["codes_left"], json!(9));

        let mut again = Browser::stopped(app(), &account).await;
        let refused = again.type_code(&factor.recovery[0]).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        again.is_nobody().await;
        assert_eq!(account.events("totp.recovery_code_used").await.len(), 1);
        assert_eq!(account.methods().await.len(), 1);
    });
}

/// One code, or one waiting sign in, used twice at the same moment makes one
/// session, and the other request is an answer, not a server error.
#[test]
fn two_requests_at_once_make_one_session() {
    run_test(async {
        let account = Account::new("b352_race").await;
        let factor = account.enrol().await;
        let mut sessions = 0;
        // Two browsers, one code; then one recovery code.
        for (round, code) in [factor.code(0), factor.recovery[0].clone()]
            .into_iter()
            .enumerate()
        {
            account.forget_attempts().await;
            let mut a = Browser::stopped(app(), &account).await;
            let mut b = Browser::stopped(app(), &account).await;
            let (one, two) = tokio::join!(a.type_code(&code), b.type_code(&code));
            assert!(!one.status.is_server_error() && !two.status.is_server_error());
            let signed = [a.signed_in().await, b.signed_in().await];
            assert_eq!(
                signed.iter().filter(|s| **s).count(),
                1,
                "round {round}: {} {}",
                one.status,
                two.status
            );
            sessions += 1;
            assert_eq!(account.methods().await.len(), sessions);
        }
        // One browser sends two right codes, each unspent, from two tabs.
        account.unspend().await;
        account.forget_attempts().await;
        let mut tab = Browser::stopped(app(), &account).await;
        let (first, second) = (tab.code_form().await, tab.code_form().await);
        let (mut left, mut right) = (tab.clone(), tab);
        let (one, two) = tokio::join!(
            left.post(VERIFY, format!("{first}&code={}", factor.code(0))),
            right.post(VERIFY, format!("{second}&code={}", factor.recovery[1])),
        );
        assert!(
            !one.status.is_server_error() && !two.status.is_server_error(),
            "{} {}",
            one.status,
            two.status
        );
        let signed = [left.signed_in().await, right.signed_in().await];
        assert_eq!(signed.iter().filter(|s| **s).count(), 1);
        assert_eq!(account.methods().await.len(), sessions + 1);
    });
}

/// Five wrong codes lock the account for that address. Typing the right
/// password between them does not start the count over, by name or by mail,
/// and a lock refuses the right code too.
#[test]
fn wrong_codes_reach_the_lockout_whatever_is_typed_between() {
    run_test(async {
        let account = Account::new("b352_lock").await;
        let factor = account.enrol().await;
        let mut browser = Browser::new(app());
        for n in 1..=5 {
            account.forget_attempts().await;
            let typed = if n % 2 == 0 {
                &account.mail
            } else {
                &account.name
            };
            browser.sign_in(typed, PASSWORD, "").await.goes_to(VERIFY);
            let refused = browser.type_code(&factor.wrong()).await;
            if n < 5 {
                assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{n}");
            } else {
                assert!(refused.html.contains("locked"), "{}", refused.html);
                assert!(common::form_in(&refused.html, VERIFY_FORM).is_none());
            }
        }
        browser.starts_over().await;
        assert_eq!(account.events(FAILED).await.len(), 5);
        account.forget_attempts().await;
        let locked = browser.sign_in(&account.name, PASSWORD, "").await;
        assert_eq!(locked.status, StatusCode::OK);
        assert!(locked.html.contains("locked"), "{}", locked.html);

        // Somewhere else the account still signs in, code and all.
        let mut elsewhere = Browser::stopped(app(), &account).await;
        elsewhere.type_code(&factor.code(0)).await.goes_to("/");
        assert!(elsewhere.signed_in().await);
    });
}

/// A new password, from the account's mailbox say, gives no new guesses at the
/// code, and neither does unlocking one's own account. Another administrator
/// can.
#[test]
fn a_new_password_does_not_forget_wrong_codes() {
    run_test(async {
        let app = app();
        let account = Account::on(app, "b352_fresh", true).await;
        let factor = account.enrol().await;
        // One browser, and so one address, throughout.
        let mut browser = Browser::new(app);
        for _ in 1..=5 {
            account.forget_attempts().await;
            browser
                .sign_in(&account.name, PASSWORD, "")
                .await
                .goes_to(VERIFY);
            browser.type_code(&factor.wrong()).await;
        }
        browser.starts_over().await;
        account.forget_attempts().await;
        let refused = browser.sign_in(&account.name, PASSWORD, "").await;
        assert!(refused.html.contains("locked"), "{}", refused.html);

        // A new password signs in again, as far as the code and no further.
        let context = trovato_kernel::tap::UserContext::system_unloaded();
        app.state
            .users()
            .update_password(account.id, PASSWORD, &context, "reset")
            .await
            .unwrap();
        let unlock = async |by: Uuid| {
            trovato_kernel::routes::web_tool::run(
                &app.state,
                by,
                "user_unlock",
                json!({ "id": account.id }),
            )
            .await
            .unwrap()
        };
        for own_unlock in [false, true] {
            if own_unlock {
                unlock(account.id).await;
            }
            account.forget_attempts().await;
            browser
                .sign_in(&account.name, PASSWORD, "")
                .await
                .goes_to(VERIFY);
            let still = browser.type_code(&factor.code(0)).await;
            assert!(still.html.contains("locked"), "{}", still.html);
            browser.is_nobody().await;
        }

        let boss = Account::on(app, "b352_unlock", true).await;
        assert_eq!(unlock(boss.id).await["was_locked"], true);
        account.forget_attempts().await;
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        browser.type_code(&factor.code(0)).await.goes_to("/");
        assert!(browser.signed_in().await);
    });
}

/// A session is in the account's device list from the answer that made it, so
/// ending the account's sessions ends one that made no request since. Signing
/// in as somebody else over an open session is a sign in like any other.
#[test]
fn a_session_never_used_since_is_ended_too() {
    run_test(async {
        let app = app();
        let account = Account::new("b352_idle").await;
        let factor = account.enrol().await;
        let mut thief = Browser::stopped(app, &account).await;
        thief.type_code(&factor.code(0)).await.goes_to("/");
        let ended = trovato_kernel::services::session_registry::end_user_sessions(
            &app.state,
            account.id,
            None,
            None,
            "second_factor_reset",
        )
        .await;
        assert_eq!(ended, 1);
        assert!(!thief.signed_in().await);

        let other = Account::new("b352_other").await;
        let mut shared = Browser::new(app);
        shared.sign_in(&other.name, PASSWORD, "").await.goes_to("/");
        account.unspend().await;
        shared
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        shared.type_code(&factor.code(0)).await.goes_to("/");
        for _ in 0..2 {
            assert_eq!(shared.get("/user/profile").await.status, StatusCode::OK);
        }
        let of = |id| app.state.session_registry().list(id);
        assert_eq!(of(account.id).await.unwrap().len(), 1);
        assert!(of(other.id).await.unwrap().is_empty());
    });
}

/// Turning the factor on ends the sessions made without it, and keeps the one
/// that turned it on.
#[test]
fn turning_the_factor_on_ends_the_other_sessions() {
    run_test(async {
        let account = Account::new("b352_on").await;
        let mut thief = Browser::new(app());
        thief
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        let mut owner = Browser::new(app());
        owner
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        let page = owner.get(TWO_FACTOR).await.html;
        let form = common::form_fields(&page, "user_two_factor_setup");
        let page = owner
            .post(
                &format!("{TWO_FACTOR}/setup"),
                format!("{form}&current_password={PASSWORD}"),
            )
            .await
            .html;
        let form = common::form_fields(&page, "user_two_factor_confirm");
        let row = UserTotp::find(&app().db, account.id)
            .await
            .unwrap()
            .unwrap();
        let secret = totp::unseal_secret(&SecretBox::new(KEY), account.id, &row.secret).unwrap();
        let code = Factor {
            secret,
            recovery: Vec::new(),
        }
        .code(0);
        let page = owner
            .post(
                &format!("{TWO_FACTOR}/confirm"),
                format!("{form}&code={code}"),
            )
            .await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        assert!(
            page.html.contains("signed out on your other devices"),
            "{}",
            page.html
        );
        assert!(account.has_factor().await);
        assert!(owner.signed_in().await);
        thief.is_nobody().await;
    });
}

/// A factor confirmed while a sign in without one is on its way leaves that
/// sign in without a session.
#[test]
fn a_factor_confirmed_during_a_sign_in_stops_it() {
    run_test(async {
        let app = app();
        let provider = Provider::start(true).await;
        let account = Account::new("b352_late").await;
        // An external sign in links the identity after it was decided and
        // before it makes a session. Another transaction that is linking the
        // same one makes it wait there, and nobody else. It links it to
        // somebody else, whose row that holds.
        let other = Account::new("b352_linking").await;
        let mut hold = app.db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO external_identity (tenant_id, provider, issuer, subject, user_id) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(DEFAULT_TENANT_ID)
        .bind(&provider.key)
        .bind(&provider.issuer)
        .bind("late")
        .bind(other.id)
        .execute(&mut *hold)
        .await
        .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *hold)
            .await
            .unwrap();
        let mut browser = Browser::new(app);
        let sign_in = async {
            let answer = provider.sign_in(&mut browser, "late", &account.mail).await;
            (browser, answer)
        };
        let confirm = async {
            let mut waits = false;
            for _ in 0..400 {
                waits = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(holder)
                .fetch_one(&app.db)
                .await
                .unwrap();
                if waits {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            account.enrol().await;
            hold.rollback().await.unwrap();
            waits
        };
        let ((browser, answer), waited) = tokio::join!(sign_in, confirm);
        assert!(waited, "the sign in never came to the link");
        assert!(answer.status.is_client_error(), "{}", answer.html);
        browser.is_nobody().await;
        assert!(!account.login_recorded().await);
        assert!(account.methods().await.is_empty());
        let failed = account.events(FAILED).await;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0]["reason"], "second_factor");
        let listed = app.state.session_registry().list(account.id).await;
        assert!(listed.unwrap().is_empty(), "a device that is not signed in");
    });
}

/// A session is in the account's device list before the sign in is recorded:
/// what ends the account's sessions while the rest of it runs ends it too.
#[test]
fn a_sign_in_is_listed_before_it_is_finished() {
    run_test(async {
        let app = app();
        let account = Account::new("b352_listed").await;
        // Recording the sign in writes the account's row, so holding that row
        // stops it there.
        let mut hold = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR NO KEY UPDATE")
            .bind(account.id)
            .execute(&mut *hold)
            .await
            .unwrap();
        let mut browser = Browser::new(app);
        let sign_in = async {
            let answer = browser.sign_in(&account.name, PASSWORD, "").await;
            (browser, answer)
        };
        let end = async {
            let mut ended = 0;
            for _ in 0..200 {
                ended = trovato_kernel::services::session_registry::end_user_sessions(
                    &app.state,
                    account.id,
                    None,
                    None,
                    "second_factor_on",
                )
                .await;
                if ended > 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            hold.commit().await.unwrap();
            ended
        };
        let ((browser, _), ended) = tokio::join!(sign_in, end);
        assert_eq!(ended, 1, "not listed while the sign in still ran");
        browser.is_nobody().await;
    });
}

/// Starting another sign in moves the session of whoever is signed in to a new
/// id: it is still listed under it, and the id from before is worth nothing.
#[test]
fn a_moved_session_can_still_be_ended() {
    run_test(async {
        let app = app();
        let owner = Account::new("b352_moved").await;
        let other = Account::new("b352_mover").await;
        other.enrol().await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&owner.name, PASSWORD, "")
            .await
            .goes_to("/");
        let copy = browser.clone();
        browser
            .sign_in(&other.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        copy.is_nobody().await;
        trovato_kernel::services::session_registry::end_user_sessions(
            &app.state,
            owner.id,
            None,
            None,
            "second_factor_on",
        )
        .await;
        // Not one more request: this one changes something.
        let page = browser.get("/user/sessions").await;
        assert_ne!(page.status, StatusCode::OK, "{}", page.html);
    });
}

/// Codes tried from many addresses share the account's password limit.
#[test]
fn guesses_from_many_addresses_share_one_limit() {
    run_test(async {
        let account = Account::new("b352_limit").await;
        let factor = account.enrol().await;
        for n in 1..=5 {
            let mut browser = Browser::stopped(app(), &account).await;
            let refused = browser.type_code(&factor.wrong()).await;
            assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{n}");
        }
        let mut browser = Browser::stopped(app(), &account).await;
        let limited = browser.type_code(&factor.code(0)).await;
        assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
        browser.is_nobody().await;
        // The wait costs the visitor nothing else.
        account.forget_attempts().await;
        browser.type_code(&factor.code(0)).await.goes_to("/");
    });
}

// ---------------------------------------------------------------------------
// What a waiting sign in is worth
// ---------------------------------------------------------------------------

/// Five minutes, on one site, until another sign in starts or it is signed
/// out.
#[test]
fn a_waiting_sign_in_ends() {
    run_test(async {
        let account = Account::new("b352_ends").await;
        let factor = account.enrol().await;

        // It is five minutes old.
        let mut browser = Browser::stopped(app(), &account).await;
        let form = browser.code_form().await;
        let store = sessions().await;
        let mut record = store
            .load(&browser.session_id().unwrap())
            .await
            .unwrap()
            .unwrap();
        let started = record.data[PENDING]["started"].as_i64().unwrap();
        record.data.get_mut(PENDING).unwrap()["started"] = json!(started - 301);
        store.save(&record).await.unwrap();
        let late = browser
            .post(VERIFY, format!("{form}&code={}", factor.code(0)))
            .await;
        assert_ne!(late.status, StatusCode::SEE_OTHER);
        assert!(
            common::form_in(&late.html, LOGIN_FORM).is_some(),
            "{}",
            late.html
        );
        browser.starts_over().await;

        // Another sign in starts in the same browser, right or not.
        let nobody = common::username("b352_nobody");
        let mut browser = Browser::stopped(app(), &account).await;
        browser.sign_in(&nobody, "not-the-password-0", "").await;
        browser.starts_over().await;
        let mut browser = Browser::stopped(app(), &account).await;
        let body = json!({"username": nobody, "password": "not-the-password-0"});
        browser.post_json(JSON_LOGIN, body).await;
        browser.starts_over().await;
        let mut browser = Browser::stopped(app(), &account).await;
        browser
            .post_json("/user/webauthn/login/start", json!({"username": nobody}))
            .await;
        browser.starts_over().await;

        // An account without a factor signs in: the marker goes with it.
        let plain = Account::new("b352_plain").await;
        let mut browser = Browser::stopped(app(), &account).await;
        browser
            .sign_in(&plain.name, PASSWORD, "")
            .await
            .goes_to("/");
        assert!(browser.signed_in().await);
        assert!(!browser.waits().await);

        // Signed out.
        let mut browser = Browser::new(app());
        browser
            .sign_in(&plain.name, PASSWORD, "")
            .await
            .goes_to("/");
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        let page = browser.get("/user/profile").await;
        let token = common::input_value_in(&page.html, "_token").unwrap();
        browser
            .post("/user/logout", format!("_token={token}"))
            .await
            .goes_to(LOGIN);
        browser.starts_over().await;
        assert!(account.methods().await.is_empty());
    });
}

/// Between the password and the code the account may change. Whatever would
/// have refused the password refuses the code.
#[test]
fn every_check_is_made_again_at_the_code() {
    run_test(async {
        type Change = (&'static str, &'static str);
        const CHANGES: &[Change] = &[
            ("blocked", "UPDATE users SET status = 0 WHERE id = $1"),
            (
                "password changed",
                "UPDATE users SET pass = pass || 'x' WHERE id = $1",
            ),
            ("factor removed", "DELETE FROM user_totp WHERE user_id = $1"),
            ("deleted", "DELETE FROM users WHERE id = $1"),
        ];
        for (what, sql) in CHANGES {
            let account = Account::new("b352_between").await;
            let factor = account.enrol().await;
            let mut browser = Browser::stopped(app(), &account).await;
            let form = browser.code_form().await;
            account.sql(sql).await;
            let answer = browser
                .post(VERIFY, format!("{form}&code={}", factor.code(0)))
                .await;
            assert_eq!(answer.status, StatusCode::OK, "{what}: {}", answer.html);
            assert!(
                common::form_in(&answer.html, LOGIN_FORM).is_some(),
                "{what}: {}",
                answer.html
            );
            browser.starts_over().await;
            assert!(account.methods().await.is_empty(), "{what}");
        }

        // The factor was replaced: neither the old app nor the new one ends a
        // sign in that started before.
        let account = Account::new("b352_replaced").await;
        let old = account.enrol().await;
        for take_new in [false, true] {
            account.forget_attempts().await;
            let mut browser = Browser::stopped(app(), &account).await;
            let form = browser.code_form().await;
            account
                .sql("DELETE FROM user_totp WHERE user_id = $1")
                .await;
            let new = account.enrol().await;
            let code = if take_new { new.code(0) } else { old.code(0) };
            browser.post(VERIFY, format!("{form}&code={code}")).await;
            browser.starts_over().await;
        }

        // An access rule starts to refuse the name, or the address.
        for by_name in [true, false] {
            let account = Account::new("b352_rule").await;
            let factor = account.enrol().await;
            let mut browser = Browser::stopped(app(), &account).await;
            let form = browser.code_form().await;
            let (kind, pattern) = if by_name {
                (RuleType::Username, &account.name)
            } else {
                (RuleType::Host, &browser.ip)
            };
            let db = app().db.clone();
            let rule = access_rule::create(&db, kind, pattern, RuleStatus::Deny)
                .await
                .unwrap();
            let pool = db.clone();
            defer_cleanup(move || async move {
                let _ = access_rule::delete(&pool, rule).await;
            });
            let answer = browser
                .post(VERIFY, format!("{form}&code={}", factor.code(0)))
                .await;
            assert!(answer.html.contains("not allowed"), "{}", answer.html);
            access_rule::delete(&db, rule).await.unwrap();
            browser.starts_over().await;
            assert_eq!(account.events(FAILED).await[0]["reason"], "access_rule");
        }

        // The account is locked for this address, by its mail or by its name.
        for by_mail in [true, false] {
            let account = Account::new("b352_locked").await;
            let factor = account.enrol().await;
            let mut browser = Browser::new(app());
            browser
                .sign_in(&account.mail, PASSWORD, "")
                .await
                .goes_to(VERIFY);
            let form = browser.code_form().await;
            let typed = if by_mail {
                &account.mail
            } else {
                &account.name
            };
            for _ in 0..5 {
                app()
                    .state
                    .lockout()
                    .record_failed_attempt(typed, &browser.ip)
                    .await
                    .unwrap();
            }
            let answer = browser
                .post(VERIFY, format!("{form}&code={}", factor.code(0)))
                .await;
            assert!(answer.html.contains("locked"), "{}", answer.html);
            browser.starts_over().await;
        }
    });
}

/// A waiting sign in belongs to the site it was started on.
#[test]
fn a_waiting_sign_in_stays_on_its_site() {
    run_test(async {
        let app = common::own_site::host_app();
        let here = common::own_site::own_site("b352a").await;
        let there = common::own_site::own_site("b352b").await;
        let account = Account::on(app, "b352_site", false).await;
        app.put_account_on_tenant(account.id, here.tenant).await;
        let factor = here.within(account.enrol()).await;
        let mut browser = Browser::new(app);
        browser.host = Some(here.host.clone());
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        let form = browser.code_form().await;

        let mut astray = browser.clone();
        astray.host = Some(there.host.clone());
        astray.get(VERIFY).await.goes_to(LOGIN);
        let answer = astray
            .post(VERIFY, format!("{form}&code={}", factor.code(0)))
            .await;
        assert_ne!(answer.status, StatusCode::SEE_OTHER);
        assert!(!astray.signed_in().await);
        assert!(account.methods().await.is_empty());

        let mut again = Browser::new(app);
        again.host = Some(here.host.clone());
        again
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        again.type_code(&factor.code(0)).await.goes_to("/");
        assert!(again.signed_in().await);
    });
}

// ---------------------------------------------------------------------------
// The other ways to sign in
// ---------------------------------------------------------------------------

/// The JSON login takes the code with the password. Without one it says what
/// is missing, which costs nothing.
#[test]
fn the_json_login_takes_a_code() {
    run_test(async {
        let account = Account::new("b352_json").await;
        let factor = account.enrol().await;
        let mut browser = Browser::new(app());
        let login = |code: Option<&str>| {
            let mut body = json!({"username": account.name, "password": PASSWORD});
            if let Some(code) = code {
                body["code"] = json!(code);
            }
            body
        };
        for missing in [None, Some(""), Some("  ")] {
            let answer = browser.post_json(JSON_LOGIN, login(missing)).await;
            assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
            assert_eq!(answer.json()["code"], "second_factor_required");
            assert!(!browser.waits().await, "no page follows a JSON login");
            browser.is_nobody().await;
        }
        assert!(account.events(FAILED).await.is_empty());

        let answer = browser
            .post_json(JSON_LOGIN, login(Some(&factor.wrong())))
            .await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        assert_ne!(answer.json()["code"], "second_factor_required");
        browser.is_nobody().await;
        assert_eq!(account.events(FAILED).await[0]["reason"], "second_factor");
        assert!(!account.login_recorded().await);

        // A right code says nothing about a wrong password.
        let mut body = login(Some(&factor.code(0)));
        body["password"] = json!("not-the-password-0");
        let answer = browser.post_json(JSON_LOGIN, body).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

        let code = factor.code(0);
        let answer = browser.post_json(JSON_LOGIN, login(Some(&code))).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert_eq!(answer.json()["success"], true);
        assert!(browser.signed_in().await);
        assert_eq!(account.methods().await, ["password+totp"]);

        // Spent: not a second time, from anywhere.
        let mut other = Browser::new(app());
        let answer = other.post_json(JSON_LOGIN, login(Some(&code))).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

        // Its wrong codes reach the same lockout.
        let mut guesser = Browser::new(app());
        for _ in 0..5 {
            account.forget_attempts().await;
            guesser
                .post_json(JSON_LOGIN, login(Some(&factor.wrong())))
                .await;
        }
        account.forget_attempts().await;
        account.unspend().await;
        let answer = guesser
            .post_json(JSON_LOGIN, login(Some(&factor.code(0))))
            .await;
        assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
        guesser.is_nobody().await;
    });
}

/// An expired password is still changed first, once the code was right.
#[test]
fn an_expired_password_is_changed_after_the_code() {
    // The password policy, under the name `password_policy_test` takes.
    static POLICY: SiteLock = SiteLock::new("user_registration");
    run_test(async {
        POLICY.hold().await;
        use trovato_kernel::models::password_policy::{POLICY_KEY, PasswordPolicyInput};
        let app = app();
        let saved = SiteConfig::get(&app.db, POLICY_KEY).await.unwrap();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            match saved {
                Some(value) => SiteConfig::set(&db, POLICY_KEY, value).await.unwrap(),
                None => {
                    SiteConfig::delete(&db, POLICY_KEY).await.unwrap();
                }
            }
        });
        trovato_kernel::models::PasswordPolicy::save(
            &app.db,
            PasswordPolicyInput {
                min_length: 12,
                require_lowercase: false,
                require_uppercase: false,
                require_digit: false,
                require_symbol: false,
                max_age_days: 30,
            },
        )
        .await
        .unwrap();
        let account = Account::new("b352_expired").await;
        let factor = account.enrol().await;
        account
            .sql("UPDATE users SET pass_changed = NOW() - INTERVAL '100 days' WHERE id = $1")
            .await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "&destination=%2Fwelcome")
            .await
            .goes_to(VERIFY);
        browser.is_nobody().await;
        browser
            .type_code(&factor.code(0))
            .await
            .goes_to("/user/profile");
        let page = browser.get("/user/profile").await;
        assert!(
            page.html.contains("Your password has expired"),
            "{}",
            page.html
        );
        browser.get("/").await.goes_to("/user/profile");
    });
}

/// Recovering the account sets the password and stops at the code. Without a
/// factor it signs in as it always did.
#[test]
fn account_recovery_stops_at_the_code() {
    // Under the name `recovery_flow_test` takes for the recovery settings.
    static RECOVERY: SiteLock = SiteLock::new("account_recovery");
    run_test(async {
        RECOVERY.hold().await;
        // Also in a browser that is signed in to the account already.
        for (enrolled, already) in [(true, false), (false, false), (true, true), (false, true)] {
            let app = app();
            let account = Account::new("b352_recover").await;
            let factor = if enrolled {
                Some(account.enrol().await)
            } else {
                None
            };
            let codes =
                trovato_kernel::services::recovery_builtins::RecoveryCodesProvider::generate(
                    &app.db, account.id,
                )
                .await
                .unwrap();
            let ip = common::test_ip_for(&account.name);
            let mut flow = common::RecoveryVisit::open(app, &ip).await;
            if already {
                let mut browser = Browser::new(app);
                browser.ip = ip.clone();
                browser.cookies = flow.cookies.clone();
                let answer = browser.sign_in(&account.name, PASSWORD, "").await;
                if let Some(factor) = &factor {
                    answer.goes_to(VERIFY);
                    browser.type_code(&factor.code(0)).await.goes_to("/");
                    account.unspend().await;
                }
                assert!(browser.signed_in().await);
                flow.cookies = browser.cookies;
                account
                    .sql("UPDATE users SET login = NULL WHERE id = $1")
                    .await;
            }
            let before = account.methods().await;
            let mut reset = Value::Null;
            for (step, body) in [
                ("start", json!({"identifier": account.name})),
                (
                    "choose",
                    json!({"method_id": "trovato_recovery_codes:code"}),
                ),
                ("verify", json!({"response": codes[0]})),
                ("reset", json!({"new_password": "a-brand-new-password-1"})),
            ] {
                let answer = flow
                    .post(app, &format!("/user/recover/{step}"), body.to_string())
                    .await;
                assert_eq!(answer.status(), StatusCode::OK, "{step}");
                let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20)
                    .await
                    .unwrap();
                reset = serde_json::from_slice(&bytes).unwrap();
            }
            let mut browser = Browser::new(app);
            browser.ip = ip;
            browser.cookies = flow.cookies.clone();
            assert_eq!(reset["success"], true, "{reset}");
            let Some(factor) = factor else {
                assert!(reset.get("location").is_none(), "{reset}");
                for _ in 0..2 {
                    let page = browser.get("/user/profile").await;
                    assert_eq!(page.status, StatusCode::OK, "{already}");
                }
                continue;
            };
            assert_eq!(reset["location"], VERIFY, "{reset}");
            browser.is_nobody().await;
            assert!(!account.login_recorded().await);
            assert_eq!(account.methods().await, before);
            browser.type_code(&factor.code(0)).await.goes_to("/");
            assert!(browser.signed_in().await);
            let methods = account.methods().await;
            assert_eq!(methods.len(), before.len() + 1);
            assert!(
                methods.contains(&"recovery+totp".to_string()),
                "{methods:?}"
            );
        }
    });
}

/// A provider on this machine whose answer the test chooses.
struct Provider {
    key: String,
    /// What names this provider beside a subject.
    issuer: String,
    claims: Arc<Mutex<Value>>,
}

impl Provider {
    async fn start(trusted: bool) -> Self {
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
    async fn sign_in(&self, browser: &mut Browser, subject: &str, mail: &str) -> Answer {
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

    async fn links(&self, account: &Account) -> i64 {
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

/// Signing in with a provider stops at the code too. The provider is linked
/// to the account only once the code was right, and once linked the next sign
/// in still asks.
#[test]
fn external_sign_in_stops_at_the_code() {
    run_test(async {
        let provider = Provider::start(true).await;
        let account = Account::new("b352_ext").await;
        let factor = account.enrol().await;

        let mut browser = Browser::new(app());
        let answer = provider
            .sign_in(&mut browser, "subject-1", &account.mail)
            .await;
        answer.goes_to(VERIFY);
        browser.is_nobody().await;
        assert_eq!(provider.links(&account).await, 0, "linked without a code");
        assert!(!account.login_recorded().await);
        let refused = browser.type_code(&factor.wrong()).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(account.events(FAILED).await[0]["method"], "external");
        assert_eq!(provider.links(&account).await, 0);
        browser.type_code(&factor.code(0)).await.goes_to("/welcome");
        assert!(browser.signed_in().await);
        assert_eq!(provider.links(&account).await, 1);
        assert_eq!(account.methods().await, ["external+totp"]);

        // Linked now.
        let mut again = Browser::new(app());
        provider
            .sign_in(&mut again, "subject-1", &account.mail)
            .await
            .goes_to(VERIFY);
        again.is_nobody().await;
        again
            .type_code(&factor.recovery[0])
            .await
            .goes_to("/welcome");
        assert_eq!(
            account.methods().await,
            ["external+totp", "external+recovery_code"]
        );

        // Starting an external sign in ends one that waits.
        let mut waiting = Browser::stopped(app(), &account).await;
        waiting
            .get(&format!("/user/external/{}/start", provider.key))
            .await;
        waiting.starts_over().await;

        // An account without a factor: linked and signed in at once.
        let plain = Account::new("b352_extplain").await;
        let mut browser = Browser::new(app());
        provider
            .sign_in(&mut browser, "subject-2", &plain.mail)
            .await
            .goes_to("/welcome");
        assert!(browser.signed_in().await);
        assert_eq!(provider.links(&plain).await, 1);
        assert_eq!(plain.methods().await, ["external"]);
    });
}

/// A provider whose addresses are not trusted asks for the local account
/// first: its password, and then its code, before the two are linked.
#[test]
fn linking_a_provider_by_a_local_sign_in_waits_for_the_code() {
    run_test(async {
        let provider = Provider::start(false).await;
        let account = Account::new("b352_extlocal").await;
        let factor = account.enrol().await;
        let mut browser = Browser::new(app());
        provider
            .sign_in(&mut browser, "subject-3", &account.mail)
            .await
            .goes_to(LOGIN);
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(VERIFY);
        assert_eq!(provider.links(&account).await, 0);
        browser.type_code(&factor.code(0)).await.goes_to("/welcome");
        assert_eq!(provider.links(&account).await, 1);
        assert_eq!(account.methods().await, ["password+totp"]);
    });
}

/// Register a passkey for the account signed in at `browser`.
async fn register_passkey(browser: &mut Browser) -> WebauthnAuthenticator<SoftPasskey> {
    let page = browser.get("/user/passkeys").await.html;
    let marker = r#"name="csrf-token" content=""#;
    let from = page.find(marker).unwrap() + marker.len();
    let token = page[from..].split('"').next().unwrap().to_string();
    let send = |path: &str, token: &str, body: Value| {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-csrf-token", token)
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let started = browser
        .send(send("/user/webauthn/register/start", &token, json!({})))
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
    let done = browser
        .send(send(
            "/user/webauthn/register/finish",
            started["csrf_token"].as_str().unwrap(),
            json!({"credential": credential}),
        ))
        .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.html);
    passkey
}

fn relying_party(app: &TestApp) -> url::Url {
    app.state
        .webauthn()
        .expect("passkeys are configured")
        .get_allowed_origins()
        .first()
        .unwrap()
        .clone()
}

/// A passkey is a second factor: it asks for no code.
#[test]
fn a_passkey_asks_for_no_code() {
    run_test(async {
        let account = Account::new("b352_passkey").await;
        let mut owner = Browser::new(app());
        owner
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        let mut passkey = register_passkey(&mut owner).await;
        account.enrol().await;

        let mut browser = Browser::stopped(app(), &account).await;
        let challenge = browser
            .post_json(
                "/user/webauthn/login/start",
                json!({"username": account.name}),
            )
            .await;
        assert_eq!(challenge.status, StatusCode::OK, "{}", challenge.html);
        let assertion = passkey
            .do_authentication(
                relying_party(app()),
                serde_json::from_value(challenge.json()).unwrap(),
            )
            .unwrap();
        let done = browser
            .post_json(
                "/user/webauthn/login/finish",
                json!({"credential": assertion}),
            )
            .await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        assert!(browser.signed_in().await);
        assert!(!browser.waits().await);
        assert_eq!(account.methods().await, ["password", "passkey"]);
    });
}

// ---------------------------------------------------------------------------
// The server's key
// ---------------------------------------------------------------------------

/// An account without a factor signs in as before, on a server with a key and
/// on one without.
#[test]
fn an_account_without_a_factor_signs_in_as_before() {
    run_test(async {
        for app in [app(), shared_app().await] {
            let account = Account::on(app, "b352_none", false).await;
            let mut browser = Browser::new(app);
            browser
                .sign_in(&account.name, PASSWORD, "&destination=%2Fwelcome")
                .await
                .goes_to("/welcome");
            assert!(browser.signed_in().await);
            assert!(account.login_recorded().await);
            let mut json_client = Browser::new(app);
            // A code nobody asked for is not looked at.
            for body in [
                json!({"username": account.name, "password": PASSWORD}),
                json!({"username": account.name, "password": PASSWORD, "code": "000000"}),
            ] {
                let answer = json_client.post_json(JSON_LOGIN, body).await;
                assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            }
            assert_eq!(account.methods().await, ["password"; 3]);

            // A setup that was never confirmed is no factor.
            second_factor::start(&app.db, &SecretBox::new(KEY), account.id, "x", "x")
                .await
                .unwrap();
            let mut browser = Browser::new(app);
            browser
                .sign_in(&account.name, PASSWORD, "")
                .await
                .goes_to("/");
        }
    });
}

/// A server that cannot check a code lets the account in by no password, says
/// whom to ask, and says why in the log.
#[test]
fn without_a_usable_key_an_enrolled_account_is_refused() {
    run_test(async {
        for (app, key) in [(shared_app().await, KEY), (app(), [8; 32])] {
            let account = Account::on(app, "b352_nokey", false).await;
            let factor = account.enrol_under(key).await;
            let mut browser = Browser::new(app);
            let refused = browser.sign_in(&account.name, PASSWORD, "").await;
            assert_eq!(refused.status, StatusCode::OK);
            assert!(
                refused
                    .html
                    .contains("Contact the site&#x27;s administrator")
                    || refused.html.contains("Contact the site's administrator")
                    || refused
                        .html
                        .contains("Contact the site&#39;s administrator"),
                "{}",
                refused.html
            );
            browser.starts_over().await;
            for code in [None, Some(factor.code(0)), Some(factor.recovery[0].clone())] {
                let mut body = json!({"username": account.name, "password": PASSWORD});
                if let Some(code) = code {
                    body["code"] = json!(code);
                }
                let answer = browser.post_json(JSON_LOGIN, body).await;
                assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.html);
                assert!(answer.html.contains("administrator"), "{}", answer.html);
                browser.is_nobody().await;
            }
            assert!(account.methods().await.is_empty());
            let failed = account.events(FAILED).await;
            assert_eq!(failed[0]["reason"], "second_factor_unavailable");
            // The lockout is for guesses, and nobody guessed.
            let locked = app
                .state
                .lockout()
                .is_locked(&account.name, &browser.ip)
                .await
                .unwrap();
            assert!(!locked);
        }

        // The key goes between the password and the code.
        let account = Account::new("b352_keygone").await;
        let factor = account.enrol().await;
        let mut browser = Browser::stopped(app(), &account).await;
        let form = browser.code_form().await;
        browser.app = shared_app().await;
        let answer = browser
            .post(VERIFY, format!("{form}&code={}", factor.code(0)))
            .await;
        assert!(answer.html.contains("administrator"), "{}", answer.html);
        browser.is_nobody().await;
        assert!(account.methods().await.is_empty());
    });
}

// ---------------------------------------------------------------------------
// Taking a factor off
// ---------------------------------------------------------------------------

/// The content audit log, on: its rows are what `audited` counts.
async fn audit_log_on(app: &TestApp) {
    common::ensure_plugin_tables(app, "trovato_audit_log");
    app.ensure_plugin_enabled("trovato_audit_log").await;
}

/// The rows a reset of `account` wrote in the content audit log, by whom.
async fn audited(account: &Account) -> Vec<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT user_id FROM audit_log WHERE entity_type = 'user' AND entity_id = $1 \
         AND action = 'reset_second_factor'",
    )
    .bind(account.id.to_string())
    .fetch_all(&account.app.db)
    .await
    .unwrap()
}

async fn passkeys(account: &Account) -> usize {
    WebauthnCredential::list_for_user(&account.app.db, account.id)
        .await
        .unwrap()
        .len()
}

/// The administrator's button takes the factor off, ends every session and
/// every waiting sign in, and leaves the passkeys unless told otherwise.
#[test]
fn an_administrator_resets_a_factor() {
    run_test(async {
        audit_log_on(app()).await;
        let admin = Account::on(app(), "b352_admin", true).await;
        let mut boss = Browser::new(app());
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let account = Account::new("b352_reset").await;
        let edit = format!("/admin/people/{}/edit", account.id);
        let reset = format!("/admin/people/{}/second-factor/reset", account.id);
        let page = boss.get(&edit).await;
        assert!(!page.html.contains(RESET_FORM), "nothing to reset");

        let mut owner = Browser::new(app());
        owner
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        register_passkey(&mut owner).await;
        account.enrol().await;
        assert!(owner.signed_in().await);
        let mut waiting = Browser::stopped(app(), &account).await;
        let form = waiting.code_form().await;

        // Without the form's token, nothing.
        let forged = boss.post(&reset, String::new()).await;
        assert!(forged.status.is_client_error(), "{}", forged.status);
        assert!(account.has_factor().await);

        let page = boss.get(&edit).await.html;
        assert!(page.contains("Reset second factor"), "{page}");
        let fields = common::form_fields(&page, RESET_FORM);
        boss.post(&reset, fields).await.goes_to(&edit);
        assert!(!account.has_factor().await);
        assert_eq!(passkeys(&account).await, 1, "a passkey went unasked");
        assert!(!owner.signed_in().await, "a session outlived the reset");
        waiting.post(VERIFY, format!("{form}&code=123456")).await;
        waiting.starts_over().await;
        let removed = account.events("totp.removed").await;
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0]["via"], "admin");
        let actor: Option<Uuid> = sqlx::query_scalar(
            "SELECT actor_id FROM security_audit_log WHERE user_id = $1 AND kind = 'totp.removed'",
        )
        .bind(account.id)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(actor, Some(admin.id));
        assert_eq!(audited(&account).await, [Some(admin.id)]);
        assert!(boss.get(&edit).await.html.contains(&account.name));

        // The password alone signs in again.
        let mut back = Browser::new(app());
        back.sign_in(&account.name, PASSWORD, "").await.goes_to("/");

        // And with the passkeys, when asked.
        account.enrol().await;
        let page = boss.get(&edit).await.html;
        let fields = common::form_fields(&page, RESET_FORM);
        boss.post(&reset, format!("{fields}&remove_passkeys=1"))
            .await
            .goes_to(&edit);
        assert!(!account.has_factor().await);
        assert_eq!(passkeys(&account).await, 0);
        assert_eq!(account.events("passkey.revoked").await.len(), 1);

        // With passkeys alone the button says what it does, and does it.
        let mut back = Browser::new(app());
        back.sign_in(&account.name, PASSWORD, "").await.goes_to("/");
        register_passkey(&mut back).await;
        let page = boss.get(&edit).await.html;
        assert!(!page.contains("Reset second factor"), "{page}");
        assert!(page.contains("Remove passkeys"), "{page}");
        let form = common::form_in(&page, RESET_FORM).unwrap();
        let asked = common::input_value_in(form, "remove_passkeys").unwrap();
        let fields = common::form_fields(&page, RESET_FORM);
        boss.post(&reset, format!("{fields}&remove_passkeys={asked}"))
            .await
            .goes_to(&edit);
        assert_eq!(passkeys(&account).await, 0);
    });
}

/// Who may not reset: somebody without the permission, an administrator their
/// own (an open session is no proof, and `/user/two-factor` asks for one), and
/// whoever holds a token rather than sits at a browser.
#[test]
fn a_reset_is_refused_to_everybody_else() {
    run_test(async {
        let app = app();
        let account = Account::new("b352_keep").await;
        account.enrol().await;
        let reset = |id: Uuid| format!("/admin/people/{id}/second-factor/reset");

        let mut plain = Browser::new(app);
        let other = Account::new("b352_other").await;
        plain.sign_in(&other.name, PASSWORD, "").await.goes_to("/");
        let page = plain.get("/user/profile").await.html;
        let token = common::input_value_in(&page, "_token").unwrap();
        for browser in [&mut plain, &mut Browser::new(app)] {
            let answer = browser
                .post(&reset(account.id), format!("_token={token}"))
                .await;
            assert_ne!(answer.status, StatusCode::OK);
            assert!(account.has_factor().await);
        }

        let admin = Account::on(app, "b352_self", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        admin.enrol().await;
        let own = boss.get(&format!("/admin/people/{}/edit", admin.id)).await;
        assert_eq!(own.status, StatusCode::OK);
        assert!(!own.html.contains(RESET_FORM), "{}", own.html);
        let page = boss
            .get(&format!("/admin/people/{}/edit", account.id))
            .await
            .html;
        let fields = common::form_fields(&page, RESET_FORM);
        boss.post(&reset(admin.id), fields).await;
        assert!(admin.has_factor().await, "an open session was enough");

        let token = common::tool_token(app, admin.id).await;
        let (status, body) = common::call_tool(
            app,
            &token,
            "user_second_factor_reset",
            json!({"id": account.id}),
        )
        .await;
        assert!(status.is_client_error(), "{status} {body}");
        assert!(account.has_factor().await, "a token took a factor off");
        let mut listed = Browser::new(app);
        listed.cookies = boss.cookies.clone();
        let answer = listed
            .post_json(
                "/api/v1/tools/user_second_factor_reset",
                json!({"id": account.id}),
            )
            .await;
        assert!(answer.status.is_client_error(), "{}", answer.html);
        assert!(account.has_factor().await);
    });
}

/// A site's administrator resets the site's own people and nobody else.
#[test]
fn a_sites_administrator_reaches_only_the_sites_accounts() {
    run_test(async {
        let app = common::own_site::host_app();
        let here = common::own_site::own_site("b352c").await;
        let there = common::own_site::own_site("b352d").await;
        let mine = Account::on(app, "b352_mine", false).await;
        let theirs = Account::on(app, "b352_theirs", false).await;
        let network = Account::on(app, "b352_net", false).await;
        for (account, site) in [
            (&mine, Some(&here)),
            (&theirs, Some(&there)),
            (&network, None),
        ] {
            match site {
                Some(site) => {
                    app.put_account_on_tenant(account.id, site.tenant).await;
                    site.within(account.enrol()).await;
                }
                None => {
                    account.enrol().await;
                }
            }
        }
        let owner: Uuid =
            sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
                .bind(here.tenant)
                .fetch_one(&app.db)
                .await
                .unwrap();
        User::update_password(&app.db, owner, PASSWORD)
            .await
            .unwrap();
        let mut boss = Browser::new(app);
        boss.host = Some(here.host.clone());
        boss.sign_in("owner", PASSWORD, "").await.goes_to("/");
        let edit = format!("/admin/people/{}/edit", mine.id);
        for foreign in [&theirs, &network] {
            let page = boss.get(&edit).await.html;
            let fields = common::form_fields(&page, RESET_FORM);
            let path = format!("/admin/people/{}/second-factor/reset", foreign.id);
            let answer = boss.post(&path, fields).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.html);
            assert!(foreign.has_factor().await);
        }
        let page = boss.get(&edit).await.html;
        let fields = common::form_fields(&page, RESET_FORM);
        boss.post(
            &format!("/admin/people/{}/second-factor/reset", mine.id),
            fields,
        )
        .await
        .goes_to(&edit);
        assert!(!mine.has_factor().await);
    });
}

/// `trovato user reset-second-factor`: the way back in when nobody can sign
/// in to press the button.
#[test]
fn the_command_line_resets_a_factor() {
    run_test(async {
        audit_log_on(app()).await;
        let account = Account::new("b352_cli").await;
        let mut owner = Browser::new(app());
        owner
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        register_passkey(&mut owner).await;
        assert!(owner.signed_in().await);
        account.enrol().await;

        let (code, out) = cli(&["user", "reset-second-factor", &account.name]).await;
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains(&account.name), "{out}");
        assert!(!account.has_factor().await);
        assert_eq!(passkeys(&account).await, 1);
        assert!(!owner.signed_in().await);
        assert_eq!(account.events("totp.removed").await[0]["via"], "cli");
        assert_eq!(audited(&account).await, [None]);

        let (code, out) = cli(&["user", "reset-second-factor", &account.name]).await;
        assert_eq!(code, Some(0), "{out}");
        assert!(out.contains("no second factor"), "{out}");
        assert_eq!(account.events("totp.removed").await.len(), 1);
        let (code, out) = cli(&["user", "reset-second-factor", &account.name, "--passkeys"]).await;
        assert_eq!(code, Some(0), "{out}");
        assert_eq!(passkeys(&account).await, 0);
        let nobody = common::username("b352_nobody");
        let (code, out) = cli(&["user", "reset-second-factor", &nobody]).await;
        assert_ne!(code, Some(0), "{out}");
    });
}

/// Run the real binary, with no `ENCRYPTION_KEY`: a server that lost its key
/// is when this is needed.
async fn cli(args: &[&str]) -> (Option<i32>, String) {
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

// ---------------------------------------------------------------------------
// What must be true of the source, and of what is kept
// ---------------------------------------------------------------------------

/// One place signs a session in. The only other writer of the session's user
/// is the API token layer, whose session is never saved.
#[test]
fn one_place_makes_a_session() {
    fn walk(dir: &std::path::Path, found: &mut Vec<String>, root: &std::path::Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found, root);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                let source: String = source.split_whitespace().collect();
                // Whatever the session is called, by the constant with or
                // without its path, or by its value.
                let by_constant = source.split(".insert").skip(1).any(|call| {
                    let call = call.strip_prefix("_value").unwrap_or(call);
                    let key = call.split(',').next().unwrap_or_default();
                    key.starts_with('(') && key.ends_with("SESSION_USER_ID")
                });
                if by_constant
                    || source.contains("session.insert(\"user_id\"")
                    || source.contains("session.insert_value(\"user_id\"")
                {
                    found.push(path.strip_prefix(root).unwrap().display().to_string());
                }
            }
        }
    }
    let root = common::project_root().join("crates/kernel/src");
    let mut found = Vec::new();
    walk(&root, &mut found, &root);
    found.sort();
    assert_eq!(found, ["middleware/api_token.rs", "routes/sign_in.rs"]);
}

/// Everything logged by this test binary, at every level.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// After a wrong code, a right one and a recovery code, by the page and by
/// JSON, no secret, code or hash is in a log line, a table or an export; and
/// a server without its key says in the log why it refuses.
#[test]
fn no_code_is_left_anywhere() {
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("one subscriber per test binary");
    run_test(async move {
        let account = Account::new("b352_leak").await;
        let factor = account.enrol().await;
        let row = UserTotp::find(&app().db, account.id)
            .await
            .unwrap()
            .unwrap();
        let pass: String = sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app().db)
            .await
            .unwrap();
        let mut hidden = vec![
            hex::encode(&factor.secret),
            hex::encode(&row.secret),
            totp::manual_secret(&totp::build_totp(Some(factor.secret.clone()), "x", "x").unwrap()),
        ];
        for code in &factor.recovery {
            hidden.push(code.clone());
            hidden.push(code.replace('-', ""));
        }
        let mut browser = Browser::stopped(app(), &account).await;
        browser.type_code("WRONG-GUESS").await;
        hidden.push("WRONG-GUESS".into());
        browser.type_code(&factor.recovery[0]).await.goes_to("/");
        let mut other = Browser::new(app());
        let answer = other
            .post_json(
                JSON_LOGIN,
                json!({"username": account.name, "password": PASSWORD, "code": factor.recovery[1]}),
            )
            .await;
        assert_eq!(answer.status, StatusCode::OK);
        let mut places = Vec::new();
        let export = browser.get("/user/data-export.json").await;
        assert_eq!(export.status, StatusCode::OK);
        places.push(("the user export".to_string(), export.html));
        places.extend(rows_holding(&app().db, &hidden).await);

        let mut bare = Browser::new(shared_app().await);
        bare.sign_in(&account.name, PASSWORD, "").await;
        let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
        assert!(
            logged
                .lines()
                .any(|l| l.contains("ENCRYPTION_KEY") && l.contains(&account.id.to_string())),
            "the log does not say why"
        );
        assert!(!logged.contains(&pass), "the password hash is in the log");
        places.push(("the log".to_string(), logged));
        for (place, text) in places {
            for value in &hidden {
                assert!(!text.contains(value.as_str()), "{value} is in {place}");
            }
        }
    });
}

/// The rows of every table, but the factor's own two, whose text holds one of
/// `hidden`.
async fn rows_holding(db: &sqlx::PgPool, hidden: &[String]) -> Vec<(String, String)> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT quote_ident(tablename) FROM pg_tables
         WHERE schemaname = 'public'
           AND tablename NOT IN ('user_totp', 'user_recovery_codes')",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert!(tables.iter().any(|t| t == "security_audit_log"));
    let mut found = Vec::new();
    for table in tables {
        let sql = format!(
            "SELECT t::text FROM {table} t
             WHERE EXISTS (SELECT 1 FROM unnest($1::text[]) h WHERE strpos(t::text, h) > 0)"
        );
        let rows: Result<Vec<String>, _> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(hidden)
            .fetch_all(db)
            .await;
        match rows {
            Ok(rows) => found.extend(rows.into_iter().map(|row| (table.clone(), row))),
            // Another target's table, dropped since the list was read.
            Err(e) if e.as_database_error().and_then(|e| e.code()).as_deref() == Some("42P01") => {}
            Err(e) => panic!("{table}: {e}"),
        }
    }
    found
}
