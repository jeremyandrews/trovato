#![allow(clippy::unwrap_used, clippy::expect_used)]
//! How long the browser keeps the session cookie (B479p2).
//!
//! The `id` cookie ends when the browser closes: it goes out with no `Max-Age`
//! and no `Expires`, whether it came with the sign in form, a sign in or a
//! plugin's form. A member who ticked "Remember me" keeps one for 24 hours,
//! renewed on use. Nothing else about the cookie changes, the cookie that
//! signing out sends to remove it is left alone, and the server's own limit of
//! 24 hours without a request stays as it was.
//!
//! That a plugin page without a form sets no cookie is
//! `plugin_api_lazy_csrf_test`'s `a_page_with_no_form_creates_no_session_and_stays_publicly_cacheable`,
//! and that `/contact` submits under the cookie it set is `contact_form_test`'s
//! `a_visitor_with_no_account_sends_a_message_to_the_site_owner`.
//!
//! Requires Postgres + Redis and the `trovato_contact` `.wasm`.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, run_test, shared_app};
use trovato_kernel::redis_conn::BoundedRedis;
use trovato_kernel::session::CookieSecure;

const PASSWORD: &str = "cookie-lifetime-test-pw-1";
const CONTACT: &str = "trovato_contact";

/// 24 hours, the server's limit and a remembered browser's.
const DAY_SECS: i64 = 86400;

static PLAIN_HTTP_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// An app for a plain HTTP site (`COOKIE_SECURE=never`) with the contact form.
fn plain_http_app() -> &'static TestApp {
    /// `contact_form_test`'s lock on the plugin's status row, by its name.
    static CONTACT_STATUS: common::SiteLock = common::SiteLock::new("plugin:trovato_contact");
    PLAIN_HTTP_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(CONTACT_STATUS.hold_while(
                common::plugin_turns::in_plugin_status_turns_put_back(
                    &[CONTACT],
                    // On the heap: it is too large for this thread's 2 MiB stack.
                    Box::pin(build_plain_http_app()),
                ),
            ))
        })
        .join()
        .expect("plain HTTP app init thread panicked")
    })
}

async fn build_plain_http_app() -> TestApp {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, CONTACT, "1.0.0")
        .await
        .expect("install the contact plugin");
    pool.close().await;
    TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
        config.runtime.cookie_secure = CookieSecure::Never;
    })
    .await
}

/// A browser with an address of its own, so no rate limit is shared. Its
/// account and every session it was given are removed when the test ends.
struct Browser {
    app: &'static TestApp,
    /// The account it signs in with; empty for a visitor without one.
    name: String,
    ip: String,
    cookies: String,
    /// The key of every session it was given, in the order it got them.
    sessions: Arc<Mutex<Vec<String>>>,
}

/// Delete `keys` from the app's Redis.
async fn forget(app: &TestApp, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let mut redis = app.state.redis().bounded_connection().await.unwrap();
    let _: i64 = redis::cmd("DEL")
        .arg(keys)
        .query_async(&mut redis)
        .await
        .unwrap();
}

/// What a page answered: its status, its `Set-Cookie` values and its body.
struct Page {
    status: StatusCode,
    set_cookies: Vec<String>,
    html: String,
}

impl Page {
    async fn of(response: Response) -> Self {
        let set_cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 4_000_000).await.unwrap();
        Self {
            status,
            set_cookies,
            html: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// The one `Set-Cookie` this page sent, which is for `id`.
    fn id_cookie(&self) -> &str {
        assert_eq!(
            self.set_cookies.len(),
            1,
            "one cookie, status {}: {:?}",
            self.status,
            self.set_cookies
        );
        let cookie = self.set_cookies[0].as_str();
        assert!(cookie.starts_with("id="), "{cookie}");
        cookie
    }
}

impl Browser {
    /// A visitor with no account.
    fn anonymous(app: &'static TestApp) -> Self {
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let given = sessions.clone();
        common::defer_cleanup(move || async move {
            let keys = given.lock().unwrap().clone();
            forget(app, &keys).await;
        });
        Self {
            app,
            name: String::new(),
            ip: common::test_ip_for(&common::username("cookie-lifetime-ip")),
            cookies: String::new(),
            sessions,
        }
    }

    /// A browser whose person has an account.
    async fn new(app: &'static TestApp) -> Self {
        let name = common::username("cookie-lifetime");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.test"))
            .await;
        common::remove_account_on_exit(app, &name);
        let devices = format!("user_sessions:{}", common::user_id_of(app, &name).await);
        common::defer_cleanup(move || async move { forget(app, &[devices]).await });
        Self {
            name,
            ..Self::anonymous(app)
        }
    }

