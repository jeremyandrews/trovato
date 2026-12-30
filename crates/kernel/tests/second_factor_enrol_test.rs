#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The two factor pages (B350d): `/user/two-factor` and the three posts that
//! set a factor up, confirm it and remove it.
//!
//! What must hold: a code confirms once, recovery codes are shown once, a
//! confirmed factor is never replaced and never removed without a current code
//! or an unused recovery code, wrong codes share the password limit of the
//! account, a site without a usable `ENCRYPTION_KEY` says so, and no secret or
//! code is found anywhere but in the answer that shows it.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::models::{SiteConfig, UserRecoveryCode, UserTotp};
use trovato_kernel::secret_box::SecretBox;
use trovato_kernel::services::totp;
use uuid::Uuid;

const PAGE: &str = "/user/two-factor";
const SETUP: &str = "/user/two-factor/setup";
const CONFIRM: &str = "/user/two-factor/confirm";
const REMOVE: &str = "/user/two-factor/remove";
const SETUP_FORM: &str = "user_two_factor_setup";
const CONFIRM_FORM: &str = "user_two_factor_confirm";
const REMOVE_FORM: &str = "user_two_factor_remove";
const PASSWORD: &str = "correct-horse-battery-staple";
const KEY: [u8; 32] = [7; 32];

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
        .expect("two factor app init thread panicked")
    })
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    html: String,
}

impl Answer {
    /// The answer is a page of this feature, which nothing may store.
    fn never_stored(&self) -> &Self {
        let cache = self
            .headers
            .get(header::CACHE_CONTROL)
            .expect("a Cache-Control header")
            .to_str()
            .unwrap();
        assert!(cache.contains("no-store"), "{cache}");
        self
    }
}

/// Somebody signed in, and how their requests reach the app.
struct Person {
    app: &'static TestApp,
    id: Uuid,
    name: String,
    cookies: String,
    host: Option<String>,
}

impl Person {
    async fn new(app: &'static TestApp, prefix: &str) -> Self {
        let (name, cookies) = common::owned_login(app, prefix, false).await;
        let id = common::user_id_of(app, &name).await;
        Self {
            app,
            id,
            name,
            cookies,
            host: None,
        }
    }

    async fn send(&self, mut request: Request<Body>) -> Answer {
        let headers = request.headers_mut();
        headers.insert(header::ACCEPT, "text/html".parse().unwrap());
        if let Some(host) = &self.host {
            headers.insert(header::HOST, host.parse().unwrap());
        }
        let response = self.app.request_with_cookies(request, &self.cookies).await;
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024).await.unwrap();
        Answer {
            status: parts.status,
            headers: parts.headers,
            html: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn page(&self) -> Answer {
        let answer = self
            .send(Request::get(PAGE).body(Body::empty()).unwrap())
            .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        answer.never_stored();
        answer
    }

    async fn post(&self, path: &str, body: String) -> Answer {
        self.send(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(&self.name))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
    }

    /// Press the start button, with the account's password when the form asks
    /// for it, and answer with the page that shows the secret.
    async fn start(&self) -> Answer {
        let html = self.page().await.html;
        let form = common::form_in(&html, SETUP_FORM).expect("the setup form");
        let password = if form.contains("current_password") {
            PASSWORD
        } else {
            ""
        };
        self.start_with(&html, password).await
    }

    /// Press the start button of `html` with `password` typed.
    async fn start_with(&self, html: &str, password: &str) -> Answer {
        let form = common::form_fields(html, SETUP_FORM);
        let answer = self
            .post(SETUP, format!("{form}&current_password={password}"))
            .await;
        answer.never_stored();
        answer
    }

    /// Start a setup and return the secret its page shows, unsealed.
    async fn secret(&self) -> Vec<u8> {
        let answer = self.start().await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        shown_secret(&answer.html)
    }

    async fn confirm(&self, code: &str) -> Answer {
        let html = self.page().await.html;
        self.confirm_from(&html, code).await
    }

    async fn confirm_from(&self, html: &str, code: &str) -> Answer {
        let form = common::form_fields(html, CONFIRM_FORM);
        self.post(CONFIRM, format!("{form}&code={code}")).await
    }

    async fn remove(&self, code: &str) -> Answer {
        let form = common::form_fields(&self.page().await.html, REMOVE_FORM);
        self.post(REMOVE, format!("{form}&code={code}")).await
    }

    /// Set a factor up through the pages: the secret and the recovery codes.
    async fn enrol(&self) -> (Vec<u8>, Vec<String>) {
        let secret = self.secret().await;
        let answer = self.confirm(&code(&secret, 0)).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let codes = shown_codes(&answer.html);
        assert_eq!(codes.len(), 10, "{}", answer.html);
        (secret, codes)
    }

    async fn row(&self) -> Option<UserTotp> {
        UserTotp::find(&self.app.db, self.id).await.unwrap()
    }

    async fn is_on(&self) -> bool {
        UserTotp::find_confirmed(&self.app.db, self.id)
            .await
            .unwrap()
            .is_some()
    }

    async fn events(&self, kind: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_audit_log WHERE user_id = $1 AND kind = $2",
        )
        .bind(self.id)
        .bind(kind)
        .fetch_one(&self.app.db)
        .await
        .unwrap()
    }