    /// Send `request`, and keep the cookie it answers with as a browser does.
    async fn send(&mut self, request: axum::http::request::Builder, body: String) -> Page {
        let request = request
            .header("x-forwarded-for", &self.ip)
            .body(Body::from(body))
            .unwrap();
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let kept = common::extract_cookies(&response);
        if !kept.is_empty() {
            self.cookies = kept;
            if !self.session_key().is_empty() {
                self.sessions.lock().unwrap().push(self.session_key());
            }
        }
        Page::of(response).await
    }

    async fn get(&mut self, path: &str) -> Page {
        self.send(Request::get(path), String::new()).await
    }

    async fn post(&mut self, path: &str, body: String) -> Page {
        let request =
            Request::post(path).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        self.send(request, body).await
    }

    /// Open the sign in form and send it, with `more` after its fields.
    /// Returns the form's page and the answer.
    async fn sign_in(&mut self, more: &str) -> (Page, Page) {
        let form = self.get("/user/login").await;
        assert_eq!(form.status, StatusCode::OK);
        let fields = common::form_fields(&form.html, "user_login");
        let name = self.name.clone();
        let answer = self
            .post(
                "/user/login",
                format!("{fields}&username={name}&password={PASSWORD}{more}"),
            )
            .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.html);
        (form, answer)
    }

    /// The session's key in Redis, which is the cookie's value.
    fn session_key(&self) -> String {
        self.cookies
            .strip_prefix("id=")
            .expect("a session cookie")
            .to_string()
    }

    /// How many seconds the store keeps this session.
    async fn store_lifetime(&self) -> i64 {
        let mut redis = self.app.state.redis().bounded_connection().await.unwrap();
        redis::cmd("TTL")
            .arg(self.session_key())
            .query_async(&mut redis)
            .await
            .unwrap()
    }
}

/// The value of the attribute `name` of a `Set-Cookie`: `Some("")` for one
/// without a value, `None` when it is not there.
fn attribute<'a>(cookie: &'a str, name: &str) -> Option<&'a str> {
    cookie.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        key.trim()
            .eq_ignore_ascii_case(name)
            .then_some(value.trim())
    })
}

/// The flags the lifetime must leave as they were.
fn assert_flags(cookie: &str, secure: bool) {
    assert!(attribute(cookie, "HttpOnly").is_some(), "{cookie}");
    assert_eq!(attribute(cookie, "SameSite"), Some("Strict"), "{cookie}");
    assert_eq!(attribute(cookie, "Path"), Some("/"), "{cookie}");
    assert_eq!(attribute(cookie, "Secure").is_some(), secure, "{cookie}");
}

/// A cookie that ends when the browser closes, with its flags.
fn assert_ends_with_the_browser(cookie: &str, secure: bool) {
    assert_eq!(attribute(cookie, "Max-Age"), None, "{cookie}");
    assert_eq!(attribute(cookie, "Expires"), None, "{cookie}");
    assert_flags(cookie, secure);
}

/// A cookie the browser keeps for 24 hours, with its flags.
fn assert_kept_a_day(cookie: &str) {
    assert_eq!(attribute(cookie, "Max-Age"), Some("86400"), "{cookie}");
    assert_flags(cookie, true);
}

#[test]
fn the_cookie_of_the_sign_in_form_and_of_a_sign_in_ends_with_the_browser() {
    run_test(async {
        for (app, secure) in [(shared_app().await, true), (plain_http_app(), false)] {
            let mut browser = Browser::new(app).await;
            let (form, signed_in) = browser.sign_in("").await;
            assert_ends_with_the_browser(form.id_cookie(), secure);
            assert_ends_with_the_browser(signed_in.id_cookie(), secure);

            // And on a later answer that renews it.
            let profile = browser.get("/user/profile").await;
            assert_eq!(profile.status, StatusCode::OK);
            assert_ends_with_the_browser(profile.id_cookie(), secure);
        }
    });
}

#[test]
fn the_cookie_of_a_plugins_form_ends_with_the_browser() {
    /// `contact_form_test` takes the form away from visitors in a turn of this.
    static GRANTS: common::SiteLock = common::SiteLock::new("contact_form_grants");
    run_test(async {
        GRANTS.hold_shared().await;
        let mut browser = Browser::anonymous(plain_http_app());
        let form = browser.get("/contact").await;
        assert_eq!(form.status, StatusCode::OK);
        assert_ends_with_the_browser(form.id_cookie(), false);
    });
}

#[test]
fn a_remembered_browser_keeps_its_cookie_for_a_day_renewed_on_use() {
    run_test(async {
        let mut browser = Browser::new(shared_app().await).await;
        let (form, signed_in) = browser.sign_in("&remember_me=1").await;
        // Nothing was ticked yet when the form was opened.
        assert_ends_with_the_browser(form.id_cookie(), true);
        assert_kept_a_day(signed_in.id_cookie());

        let profile = browser.get("/user/profile").await;
        assert_eq!(profile.status, StatusCode::OK);
        assert_kept_a_day(profile.id_cookie());

        // Signing in again without the box takes it back.
        browser.cookies.clear();
        let (_, signed_in) = browser.sign_in("").await;
        assert_ends_with_the_browser(signed_in.id_cookie(), true);
    });
}

/// Ticking the box is the member's consent to the longer cookie, so it starts
/// unticked and says what it does. That the words are translated is
/// `visitor_language_pages_test`'s `the_sign_in_forms_remember_me_is_italian`.
#[test]
fn the_remember_me_box_starts_unticked_and_says_what_it_does() {
    run_test(async {
        let page = Browser::anonymous(shared_app().await)
            .get("/user/login")
            .await;
        let form = common::form_in(&page.html, "user_login").expect("the sign in form");
        let at = form.find(r#"name="remember_me""#).expect("the box");
        let start = form[..at].rfind('<').unwrap();
        let input = &form[start..at + form[at..].find('>').unwrap()];
        assert!(input.contains(r#"type="checkbox""#), "{input}");
        assert!(!input.contains("checked"), "{input}");
        assert!(
            input.contains(r#"aria-describedby="description-remember_me""#),
            "{input}"
        );
        assert!(
            form.contains(
                r#"<p id="description-remember_me" class="form-item__description">Keeps you signed in on this device for 24 hours after your last visit, using a cookie, even if you close the browser.</p>"#
            ),
            "{form}"
        );
    });
}

#[test]
fn a_json_sign_in_follows_remember_me_too() {
    run_test(async {
        for remember in [false, true] {
            let mut browser = Browser::new(shared_app().await).await;
            let body = serde_json::json!({
                "username": browser.name,
                "password": PASSWORD,
                "remember_me": remember,
            });
            let request =
                Request::post("/user/login/json").header(header::CONTENT_TYPE, "application/json");
            let answer = browser.send(request, body.to_string()).await;
            assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
            if remember {
                assert_kept_a_day(answer.id_cookie());
            } else {
                assert_ends_with_the_browser(answer.id_cookie(), true);
            }
        }
    });
}

#[test]
fn signing_out_still_removes_the_cookie_at_once() {
    run_test(async {
        for more in ["", "&remember_me=1"] {
            let mut browser = Browser::new(shared_app().await).await;
            browser.sign_in(more).await;
            let profile = browser.get("/user/profile").await;
            let at = profile
                .html
                .find(r#"action="/user/logout""#)
                .expect("a sign out form");
            let token = common::input_value_in(&profile.html[at..], "_token").unwrap();
            let signed_in = browser.cookies.clone();
            let out = browser
                .post("/user/logout", format!("_token={token}"))
                .await;
            assert_eq!(out.status, StatusCode::SEE_OTHER);

            let removal = out.id_cookie();
            assert!(removal.starts_with("id=;"), "{removal}");
            assert_eq!(attribute(removal, "Max-Age"), Some("0"), "{removal}");
            assert_eq!(attribute(removal, "Path"), Some("/"), "{removal}");
            assert!(
                attribute(removal, "Expires").is_some_and(|at| at.ends_with("GMT")),
                "{removal}"
            );

            browser.cookies = signed_in;
            let after = browser.get("/user/profile").await;
            assert_eq!(after.status, StatusCode::UNAUTHORIZED);
        }
    });
}

#[test]
fn the_server_still_ends_an_idle_session_after_a_day() {
    run_test(async {
        for more in ["", "&remember_me=1"] {
            let mut browser = Browser::new(shared_app().await).await;
            browser.sign_in(more).await;
            assert_eq!(
                browser.get("/user/profile").await.status,
                StatusCode::OK,
                "signed in"
            );
            // An hour of room for a slow machine: far from no limit, and from
            // the two weeks a store without one of its own would use.
            let lifetime = browser.store_lifetime().await;
            assert!(
                (DAY_SECS - 3600..=DAY_SECS).contains(&lifetime),
                "the store keeps a session for 24 hours, not {lifetime} s"
            );

            // What Redis does when that time is up. The browser still has its
            // cookie, and sends it.
            let mut redis = browser
                .app
                .state
                .redis()
                .bounded_connection()
                .await
                .unwrap();
            let gone: i64 = redis::cmd("DEL")
                .arg(browser.session_key())
                .query_async(&mut redis)
                .await
                .unwrap();
            assert_eq!(gone, 1, "the session was in the store");
            let refused = browser.get("/user/profile").await;
            assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        }
    });
}