    /// Start the account's password limit over, for a test that is not about it.
    async fn forget_attempts(&self) {
        self.app
            .state
            .rate_limiter()
            .reset("password", &self.id.to_string())
            .await
            .unwrap();
    }
}

/// Whether the profile page links to the two factor page.
async fn profile_links(person: &Person) -> bool {
    let profile = person
        .send(Request::get("/user/profile").body(Body::empty()).unwrap())
        .await;
    assert_eq!(profile.status, StatusCode::OK);
    profile.html.contains(&format!(r#"href="{PAGE}""#))
}

fn between<'a>(html: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = html.find(start)? + start.len();
    let to = html[from..].find(end)? + from;
    Some(&html[from..to])
}

/// The key the setup page shows as text, as its bytes.
fn shown_secret(html: &str) -> Vec<u8> {
    let text = between(html, r#"id="two-factor-key">"#, "</code>").expect("the key as text");
    assert!(
        text.split(' ').all(|group| group.len() == 4),
        "grouped to be typed: {text}"
    );
    let typed: String = text.split(' ').collect();
    let url = format!("otpauth://totp/x?secret={typed}");
    totp_rs::Totp::from_url(url)
        .expect("a base32 key")
        .secret()
        .as_ref()
        .to_vec()
}

fn shown_codes(html: &str) -> Vec<String> {
    let Some(list) = between(html, r#"id="two-factor-codes""#, "</ul>") else {
        return Vec::new();
    };
    list.split("<code>")
        .skip(1)
        .map(|rest| rest[..rest.find('<').unwrap()].to_string())
        .collect()
}

/// The code an authenticator holding `secret` shows, `steps` from now.
fn code(secret: &[u8], steps: i64) -> String {
    let now = chrono::Utc::now().timestamp() + steps * 30;
    totp::build_totp(Some(secret.to_vec()), "x", "x")
        .unwrap()
        .generate(u64::try_from(now).unwrap())
        .to_string()
}

/// A six digit code that is not one of `secret`'s for minutes to come.
fn wrong(secret: &[u8]) -> String {
    let near: Vec<String> = (-3..10).map(|n| code(secret, n)).collect();
    (0..100)
        .map(|n| format!("{n:06}"))
        .find(|c| !near.contains(c))
        .unwrap()
}

/// Nobody signed in is asked to sign in, by every route; and the routes check
/// the form's token.
#[test]
fn only_somebody_signed_in_reaches_the_pages() {
    run_test(async {
        let app = app();
        let nobody = Person {
            app,
            id: Uuid::nil(),
            name: common::username("nobody"),
            cookies: String::new(),
            host: None,
        };
        let answer = nobody
            .send(Request::get(PAGE).body(Body::empty()).unwrap())
            .await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        assert!(
            answer.html.contains(r#"action="/user/login""#),
            "the page offers to sign in: {}",
            answer.html
        );
        for path in [SETUP, CONFIRM, REMOVE] {
            let answer = nobody.post(path, "code=123456".into()).await;
            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{path}");
        }

        let person = Person::new(app, "b350d_csrf").await;
        for path in [SETUP, CONFIRM, REMOVE] {
            let answer = person.post(path, "code=123456".into()).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{path}");
        }
        assert!(person.row().await.is_none(), "a forged setup made a secret");
    });
}

/// The whole round: off, setup, recovery codes, on, off again.
#[test]
fn a_factor_is_set_up_and_removed_through_the_pages() {
    run_test(async {
        let person = Person::new(app(), "b350d_round").await;

        let before = person.page().await.html;
        assert!(
            before.contains("Two-factor authentication is off"),
            "{before}"
        );
        assert!(before.contains(r#"href="/user/passkeys""#), "{before}");
        assert!(profile_links(&person).await);

        let setup = person.start().await;
        assert_eq!(setup.status, StatusCode::OK);
        let secret = shown_secret(&setup.html);
        let row = person.row().await.unwrap();
        let sealed_box = SecretBox::new(KEY);
        assert_eq!(
            totp::unseal_secret(&sealed_box, person.id, &row.secret).unwrap(),
            secret,
            "the key shown is the one stored"
        );
        assert!(row.confirmed_at.is_none());
        // The picture holds the site's name, the account's and the same key.
        let site = SiteConfig::site_name(&person.app.db).await.unwrap();
        let expected = totp::build_totp(Some(secret.clone()), &site, &person.name).unwrap();
        assert!(
            setup.html.contains(&totp::qr_svg(&expected).unwrap()),
            "{}",
            setup.html
        );
        assert!(setup.html.contains(r#"role="img""#), "{}", setup.html);
        let shown = between(&setup.html, "two-factor__qr", CONFIRM_FORM).unwrap();
        assert!(
            !shown.contains("style") && !shown.contains("<script"),
            "nothing a content security policy blocks: {shown}"
        );
        assert!(!person.is_on().await);

        // The key is in that one answer. Whoever else holds the session cannot
        // read it from the page while its owner confirms.
        let later = person.page().await.html;
        assert!(!later.contains("two-factor-key"), "{later}");
        assert!(!later.contains("<svg"), "{later}");
        assert!(common::form_in(&later, CONFIRM_FORM).is_some(), "{later}");
        assert!(common::form_in(&later, SETUP_FORM).is_some(), "{later}");

        // Typed the way apps show it, in two groups.
        let first = code(&secret, 0);
        let form = common::form_fields(&later, CONFIRM_FORM);
        let body = format!("{form}&code={}+{}", &first[..3], &first[3..]);
        let done = person.post(CONFIRM, body.clone()).await;
        done.never_stored();
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        let codes = shown_codes(&done.html);
        assert_eq!(codes.len(), 10, "{}", done.html);
        assert!(!done.html.contains("two-factor-key"));
        assert!(person.is_on().await);
        assert_eq!(person.events("totp.enrolled").await, 1);
        let unused = UserRecoveryCode::find_unused(&person.app.db, person.id)
            .await
            .unwrap();
        for shown in &codes {
            let hashes = unused.iter().map(|c| c.code_hash.as_slice());
            assert!(totp::first_recovery_match(&sealed_box, person.id, shown, hashes).is_some());
        }

        // Reloading that answer, or going back to the page, neither shows the
        // codes again nor makes new ones.
        let again = person.post(CONFIRM, body).await;
        assert_eq!(again.status, StatusCode::BAD_REQUEST);
        assert!(shown_codes(&again.html).is_empty());
        // Whoever clicked twice sees this answer, not the first: it says the
        // factor is on, and how to get codes that were never seen.
        again.never_stored();
        assert!(again.html.contains("already sent"), "{}", again.html);
        assert!(again.html.contains("Two-factor authentication is on"));
        assert!(again.html.contains("If you did not save them"));
        let on = person.page().await.html;
        assert!(on.contains("Two-factor authentication is on"), "{on}");
        assert!(on.contains("10 recovery codes left"), "{on}");
        for code in &codes {
            assert!(!on.contains(code.as_str()));
            assert!(!again.html.contains(code.as_str()));
        }
        let still = UserRecoveryCode::find_unused(&person.app.db, person.id)
            .await
            .unwrap();
        let ids = |codes: &[UserRecoveryCode]| {
            let mut ids: Vec<Uuid> = codes.iter().map(|c| c.id).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&unused), ids(&still), "the batch is the one shown");

        // A refused code is on the account's record, with nothing typed in it.
        assert_eq!(person.events("credential.removal_blocked").await, 0);

        // The code that confirmed is spent; the next one removes the factor.
        let replayed = person.remove(&first).await;
        assert_eq!(replayed.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(person.is_on().await);
        assert_eq!(person.events("credential.removal_blocked").await, 1);
        let removed = person.remove(&code(&secret, 1)).await;
        removed.never_stored();
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.html);
        assert!(removed.html.contains("Two-factor authentication is off"));
        assert!(person.row().await.is_none());
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM user_recovery_codes WHERE user_id = $1")
                .bind(person.id)
                .fetch_one(&person.app.db)
                .await
                .unwrap();
        assert_eq!(left, 0);
        assert_eq!(person.events("totp.removed").await, 1);
    });
}

/// A wrong code confirms nothing, a setup started again answers only to its
/// own code, and there is nothing to confirm without a setup.
#[test]
fn only_the_code_of_the_newest_setup_confirms() {
    run_test(async {
        let person = Person::new(app(), "b350d_newest").await;
        let old = person.secret().await;
        let stale = person.page().await.html;

        let refused = person.confirm(&wrong(&old)).await;
        refused.never_stored();
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            refused.html.contains("That code is not correct"),
            "{}",
            refused.html
        );
        assert!(!refused.html.contains("two-factor-key"));
        assert!(!person.is_on().await);

        // Another tab starts over; the first tab's form no longer confirms.
        let new = person.secret().await;
        assert_ne!(old, new);
        let refused = person.confirm_from(&stale, &code(&old, 0)).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!person.is_on().await);
        let done = person.confirm(&code(&new, 0)).await;
        assert_eq!(shown_codes(&done.html).len(), 10, "{}", done.html);

        // Somebody else holding the session finished a setup of their own
        // first: the owner is told that their own code did nothing.
        let owner = Person::new(app(), "b350d_taken").await;
        let mine = owner.secret().await;
        let open = owner.page().await.html;
        owner.enrol().await;
        let answer = owner.confirm_from(&open, &code(&mine, 0)).await;
        assert_eq!(answer.status, StatusCode::CONFLICT);
        assert!(
            answer.html.contains("If you did not turn it on"),
            "{}",
            answer.html
        );

        // A form left open by somebody who has no setup any more.
        let other = Person::new(app(), "b350d_nosetup").await;
        let secret = other.secret().await;
        let open = other.page().await.html;
        UserTotp::delete(&other.app.db, other.id).await.unwrap();
        let refused = other.confirm_from(&open, &code(&secret, 0)).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.html);
        assert!(shown_codes(&refused.html).is_empty());
        assert!(other.row().await.is_none());
    });
}

/// Two confirmations with one code at the same moment: one shows recovery
/// codes, and they are the ones stored.
#[test]
fn two_confirmations_at_once_confirm_once() {
    run_test(async {
        let person = Person::new(app(), "b350d_race").await;
        let secret = person.secret().await;
        let (one, two) = (person.page().await.html, person.page().await.html);
        let now = code(&secret, 0);
        let (a, b) = tokio::join!(
            person.confirm_from(&one, &now),
            person.confirm_from(&two, &now)
        );
        let shown: Vec<Vec<String>> = [&a, &b]
            .into_iter()
            .map(|answer| shown_codes(&answer.html))
            .filter(|codes| !codes.is_empty())
            .collect();
        assert_eq!(shown.len(), 1, "{} {}", a.status, b.status);
        assert!(!a.status.is_server_error() && !b.status.is_server_error());
        let unused = UserRecoveryCode::find_unused(&person.app.db, person.id)
            .await
            .unwrap();
        assert_eq!(unused.len(), 10);
        for code in &shown[0] {
            let hashes = unused.iter().map(|c| c.code_hash.as_slice());
            assert!(
                totp::first_recovery_match(&SecretBox::new(KEY), person.id, code, hashes).is_some()
            );
        }
        assert_eq!(person.events("totp.enrolled").await, 1);
    });
}

/// An open session is not enough to swap or remove a factor that is on.
#[test]
fn a_factor_that_is_on_is_neither_replaced_nor_removed_without_proof() {
    run_test(async {
        let person = Person::new(app(), "b350d_swap").await;
        // A page opened while the factor was off keeps its start button.
        let off = person.page().await.html;
        let (secret, codes) = person.enrol().await;
        let before = person.row().await.unwrap();

        let form = common::form_fields(&off, SETUP_FORM);
        let answer = person.post(SETUP, form).await;
        assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.html);
        assert!(!answer.html.contains("two-factor-key"));
        let after = person.row().await.unwrap();
        assert_eq!(before.secret, after.secret);
        assert_eq!(before.confirmed_at, after.confirmed_at);

        for attempt in [String::new(), wrong(&secret), "ABCDE-FGHIJ".to_string()] {
            let answer = person.remove(&attempt).await;
            assert_eq!(
                answer.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{attempt:?}"
            );
            assert!(person.is_on().await, "{attempt:?}");
        }
        person.forget_attempts().await;

        // Another account's proof is worth nothing here.
        let other = Person::new(app(), "b350d_other").await;
        let (theirs, their_codes) = other.enrol().await;
        for attempt in [code(&theirs, 1), their_codes[0].clone()] {
            if attempt == code(&secret, 1) || attempt == code(&secret, 0) {
                continue;
            }
            let answer = person.remove(&attempt).await;
            assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        }

        // A recovery code already used does not work a second time.
        let hashes = UserRecoveryCode::find_unused(&person.app.db, person.id)
            .await
            .unwrap();
        let at = totp::first_recovery_match(
            &SecretBox::new(KEY),
            person.id,
            &codes[0],
            hashes.iter().map(|c| c.code_hash.as_slice()),
        )
        .unwrap();
        assert!(
            UserRecoveryCode::mark_used(&person.app.db, hashes[at].id)
                .await
                .unwrap()
        );
        assert!(person.page().await.html.contains("9 recovery codes left"));
        let answer = person.remove(&codes[0]).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(person.is_on().await);

        // An unused one does, typed as a person types it.
        let typed = codes[1].to_lowercase().replace('-', "+");
        let answer = person.remove(&typed).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert!(person.row().await.is_none());
        assert!(other.is_on().await, "somebody else's factor stays");
    });
}

/// Every code that is checked counts in one budget, the account's password
/// limit, whichever page it was sent to and from whatever address. Signing in
/// is not in it.
#[test]
fn wrong_codes_share_the_password_limit_and_lock_nobody_out() {
    run_test(async {
        let person = Person::new(app(), "b350d_limit").await;
        let secret = person.secret().await;
        let attempt = async |path: &str, form: &str, code: &str, n: u8| {
            let fields = common::form_fields(&person.page().await.html, form);
            person
                .send(
                    Request::post(path)
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .header("x-forwarded-for", format!("198.51.100.{n}"))
                        .body(Body::from(format!("{fields}&code={code}")))
                        .unwrap(),
                )
                .await
                .status
        };
        let refused = StatusCode::UNPROCESSABLE_ENTITY;
        let bad = wrong(&secret);
        // The password the setup asked for was the first of the five.
        assert_eq!(attempt(CONFIRM, CONFIRM_FORM, &bad, 2).await, refused);
        let right = code(&secret, 0);
        assert_eq!(
            attempt(CONFIRM, CONFIRM_FORM, &right, 3).await,
            StatusCode::OK
        );
        for n in 4..=5 {
            assert_eq!(attempt(REMOVE, REMOVE_FORM, &bad, n).await, refused);
        }
        // The sixth in a minute is not even looked at, right or not.
        let status = attempt(REMOVE, REMOVE_FORM, &code(&secret, 1), 6).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(person.is_on().await);
        let limited = person
            .app
            .state
            .rate_limiter()
            .check("password", &person.id.to_string())
            .await;
        assert!(limited.is_err(), "a budget of its own");

        // The password still signs in, as far as the code.
        let locked = person
            .app
            .state
            .lockout()
            .is_locked(&person.name, "198.51.100.1")
            .await
            .unwrap();
        assert!(!locked);
        let body = serde_json::json!({"username": person.name, "password": PASSWORD});
        let response = person
            .app
            .request(
                Request::post("/user/login/json")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", common::test_ip_for(&person.name))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(answer["code"], "second_factor_required", "{answer}");
    });
}

/// Starting a setup asks for the current password: somebody at an open session
/// could otherwise enrol an app of their own and lock the owner out. A wrong
/// one starts nothing, counts toward the lockout and in the password limit.
#[test]
fn a_setup_asks_for_the_current_password() {
    run_test(async {
        let person = Person::new(app(), "b352_setup").await;
        let page = person.page().await.html;
        let form = common::form_in(&page, SETUP_FORM).unwrap();
        assert!(
            form.contains(r#"autocomplete="current-password""#),
            "{form}"
        );
        for (typed, said) in [
            ("", "Current password is required"),
            ("not-the-password", "Current password is incorrect"),
        ] {
            let html = person.page().await.html;
            let answer = person.start_with(&html, typed).await;
            assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(answer.html.contains(said), "{}", answer.html);
            assert!(!answer.html.contains("two-factor-key"));
            assert!(!answer.html.contains("not-the-password"));
            assert!(person.row().await.is_none());
        }

        // With a setup waiting for its code, the refusal is at the password.
        person.secret().await;
        let before = person.row().await.unwrap().secret;
        let html = person.page().await.html;
        let answer = person.start_with(&html, "not-the-password").await;
        let form = common::form_in(&answer.html, SETUP_FORM).unwrap();
        assert!(form.contains("Current password is incorrect"), "{form}");
        assert_eq!(person.row().await.unwrap().secret, before);

        // Four wrong or missing ones and a right one are spent: the fifth in a
        // minute was the last that is looked at.
        let html = person.page().await.html;
        let answer = person.start_with(&html, PASSWORD).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        let html = person.page().await.html;
        let answer = person.start_with(&html, PASSWORD).await;
        assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);

        // Five wrong passwords lock, as they do on the password form.
        let ip = common::test_ip_for(&person.name);
        for _ in 0..3 {
            let lockout = person.app.state.lockout();
            lockout
                .record_failed_attempt(&person.name, &ip)
                .await
                .unwrap();
        }
        let id = person.id.to_string();
        let limits = person.app.state.rate_limiter();
        limits.reset("password", &id).await.unwrap();
        let html = person.page().await.html;
        let answer = person.start_with(&html, PASSWORD).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            answer.html.contains("temporarily locked"),
            "{}",
            answer.html
        );
    });
}

/// An account that signs in from outside has no password, and needs none.
#[test]
fn an_account_without_a_password_can_set_a_factor_up() {
    run_test(async {
        let person = Person::new(app(), "b350d_nopass").await;
        sqlx::query("UPDATE users SET pass = '' WHERE id = $1")
            .bind(person.id)
            .execute(&person.app.db)
            .await
            .unwrap();
        let (_, codes) = person.enrol().await;
        assert_eq!(person.remove(&codes[9]).await.status, StatusCode::OK);
        assert!(!person.is_on().await);
    });
}

/// Without `ENCRYPTION_KEY` the page says so, and nothing is stored or
/// offered. With a key that does not open what is stored, the same: never a
/// server error.
#[test]
fn a_site_without_a_usable_key_says_setup_is_not_available() {
    run_test(async {
        let keyed = Person::new(app(), "b350d_nokey").await;
        let form = keyed.page().await.html;
        let bare = Person {
            app: shared_app().await,
            id: keyed.id,
            name: keyed.name.clone(),
            cookies: keyed.cookies.clone(),
            host: None,
        };
        let page = bare.page().await.html;
        assert!(page.contains("not available on this site"), "{page}");
        assert!(!profile_links(&bare).await, "a link to nothing");
        assert!(!page.contains(SETUP_FORM), "{page}");
        let answer = bare
            .post(SETUP, common::form_fields(&form, SETUP_FORM))
            .await;
        assert_eq!(answer.status, StatusCode::CONFLICT);
        assert!(bare.row().await.is_none());

        let (secret, codes) = keyed.enrol().await;
        let on = keyed.page().await.html;
        let other = Box::leak(Box::new(
            TestApp::with_config(|c| {
                c.encryption_key = Some([8; 32].into());
            })
            .await,
        ));
        for app in [bare.app, other] {
            let person = Person {
                app,
                id: keyed.id,
                name: keyed.name.clone(),
                cookies: keyed.cookies.clone(),
                host: None,
            };
            let page = person.page().await.html;
            assert!(page.contains("Two-factor authentication is on"), "{page}");
            assert!(page.contains("cannot check codes"), "{page}");
            assert!(!page.contains(REMOVE_FORM), "{page}");
            assert!(profile_links(&person).await, "its owner can read why");
            for proof in [code(&secret, 1), codes[0].clone()] {
                let form = common::form_fields(&on, REMOVE_FORM);
                let answer = person.post(REMOVE, format!("{form}&code={proof}")).await;
                assert!(answer.status.is_client_error(), "{}", answer.status);
                assert!(keyed.is_on().await);
            }
        }
    });
}

/// A setup left open under an old key is started again, not an error.
#[test]
fn a_setup_no_key_opens_is_started_again() {
    run_test(async {
        let person = Person::new(app(), "b350d_oldkey").await;
        let old = SecretBox::new([9; 32]);
        let factor = totp::build_totp(None, "x", "x").unwrap();
        let sealed = totp::seal_secret(&old, person.id, &factor);
        UserTotp::start_setup(&person.app.db, person.id, &sealed)
            .await
            .unwrap();
        let page = person.page().await.html;
        assert!(common::form_in(&page, CONFIRM_FORM).is_none(), "{page}");
        let (_, codes) = person.enrol().await;
        assert_eq!(codes.len(), 10);
    });
}

/// On a hosted site an account's factor is its own, under its site's name, and
/// a session of one site opens nothing on another.
#[test]
fn on_a_hosted_site_an_account_has_its_own_factor_under_its_sites_name() {
    run_test(async {
        let app = common::own_site::host_app();
        let mut people = Vec::new();
        for label in ["b350da", "b350db"] {
            let site = common::own_site::own_site(label).await;
            let name = common::username(label);
            app.create_test_user(&name, PASSWORD, &format!("{name}@test.local"))
                .await;
            let id = common::user_id_of(app, &name).await;
            app.put_account_on_tenant(id, site.tenant).await;
            let site_name = format!("Site: {label} / Ünï");
            site.within(SiteConfig::set_for_tenant(
                &app.db,
                "site_name",
                serde_json::json!(site_name),
                site.tenant,
            ))
            .await
            .unwrap();
            let login = Request::post("/user/login/json")
                .header(header::HOST, &site.host)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", common::test_ip_for(&name))
                .body(Body::from(
                    serde_json::json!({"username": name, "password": PASSWORD}).to_string(),
                ))
                .unwrap();
            let response = app.request(login).await;
            assert_eq!(response.status(), StatusCode::OK);
            people.push(Person {
                app,
                id,
                name,
                cookies: common::extract_cookies(&response),
                host: Some(site.host.clone()),
            });
        }
        let (a, b) = (&people[0], &people[1]);
        let setup = a.start().await;
        assert_eq!(setup.status, StatusCode::OK, "{}", setup.html);
        let secret = shown_secret(&setup.html);
        // A colon ends the site's name in such an address, so it is left out.
        let expected =
            totp::build_totp(Some(secret.clone()), "Site b350da / Ünï", &a.name).unwrap();
        assert!(
            setup.html.contains(&totp::qr_svg(&expected).unwrap()),
            "{}",
            setup.html
        );
        let done = a.confirm(&code(&secret, 0)).await;
        assert_eq!(shown_codes(&done.html).len(), 10, "{}", done.html);
        assert!(b.page().await.html.contains("authentication is off"));
        assert!(b.row().await.is_none());

        // A's session on B's host is nobody's.
        let astray = Person {
            app,
            id: a.id,
            name: a.name.clone(),
            cookies: a.cookies.clone(),
            host: b.host.clone(),
        };
        let answer = astray
            .send(Request::get(PAGE).body(Body::empty()).unwrap())
            .await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        assert!(a.is_on().await);
    });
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

/// After a whole round (set up, a wrong code, confirm, a wrong and a used
/// code, remove), the secret, the codes and the hashes are in no log line, no
/// table, no user export and no config export.
#[test]
fn nothing_secret_is_left_anywhere_after_a_whole_round() {
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("one subscriber per test binary");
    run_test(async move {
        let person = Person::new(app(), "b350d_leak").await;
        let secret = person.secret().await;
        let mut hidden = vec![
            totp::manual_secret(&totp::build_totp(Some(secret.clone()), "x", "x").unwrap()),
            hex::encode(&secret),
        ];
        let first = code(&secret, 0);
        person.confirm(&wrong(&secret)).await;
        let done = person.confirm(&first).await;
        let codes = shown_codes(&done.html);
        assert_eq!(codes.len(), 10, "{}", done.html);
        for code in &codes {
            hidden.push(code.clone());
            hidden.push(code.replace('-', ""));
        }
        for row in UserRecoveryCode::find_unused(&person.app.db, person.id)
            .await
            .unwrap()
        {
            hidden.push(hex::encode(&row.code_hash));
        }
        hidden.push(hex::encode(person.row().await.unwrap().secret));
        assert!(person.remove("ABCDE-FGHIJ").await.status.is_client_error());

        // While it is on: what the account may download, what an operator
        // exports, and every table but the factor's own two.
        let mut places = Vec::new();
        for path in ["/user/data-export.json", "/user/data-export"] {
            let answer = person
                .send(Request::get(path).body(Body::empty()).unwrap())
                .await;
            assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.html);
            places.push((path.to_string(), answer.html));
        }
        let out = tempfile::tempdir().unwrap();
        trovato_kernel::config_storage::yaml::export_config(
            person.app.config_storage().as_ref(),
            &person.app.db,
            out.path(),
            false,
        )
        .await
        .expect("export the config");
        let mut files = vec![out.path().to_path_buf()];
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            } else {
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                places.push((path.display().to_string(), text));
            }
        }
        places.extend(rows_holding(&person.app.db, &hidden).await);

        let removed = person.remove(&codes[0]).await;
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.html);
        places.extend(rows_holding(&person.app.db, &hidden).await);

        let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
        assert!(
            logged.contains(&person.id.to_string()),
            "the capture saw the account's lines"
        );
        places.push(("the log".to_string(), logged));
        for (place, text) in places {
            for value in &hidden {
                assert!(!text.contains(value.as_str()), "{value} is in {place}");
            }
            // A six digit code can turn up in a number; beside its name it
            // cannot.
            for name in ["code=", "code: ", "code\":\""] {
                let at = format!("{name}{first}");
                assert!(!text.contains(&at), "{at} is in {place}");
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

/// Deleting the account takes the factor with it.
#[test]
fn a_deleted_account_leaves_no_factor() {
    run_test(async {
        let person = Person::new(app(), "b350d_gone").await;
        person.enrol().await;
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(person.id)
            .execute(&person.app.db)
            .await
            .unwrap();
        assert!(person.row().await.is_none());
    });
}
