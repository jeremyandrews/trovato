#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Adding a passkey or an authenticator app asks, in the same attempt, for a
//! proof that the account is its owner's (B674).
//!
//! Which proof an account gives, first match wins:
//!
//! 1. it has a confirmed app: a current code or an unused recovery code;
//! 2. no app, a role requires a second factor and it has a passkey that works
//!    here: one of those passkeys;
//! 3. no app, a password: the password, or a passkey that works here;
//! 4. no app, no password, a passkey that works here: one of those passkeys;
//! 5. none of these: a sign in made in this session less than ten minutes ago.
//!
//! Each row is tested with the right proof through to a stored passkey, a
//! wrong one, none, and one of another row's kind. Then the ways a proof could
//! be got round: a code used twice, one code at two starts, a proof of one
//! account finished by another, a ceremony of another kind, the account
//! changing between start and finish, a ceremony stored without a proof,
//! Redis that cannot be read, the limit and the lockout, a passkey of an old
//! domain, a held session, a hosted site, and the other routes that lead to a
//! proof (recovery codes, a linked provider, a password, a mail address).
//!
//! Requires Postgres + Redis; runs in CI.

mod common;
#[path = "second_factor_people/mod.rs"]
mod people;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{defer_cleanup, run_test};
use people::*;
use serde_json::{Value, json};
use tower_sessions::session_store::SessionStore;
use uuid::Uuid;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

const START: &str = "/user/webauthn/register/start";
const PROOF: &str = "/user/webauthn/proof/start";
const SETUP: &str = "/user/two-factor/setup";
const SETUP_FORM: &str = "user_two_factor_setup";
const REFUSED: &str = "account.proof_refused";
/// The session value that says when the session signed in.
const SIGNED_IN_AT: &str = "signed_in_at";
/// The session value of a registration ceremony.
const REGISTRATION: &str = "webauthn_reg";

type Passkey = WebauthnAuthenticator<SoftPasskey>;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// A browser signed in to `account` with its password.
async fn signed_in(account: &Account) -> Browser {
    let mut browser = Browser::new(account.app);
    browser
        .sign_in(&account.name, PASSWORD, "")
        .await
        .goes_to("/");
    browser
}

/// A JSON request with `token` as its CSRF token.
fn json_request(path: &str, token: &str, body: &Value) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json")
        .header("x-csrf-token", token)
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Post `body` to `path` as JSON, with a token of the page's.
async fn post_json_with_token(browser: &mut Browser, path: &str, body: Value) -> Answer {
    let token = page_token(browser).await;
    browser.send(json_request(path, &token, &body)).await
}

/// Ask for a registration challenge with `body` as the proof.
async fn start_with(browser: &mut Browser, body: Value) -> Answer {
    post_json_with_token(browser, START, body).await
}

/// Answer the challenge of `started` with a new passkey, and finish.
async fn finish(browser: &mut Browser, started: &Answer) -> (Passkey, Answer) {
    let started = started.json();
    let mut passkey = WebauthnAuthenticator::new(SoftPasskey::new(true));
    let credential = passkey
        .do_registration(
            relying_party(browser.app),
            serde_json::from_value(started["options"].clone()).unwrap(),
        )
        .unwrap();
    let token = started["csrf_token"].as_str().unwrap().to_string();
    let done = browser
        .send(json_request(
            "/user/webauthn/register/finish",
            &token,
            &json!({"credential": credential}),
        ))
        .await;
    (passkey, done)
}

/// Register a passkey with `body` as the proof, through to a stored one.
async fn register_with(browser: &mut Browser, body: Value) -> Passkey {
    let started = start_with(browser, body).await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.html);
    let (passkey, done) = finish(browser, &started).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.html);
    passkey
}

/// The answer is the refusal `code`, offering `proofs`.
#[track_caller]
fn refused(answer: &Answer, code: &str, proofs: &[&str]) {
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.html);
    let body = answer.json();
    assert_eq!(body["code"], code, "{}", answer.html);
    assert_eq!(body["proofs"], json!(proofs), "{}", answer.html);
    assert!(body["request_id"].is_string(), "the error shape: {body}");
    assert!(body["message"].as_str().is_some_and(|m| !m.is_empty()));
}

/// Make the session's sign in `ago` seconds old, or of a time it never
/// recorded when `None`.
async fn sign_in_was(browser: &Browser, ago: Option<i64>) {
    let id = browser.session_id().unwrap();
    let store = sessions().await;
    let mut record = store.load(&id).await.unwrap().unwrap();
    match ago {
        Some(ago) => {
            record.data.insert(
                SIGNED_IN_AT.to_string(),
                json!(chrono::Utc::now().timestamp() - ago),
            );
        }
        None => {
            record.data.remove(SIGNED_IN_AT);
        }
    }
    store.save(&record).await.unwrap();
}

async fn no_password(account: &Account) {
    account
        .sql("UPDATE users SET pass = '' WHERE id = $1")
        .await;
}

async fn has_app_setup(account: &Account) -> bool {
    trovato_kernel::models::UserTotp::find(&account.app.db, account.id)
        .await
        .unwrap()
        .is_some()
}

/// A role of the test's own that requires a second factor, held by `account`.
async fn strict_role_for(account: &Account) -> Uuid {
    let app = account.app;
    let role = common::create_test_role(app, &common::owned_name("b674role")).await;
    sqlx::query("UPDATE roles SET requires_second_factor = true WHERE id = $1")
        .bind(role)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(account.id)
        .bind(role)
        .execute(&app.db)
        .await
        .unwrap();
    role
}

/// Start a two factor setup with `more` fields after the form's own.
async fn setup_with(browser: &mut Browser, more: &str) -> Answer {
    let page = browser.get(TWO_FACTOR).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let form = common::form_fields(&page.html, SETUP_FORM);
    browser.post(SETUP, format!("{form}{more}")).await
}

/// The setup started: the page shows the key.
#[track_caller]
fn set_up(answer: &Answer) {
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
    assert!(answer.html.contains("two-factor-key"), "{}", answer.html);
}

/// The setup did not start.
#[track_caller]
fn not_set_up(answer: &Answer) {
    assert!(answer.status.is_client_error(), "{}", answer.html);
    assert!(!answer.html.contains("two-factor-key"), "{}", answer.html);
}

/// `assertion` with one character of its signature changed, so that it no
/// longer verifies.
fn forged(mut assertion: Value) -> Value {
    let signature = assertion["response"]["signature"].as_str().unwrap();
    let mut chars: Vec<char> = signature.chars().collect();
    let at = chars.len() / 2;
    chars[at] = if chars[at] == 'A' { 'B' } else { 'A' };
    assertion["response"]["signature"] = json!(chars.into_iter().collect::<String>());
    assertion
}

fn encoded(value: &Value) -> String {
    urlencoding::encode(&value.to_string()).into_owned()
}

// ---------------------------------------------------------------------------
// The two problems
// ---------------------------------------------------------------------------

/// Problem 1: an open session and its CSRF token were all it took to add a
/// passkey, which then signs in with no code.
#[test]
fn an_open_session_alone_adds_no_passkey() {
    run_test(async {
        let account = Account::new("b674_open").await;
        let mut browser = signed_in(&account).await;
        let answer = start_with(&mut browser, json!({})).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.html);
        assert_eq!(answer.json()["code"], "proof_required", "{}", answer.html);
        assert_eq!(
            answer.json()["proofs"],
            json!(["password"]),
            "{}",
            answer.html
        );
        assert_eq!(passkeys(&account).await, 0);
    });
}

/// Problem 2: an account without a password set an app up from an open
/// session alone, whose code then adds a passkey.
#[test]
fn an_open_session_alone_sets_no_app_up_on_an_account_without_a_password() {
    run_test(async {
        let account = Account::new("b674_open_app").await;
        let mut browser = signed_in(&account).await;
        account
            .sql("UPDATE users SET pass = '' WHERE id = $1")
            .await;
        sign_in_was(&browser, Some(3600)).await;
        let page = browser.get(TWO_FACTOR).await;
        let form = common::form_fields(&page.html, SETUP_FORM);
        let answer = browser.post(SETUP, form).await;
        assert!(answer.status.is_client_error(), "{}", answer.html);
        assert!(!answer.html.contains("two-factor-key"), "{}", answer.html);
        assert!(!has_app_setup(&account).await);
    });
}

// ---------------------------------------------------------------------------
// Row by row, through to a stored passkey
// ---------------------------------------------------------------------------

/// Row 1: an account with an app gives a code or a recovery code; its password
/// is not enough.
#[test]
fn an_account_with_an_app_adds_a_passkey_with_a_code() {
    run_test(async {
        let account = Account::new("b674_row1").await;
        let mut browser = signed_in(&account).await;
        let factor = account.enrol().await;
        refused(
            &start_with(&mut browser, json!({})).await,
            "proof_required",
            &["code"],
        );
        refused(
            &start_with(&mut browser, json!({"current_password": PASSWORD})).await,
            "proof_required",
            &["code"],
        );
        let wrong = start_with(&mut browser, json!({"code": factor.wrong()})).await;
        refused(&wrong, "proof_wrong", &["code"]);
        assert_eq!(wrong.json()["field"], "code");
        account.forget_attempts().await;
        register_with(&mut browser, json!({"code": factor.code(0)})).await;
        register_with(&mut browser, json!({"code": factor.recovery[0].clone()})).await;
        assert_eq!(passkeys(&account).await, 2);
        // The page asks for the code before the button is pressed.
        let page = browser.get("/user/passkeys").await.html;
        assert!(page.contains(r#"id="passkey-proof-code""#), "{page}");
        assert!(page.contains(r#"autocomplete="one-time-code""#), "{page}");
        assert!(!page.contains(r#"id="passkey-proof-password""#), "{page}");
        let events = account.events(REFUSED).await;
        let reasons: Vec<&str> = events
            .iter()
            .map(|e| e["reason"].as_str().unwrap())
            .collect();
        assert_eq!(reasons, ["proof_required", "proof_required", "wrong_code"]);
        assert!(events.iter().all(|e| e["purpose"] == "add_passkey"));
        assert_eq!(events[1]["proof"], "password");
    });
}

/// Row 2: a role requires a second factor and the account has a passkey: one
/// of its passkeys, and not its password.
#[test]
fn an_account_whose_role_requires_its_passkey_adds_one_with_a_passkey() {
    run_test(async {
        let account = Account::new("b674_row2").await;
        let mut browser = signed_in(&account).await;
        let mut first = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        strict_role_for(&account).await;
        refused(
            &start_with(&mut browser, json!({"current_password": PASSWORD})).await,
            "proof_required",
            &["passkey"],
        );
        refused(
            &start_with(&mut browser, json!({})).await,
            "proof_required",
            &["passkey"],
        );
        // An assertion of the account's passkey whose signature does not
        // verify.
        let proof = passkey_proof(&mut browser, &mut first, "add_passkey").await;
        refused(
            &start_with(&mut browser, json!({"passkey": forged(proof)})).await,
            "proof_wrong",
            &["passkey"],
        );
        assert_eq!(passkeys(&account).await, 1);
        let proof = passkey_proof(&mut browser, &mut first, "add_passkey").await;
        register_with(&mut browser, json!({"passkey": proof})).await;
        assert_eq!(passkeys(&account).await, 2);
        let page = browser.get("/user/passkeys").await.html;
        assert!(!page.contains(r#"id="passkey-proof-password""#), "{page}");
        assert!(page.contains(r#"data-proofs="passkey""#), "{page}");
    });
}

/// Row 3: an account with a password gives it, or a passkey when it has one.
#[test]
fn an_account_with_a_password_adds_a_passkey_with_it_or_with_a_passkey() {
    run_test(async {
        let account = Account::new("b674_row3").await;
        let mut browser = signed_in(&account).await;
        let page = browser.get("/user/passkeys").await.html;
        assert!(page.contains(r#"id="passkey-proof-password""#), "{page}");
        assert!(
            page.contains(r#"autocomplete="current-password""#),
            "{page}"
        );
        refused(
            &start_with(&mut browser, json!({})).await,
            "proof_required",
            &["password"],
        );
        refused(
            &start_with(&mut browser, json!({"code": "123456"})).await,
            "proof_required",
            &["password"],
        );
        let wrong = start_with(&mut browser, json!({"current_password": "not it"})).await;
        refused(&wrong, "proof_wrong", &["password"]);
        assert_eq!(wrong.json()["field"], "current_password");
        account.forget_attempts().await;
        let mut first = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        // With a passkey, either.
        refused(
            &start_with(&mut browser, json!({})).await,
            "proof_required",
            &["password", "passkey"],
        );
        let proof = passkey_proof(&mut browser, &mut first, "add_passkey").await;
        register_with(&mut browser, json!({"passkey": proof})).await;
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(passkeys(&account).await, 3);
        let page = browser.get("/user/passkeys").await.html;
        assert!(page.contains(r#"data-proofs="password passkey""#), "{page}");
    });
}

/// Row 4: an account with a passkey and no password gives a passkey.
#[test]
fn an_account_with_only_a_passkey_adds_one_with_a_passkey() {
    run_test(async {
        let account = Account::new("b674_row4").await;
        let mut browser = signed_in(&account).await;
        let mut first = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        no_password(&account).await;
        refused(
            &start_with(&mut browser, json!({"current_password": PASSWORD})).await,
            "proof_required",
            &["passkey"],
        );
        refused(
            &start_with(&mut browser, json!({})).await,
            "proof_required",
            &["passkey"],
        );
        // The proof of another purpose proves nothing here.
        let other = passkey_proof(&mut browser, &mut first, "set_up_app").await;
        refused(
            &start_with(&mut browser, json!({"passkey": other})).await,
            "proof_wrong",
            &["passkey"],
        );
        let proof = passkey_proof(&mut browser, &mut first, "add_passkey").await;
        let mut second = register_with(&mut browser, json!({"passkey": proof})).await;
        assert_eq!(passkeys(&account).await, 2);
        // The new one signs in, and proves the account in its turn.
        let proof = passkey_proof(&mut browser, &mut second, "add_passkey").await;
        register_with(&mut browser, json!({"passkey": proof})).await;
        assert_eq!(passkeys(&account).await, 3);
        let page = browser.get("/user/passkeys").await.html;
        assert!(
            page.contains("Your device asks for one of your existing passkeys first"),
            "{page}"
        );
    });
}

/// Row 5: an account with none of these gives a sign in made in this session
/// less than ten minutes ago, or is told to sign in again.
#[test]
fn an_account_with_nothing_else_adds_a_passkey_after_a_recent_sign_in() {
    run_test(async {
        let account = Account::new("b674_row5").await;
        let mut browser = signed_in(&account).await;
        no_password(&account).await;
        refused(
            &start_with(&mut browser, json!({"current_password": PASSWORD})).await,
            "proof_required",
            &["recent_sign_in"],
        );
        for ago in [Some(RECENT + 1), None, Some(-60)] {
            sign_in_was(&browser, ago).await;
            refused(
                &start_with(&mut browser, json!({})).await,
                "sign_in_again",
                &["recent_sign_in"],
            );
            let page = browser.get("/user/passkeys").await.html;
            assert!(page.contains("sign out, sign in again"), "{page}");
            assert!(
                page.contains(
                    r#"id="register-passkey" class="account-button account-button--large" disabled"#
                ),
                "{page}"
            );
        }
        sign_in_was(&browser, Some(60)).await;
        let page = browser.get("/user/passkeys").await.html;
        assert!(!page.contains("sign out, sign in again"), "{page}");
        register_with(&mut browser, json!({})).await;
        assert_eq!(passkeys(&account).await, 1);
        // Now it has a passkey: a recent sign in is no longer the proof.
        refused(
            &start_with(&mut browser, json!({})).await,
            "proof_required",
            &["passkey"],
        );
    });
}

const RECENT: i64 = 600;

// ---------------------------------------------------------------------------
// Ways round
// ---------------------------------------------------------------------------

/// A code proves one start: the second with it is refused, and of two starts
/// at once with one code one is.
#[test]
fn a_code_proves_one_start() {
    run_test(async {
        let account = Account::new("b674_code_once").await;
        let mut browser = signed_in(&account).await;
        let factor = account.enrol().await;
        let code = factor.code(0);
        let first = start_with(&mut browser, json!({"code": code})).await;
        assert_eq!(first.status, StatusCode::OK, "{}", first.html);
        refused(
            &start_with(&mut browser, json!({"code": code})).await,
            "proof_wrong",
            &["code"],
        );
        account.forget_attempts().await;
        let next = factor.code(1);
        let (mut a, mut b) = (browser.clone(), browser.clone());
        let (ta, tb) = (page_token(&mut a).await, page_token(&mut b).await);
        let body = json!({"code": next});
        let (ra, rb) = tokio::join!(
            a.send(json_request(START, &ta, &body)),
            b.send(json_request(START, &tb, &body)),
        );
        let ok = [&ra, &rb]
            .iter()
            .filter(|r| r.status == StatusCode::OK)
            .count();
        assert_eq!(ok, 1, "{} / {}", ra.html, rb.html);
        assert!(
            [&ra, &rb].iter().any(|r| r.json()["code"] == "proof_wrong"),
            "{} / {}",
            ra.html,
            rb.html
        );
    });
}

/// A passkey proof of one account proves nothing for another that signs in at
/// the same browser.
#[test]
fn a_proof_of_one_account_is_none_for_another() {
    run_test(async {
        let alice = Account::new("b674_alice").await;
        let bob = Account::new("b674_bob").await;
        let mut browser = signed_in(&alice).await;
        let mut hers = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let mut at_bob = signed_in(&bob).await;
        register_with(&mut at_bob, json!({"current_password": PASSWORD})).await;
        let proof = passkey_proof(&mut browser, &mut hers, "add_passkey").await;
        // Bob signs in at Alice's browser, which keeps her ceremony.
        let login = browser
            .post_json(
                "/user/login/json",
                json!({"username": bob.name, "password": PASSWORD}),
            )
            .await;
        assert_eq!(login.status, StatusCode::OK, "{}", login.html);
        refused(
            &start_with(&mut browser, json!({"passkey": proof})).await,
            "proof_wrong",
            &["password", "passkey"],
        );
        assert_eq!(passkeys(&bob).await, 1);
        assert_eq!(passkeys(&alice).await, 1);
    });
}

/// A ceremony for signing in, for a deletion or for a registration is no
/// proof, and a proof finishes neither a sign in nor a deletion.
#[test]
fn a_ceremony_of_another_kind_is_no_proof_and_a_proof_is_no_other_ceremony() {
    run_test(async {
        let account = Account::new("b674_kinds").await;
        let mut browser = signed_in(&account).await;
        let mut passkey = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        no_password(&account).await;

        // A sign in ceremony.
        let login = browser
            .post_json(
                "/user/webauthn/login/start",
                json!({"username": account.name}),
            )
            .await;
        assert_eq!(login.status, StatusCode::OK, "{}", login.html);
        let assertion = passkey
            .do_authentication(
                relying_party(account.app),
                serde_json::from_value(login.json()).unwrap(),
            )
            .unwrap();
        refused(
            &start_with(&mut browser, json!({"passkey": assertion})).await,
            "proof_wrong",
            &["passkey"],
        );

        // A deletion one.
        let delete =
            post_json_with_token(&mut browser, "/user/delete/passkey/start", json!({})).await;
        assert_eq!(delete.status, StatusCode::OK, "{}", delete.html);
        let assertion = passkey
            .do_authentication(
                relying_party(account.app),
                serde_json::from_value(delete.json()).unwrap(),
            )
            .unwrap();
        refused(
            &start_with(&mut browser, json!({"passkey": assertion})).await,
            "proof_wrong",
            &["passkey"],
        );

        // A registration's answer.
        let started = start_with(&mut browser, json!({})).await;
        assert_eq!(started.status, StatusCode::FORBIDDEN);
        let mut other = WebauthnAuthenticator::new(SoftPasskey::new(true));
        let proof = passkey_proof(&mut browser, &mut passkey, "add_passkey").await;
        let ok = start_with(&mut browser, json!({"passkey": proof})).await;
        assert_eq!(ok.status, StatusCode::OK, "{}", ok.html);
        let created = other
            .do_registration(
                relying_party(account.app),
                serde_json::from_value(ok.json()["options"].clone()).unwrap(),
            )
            .unwrap();
        let answer = start_with(&mut browser, json!({"passkey": created})).await;
        assert!(answer.status.is_client_error(), "{}", answer.html);

        // A proof finishes no sign in and no deletion.
        let proof = passkey_proof(&mut browser, &mut passkey, "add_passkey").await;
        let login = browser
            .post_json("/user/webauthn/login/finish", json!({"credential": proof}))
            .await;
        assert!(login.status.is_client_error(), "{}", login.html);
        let proof = passkey_proof(&mut browser, &mut passkey, "add_passkey").await;
        let delete = post_json_with_token(
            &mut browser,
            "/user/delete/passkey/finish",
            json!({"credential": proof}),
        )
        .await;
        assert!(delete.status.is_client_error(), "{}", delete.html);
        assert_eq!(passkeys(&account).await, 1);
    });
}

/// What proved the account at the start is asked again at the finish: an app
/// turned on, or a password changed, in between refuses it.
#[test]
fn the_finish_asks_again_whether_the_proof_is_accepted() {
    run_test(async {
        let account = Account::new("b674_between").await;
        let mut browser = signed_in(&account).await;

        let started = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        account
            .sql("UPDATE users SET pass = pass || 'x' WHERE id = $1")
            .await;
        let (_, done) = finish(&mut browser, &started).await;
        assert_eq!(done.status, StatusCode::FORBIDDEN, "{}", done.html);
        assert_eq!(done.json()["code"], "proof_no_longer_accepted");
        assert_eq!(passkeys(&account).await, 0);
    });
}

#[test]
fn an_app_turned_on_between_start_and_finish_refuses_the_passkey() {
    run_test(async {
        let account = Account::new("b674_app_between").await;
        let mut browser = signed_in(&account).await;
        let started = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        account.enrol().await;
        let (_, done) = finish(&mut browser, &started).await;
        assert_eq!(done.status, StatusCode::FORBIDDEN, "{}", done.html);
        assert_eq!(done.json()["code"], "proof_no_longer_accepted");
        assert_eq!(passkeys(&account).await, 0);
        let events = account.events("passkey.registration_failed").await;
        assert_eq!(events.last().unwrap()["reason"], "proof_no_longer_accepted");
    });
}

/// A role that began to require a factor between start and finish refuses a
/// password that the passkey would no longer be proved with.
#[test]
fn a_role_that_begins_to_require_a_factor_refuses_a_password_proved_passkey() {
    run_test(async {
        let account = Account::new("b674_role_between").await;
        let mut browser = signed_in(&account).await;
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let started = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        strict_role_for(&account).await;
        let (_, done) = finish(&mut browser, &started).await;
        assert_eq!(done.status, StatusCode::FORBIDDEN, "{}", done.html);
        assert_eq!(passkeys(&account).await, 1);
    });
}

/// A ceremony stored without a proof, as a server from before held it, is
/// refused.
#[test]
fn a_ceremony_stored_without_a_proof_is_refused() {
    run_test(async {
        let account = Account::new("b674_old_ceremony").await;
        let mut browser = signed_in(&account).await;
        let started = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        let id = browser.session_id().unwrap();
        let store = sessions().await;
        let mut record = store.load(&id).await.unwrap().unwrap();
        let ceremony = record.data.get_mut(REGISTRATION).unwrap();
        assert!(ceremony["proof"].is_object(), "{ceremony}");
        ceremony.as_object_mut().unwrap().remove("proof");
        store.save(&record).await.unwrap();
        let (_, done) = finish(&mut browser, &started).await;
        assert_eq!(done.status, StatusCode::FORBIDDEN, "{}", done.html);
        assert_eq!(passkeys(&account).await, 0);
    });
}

/// When the account's password counter cannot be read, the password is not
/// even looked at.
#[test]
fn a_counter_that_cannot_be_read_refuses() {
    run_test(async {
        let account = Account::new("b674_redis").await;
        let mut browser = signed_in(&account).await;
        let key = format!("rate:password:{}", account.id);
        let client = redis::Client::open(trovato_test_utils::env::redis_url()).unwrap();
        let mut redis = client.get_multiplexed_async_connection().await.unwrap();
        // Not a number: every count of it fails, as an unreachable Redis does.
        redis::cmd("SET")
            .arg(&key)
            .arg("not a number")
            .query_async::<()>(&mut redis)
            .await
            .unwrap();
        let cleanup = key.clone();
        defer_cleanup(move || async move {
            if let Ok(client) = redis::Client::open(trovato_test_utils::env::redis_url())
                && let Ok(mut redis) = client.get_multiplexed_async_connection().await
            {
                let _ = redis::cmd("DEL")
                    .arg(&cleanup)
                    .query_async::<()>(&mut redis)
                    .await;
            }
        });
        let answer = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(
            answer.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            answer.html
        );
        assert!(!answer.html.contains("options"), "{}", answer.html);
        let setup = setup_with(&mut browser, &format!("&current_password={PASSWORD}")).await;
        assert_eq!(setup.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(!has_app_setup(&account).await);
        redis::cmd("DEL")
            .arg(&key)
            .query_async::<()>(&mut redis)
            .await
            .unwrap();
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
    });
}

/// Wrong passwords and codes count in the account's limit and in the lockout a
/// sign in uses, codes in their own count too.
#[test]
fn wrong_proofs_count_in_the_limit_and_the_lockout() {
    run_test(async {
        let app = app();
        // The limit: the sixth attempt in a minute is not looked at.
        let account = Account::new("b674_limit").await;
        let mut browser = signed_in(&account).await;
        for n in 1..=5 {
            browser.ip = format!("198.51.100.{n}");
            let answer = start_with(&mut browser, json!({"current_password": "wrong"})).await;
            refused(&answer, "proof_wrong", &["password"]);
        }
        browser.ip = "198.51.100.6".into();
        let answer = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(
            answer.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            answer.html
        );

        // The lockout: five wrong passwords from one address lock it out, and
        // the right one is refused then.
        let account = Account::new("b674_lockout").await;
        let mut browser = signed_in(&account).await;
        for _ in 1..=4 {
            let answer = start_with(&mut browser, json!({"current_password": "wrong"})).await;
            refused(&answer, "proof_wrong", &["password"]);
        }
        let answer = start_with(&mut browser, json!({"current_password": "wrong"})).await;
        refused(&answer, "proof_locked", &["password"]);
        account.forget_attempts().await;
        let answer = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        refused(&answer, "proof_locked", &["password"]);
        let lockout = app.state.lockout();
        assert!(lockout.is_locked(&account.name, &browser.ip).await.unwrap());

        // Codes: the account's name and the count of its own.
        let account = Account::new("b674_code_lock").await;
        let mut browser = signed_in(&account).await;
        let factor = account.enrol().await;
        for _ in 1..=5 {
            start_with(&mut browser, json!({"code": factor.wrong()})).await;
        }
        assert!(lockout.is_locked(&account.name, &browser.ip).await.unwrap());
        // What wrong passwords left goes, as with a new password; the count of
        // wrong codes stays.
        let user = trovato_kernel::models::User::find_by_id(&app.db, account.id)
            .await
            .unwrap()
            .unwrap();
        lockout.clear_passwords(&user).await.unwrap();
        assert!(!lockout.is_locked(&account.name, &browser.ip).await.unwrap());
        account.forget_attempts().await;
        let answer = start_with(&mut browser, json!({"code": factor.code(0)})).await;
        refused(&answer, "proof_locked", &["code"]);
        assert_eq!(passkeys(&account).await, 0);
    });
}

/// A passkey of the site's old domain works nowhere here: it is not offered,
/// and an account with no other way is asked for a recent sign in.
#[test]
fn a_passkey_of_an_old_domain_is_no_proof() {
    run_test(async {
        let account = Account::new("b674_old_domain").await;
        let mut browser = signed_in(&account).await;
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let mut working = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let ids: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, credential_id FROM webauthn_credentials WHERE user_id = $1 ORDER BY created_at",
        )
        .bind(account.id)
        .fetch_all(&account.app.db)
        .await
        .unwrap();
        sqlx::query("UPDATE webauthn_credentials SET rp_id = 'old.example.invalid' WHERE id = $1")
            .bind(ids[0].0)
            .execute(&account.app.db)
            .await
            .unwrap();
        // Only the one that works is offered.
        let started =
            post_json_with_token(&mut browser, PROOF, json!({"purpose": "add_passkey"})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        let offered = started.json()["options"]["publicKey"]["allowCredentials"].clone();
        let offered: Vec<&str> = offered
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            offered,
            [ids[1].1.as_str()],
            "{started:?}",
            started = started.html
        );
        let proof = passkey_proof(&mut browser, &mut working, "add_passkey").await;
        register_with(&mut browser, json!({"passkey": proof})).await;

        // With every passkey of the old domain and no password: a recent sign in.
        sqlx::query(
            "UPDATE webauthn_credentials SET rp_id = 'old.example.invalid' WHERE user_id = $1",
        )
        .bind(account.id)
        .execute(&account.app.db)
        .await
        .unwrap();
        no_password(&account).await;
        refused(
            &post_json_with_token(&mut browser, PROOF, json!({"purpose": "add_passkey"})).await,
            "proof_required",
            &["recent_sign_in"],
        );
        register_with(&mut browser, json!({})).await;
        assert_eq!(passkeys(&account).await, 4);
    });
}

/// A session held until its account has a second factor follows the table,
/// and adds nothing to an account that got a factor meanwhile.
#[test]
fn a_held_session_follows_the_table() {
    run_test(async {
        let app = app();
        let account = Account::on(app, "b674_held", false).await;
        // The owner signed in before the role required a factor.
        let mut owner = signed_in(&account).await;
        strict_role_for(&account).await;
        let mut thief = Browser::new(app);
        thief
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to(TWO_FACTOR);
        refused(
            &start_with(&mut thief, json!({})).await,
            "proof_required",
            &["password"],
        );
        let stolen = start_with(&mut thief, json!({"current_password": PASSWORD})).await;
        assert_eq!(stolen.status, StatusCode::OK, "{}", stolen.html);
        register_with(&mut owner, json!({"current_password": PASSWORD})).await;
        // The account has a factor now: the held session adds nothing, and is
        // told as before.
        let (_, done) = finish(&mut thief, &stolen).await;
        assert_eq!(done.status, StatusCode::CONFLICT, "{}", done.html);
        assert!(done.html.contains("did not use it"), "{}", done.html);
        assert_eq!(passkeys(&account).await, 1);

        // An account held with no password: a recent sign in.
        let other = Account::on(app, "b674_held_nopass", false).await;
        strict_role_for(&other).await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&other.name, PASSWORD, "")
            .await
            .goes_to(TWO_FACTOR);
        no_password(&other).await;
        sign_in_was(&browser, Some(RECENT * 2)).await;
        refused(
            &start_with(&mut browser, json!({})).await,
            "sign_in_again",
            &["recent_sign_in"],
        );
        sign_in_was(&browser, Some(1)).await;
        register_with(&mut browser, json!({})).await;
        assert!(browser.signed_in().await);
        assert_eq!(passkeys(&other).await, 1);
    });
}

/// On a hosted site the same rule holds, with the site's own roles.
#[test]
fn on_a_hosted_site_the_same_rule_holds() {
    run_test(async {
        let app = common::own_site::host_app();
        let site = common::own_site::own_site("b674site").await;
        let account = Account::on(app, "b674_hosted", false).await;
        app.put_account_on_tenant(account.id, site.tenant).await;
        let mut browser = Browser::new(app);
        browser.host = Some(site.host.clone());
        let login = browser
            .post_json(
                "/user/login/json",
                json!({"username": account.name, "password": PASSWORD}),
            )
            .await;
        assert_eq!(login.status, StatusCode::OK, "{}", login.html);
        let proofs = start_with(&mut browser, json!({})).await;
        assert_eq!(proofs.status, StatusCode::FORBIDDEN, "{}", proofs.html);
        assert_eq!(proofs.json()["code"], "proof_required");
        let wrong = start_with(&mut browser, json!({"current_password": "wrong"})).await;
        assert_eq!(wrong.json()["code"], "proof_wrong", "{}", wrong.html);
        let right = start_with(&mut browser, json!({"current_password": PASSWORD})).await;
        assert_eq!(right.status, StatusCode::OK, "{}", right.html);
        let setup = setup_with(&mut browser, "").await;
        not_set_up(&setup);
        let setup = setup_with(&mut browser, &format!("&current_password={PASSWORD}")).await;
        set_up(&setup);
    });
}

// ---------------------------------------------------------------------------
// Setting up an app
// ---------------------------------------------------------------------------

/// The two factor setup follows the same table.
#[test]
fn an_app_is_set_up_with_the_proof_the_account_gives() {
    run_test(async {
        // A password: it, or its passkey.
        let account = Account::new("b674_app_pw").await;
        let mut browser = signed_in(&account).await;
        not_set_up(&setup_with(&mut browser, "").await);
        let wrong = setup_with(&mut browser, "&current_password=wrong").await;
        not_set_up(&wrong);
        assert!(
            wrong.html.contains("Current password is incorrect."),
            "{}",
            wrong.html
        );
        account.forget_attempts().await;
        let mut passkey = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let page = browser.get(TWO_FACTOR).await.html;
        let form = common::form_in(&page, SETUP_FORM).unwrap();
        assert!(
            form.contains(r#"data-passkey-proof="set_up_app""#),
            "{form}"
        );
        assert!(form.contains(r#"name="current_password""#), "{form}");
        // A proof for a passkey is not one for an app.
        let other = passkey_proof(&mut browser, &mut passkey, "add_passkey").await;
        not_set_up(&setup_with(&mut browser, &format!("&passkey_proof={}", encoded(&other))).await);
        let proof = passkey_proof(&mut browser, &mut passkey, "set_up_app").await;
        set_up(&setup_with(&mut browser, &format!("&passkey_proof={}", encoded(&proof))).await);

        // A passkey and no password: the passkey.
        let account = Account::new("b674_app_pk").await;
        let mut browser = signed_in(&account).await;
        let mut passkey = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        no_password(&account).await;
        let page = browser.get(TWO_FACTOR).await.html;
        let form = common::form_in(&page, SETUP_FORM).unwrap();
        assert!(!form.contains(r#"name="current_password""#), "{form}");
        assert!(form.contains(r#"data-passkey-only="true""#), "{form}");
        not_set_up(&setup_with(&mut browser, &format!("&current_password={PASSWORD}")).await);
        not_set_up(&setup_with(&mut browser, "").await);
        let proof = passkey_proof(&mut browser, &mut passkey, "set_up_app").await;
        set_up(&setup_with(&mut browser, &format!("&passkey_proof={}", encoded(&proof))).await);

        // A role that requires its passkey: the passkey, not the password.
        let account = Account::new("b674_app_role").await;
        let mut browser = signed_in(&account).await;
        let mut passkey = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        strict_role_for(&account).await;
        not_set_up(&setup_with(&mut browser, &format!("&current_password={PASSWORD}")).await);
        let proof = passkey_proof(&mut browser, &mut passkey, "set_up_app").await;
        set_up(&setup_with(&mut browser, &format!("&passkey_proof={}", encoded(&proof))).await);

        // Nothing else: a recent sign in, or the advice to sign in again.
        let account = Account::new("b674_app_none").await;
        let mut browser = signed_in(&account).await;
        no_password(&account).await;
        sign_in_was(&browser, Some(RECENT + 5)).await;
        let page = browser.get(TWO_FACTOR).await.html;
        assert!(page.contains("sign out, sign in again"), "{page}");
        let refused_setup = setup_with(&mut browser, "").await;
        not_set_up(&refused_setup);
        assert!(refused_setup.html.contains("sign out, sign in again"));
        sign_in_was(&browser, Some(5)).await;
        set_up(&setup_with(&mut browser, "").await);
    });
}

// ---------------------------------------------------------------------------
// The other ways to a proof
// ---------------------------------------------------------------------------

/// Recovery codes reset the password through `/user/recover`, so making them
/// asks for the same proof.
#[test]
fn recovery_codes_are_made_with_the_proof_the_account_gives() {
    run_test(async {
        let account = Account::new("b674_recovery").await;
        let mut browser = signed_in(&account).await;
        let path = "/user/recovery-codes/generate";
        refused(
            &post_json_with_token(&mut browser, path, json!({})).await,
            "proof_required",
            &["password"],
        );
        let made =
            post_json_with_token(&mut browser, path, json!({"current_password": PASSWORD})).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.html);
        assert!(made.json()["codes"].is_array());
        let events = account.events(REFUSED).await;
        assert_eq!(events[0]["purpose"], "recovery_codes");
    });
}

/// Linking a provider would give whoever holds the session a fresh sign in of
/// their own: it asks for the same proof.
#[test]
fn linking_a_provider_asks_for_the_proof() {
    run_test(async {
        let provider = Provider::start(false).await;
        let account = Account::new("b674_link").await;
        let mut browser = signed_in(&account).await;
        let page = browser.get("/user/linked-accounts").await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.html);
        let form = common::form_in(&page.html, "user_external_link").unwrap();
        assert!(form.contains(r#"name="current_password""#), "{form}");
        let fields = common::form_fields(&page.html, "user_external_link");
        let answer = browser
            .post(
                "/user/linked-accounts",
                format!("{fields}&action=link&choice={}", provider.key),
            )
            .await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            answer.html
        );
        let page = browser.get("/user/linked-accounts").await;
        let fields = common::form_fields(&page.html, "user_external_link");
        let answer = browser
            .post(
                "/user/linked-accounts",
                format!(
                    "{fields}&action=link&choice={}&current_password={PASSWORD}",
                    provider.key
                ),
            )
            .await;
        assert!(answer.status.is_success(), "{}", answer.html);
        let page = answer.html.replace("&#x2F;", "/");
        assert!(page.contains("/authorize?"), "{page}");
        assert_eq!(account.events(REFUSED).await[0]["purpose"], "link_provider");

        // The link form is an account form: no plugin alters it, and what a
        // form tap or an AJAX trigger is handed of it holds neither the
        // password nor the code it asks for.
        let with_app = Account::new("b674_link_app").await;
        let mut browser = signed_in(&with_app).await;
        with_app.enrol().await;
        let page = browser.get("/user/linked-accounts").await;
        let form = common::form_in(&page.html, "user_external_link").unwrap();
        assert!(form.contains(r#"name="code""#), "{form}");
        let build_id = common::input_value_in(form, "_form_build_id").unwrap();
        let state: Value =
            sqlx::query_scalar("SELECT state FROM form_state_cache WHERE form_build_id = $1")
                .bind(&build_id)
                .fetch_one(&with_app.app.db)
                .await
                .unwrap();
        assert_eq!(state["form_id"], "user_external_link", "{state}");
        let heard = state["rendered_fields"].as_array().unwrap();
        for secret in ["code", "current_password", "passkey_proof"] {
            assert!(!heard.contains(&json!(secret)), "{secret}: {state}");
        }
    });
}

/// An open session sets no password on an account without one, removes none
/// it may not lose, and changes no mail address without the password.
#[test]
fn the_password_and_the_mail_address_stay_out_of_an_open_sessions_reach() {
    run_test(async {
        // No password to give: none can be set.
        let account = Account::new("b674_set_pw").await;
        let mut browser = signed_in(&account).await;
        no_password(&account).await;
        let page = browser.get("/user/profile").await.html;
        let fields = common::form_fields(&page, "user_password_change");
        browser
            .post(
                "/user/password",
                format!("{fields}&current_password=&new_password=Another-pass-1234&confirm_password=Another-pass-1234"),
            )
            .await;
        let pass: String = sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&account.app.db)
            .await
            .unwrap();
        assert_eq!(pass, "");

        // A password without a passkey stays.
        let account = Account::new("b674_rm_pw").await;
        let mut browser = signed_in(&account).await;
        let removed = post_json_with_token(&mut browser, "/user/password/remove", json!({})).await;
        assert_eq!(removed.status, StatusCode::CONFLICT, "{}", removed.html);

        // A mail address changes only with the password.
        let page = browser.get("/user/profile").await.html;
        let fields = common::form_fields(&page, "user_profile_form");
        let taken = format!("{}@elsewhere.invalid", account.name);
        let answer = browser
            .post(
                "/user/profile",
                format!(
                    "{fields}&name={}&mail={}",
                    account.name,
                    urlencoding::encode(&taken)
                ),
            )
            .await;
        assert!(
            answer
                .html
                .contains("Current password is required to change your username or email."),
            "{}",
            answer.html
        );
        let pending: Option<Value> =
            sqlx::query_scalar("SELECT data->'pending_email' FROM users WHERE id = $1")
                .bind(account.id)
                .fetch_one(&account.app.db)
                .await
                .unwrap();
        assert!(pending.as_ref().is_none_or(Value::is_null), "{pending:?}");
    });
}

/// The ids of `account`'s passkeys, oldest first.
async fn passkey_ids(account: &Account) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM webauthn_credentials WHERE user_id = $1 ORDER BY created_at")
        .bind(account.id)
        .fetch_all(&account.app.db)
        .await
        .unwrap()
}

/// Remove the passkey `id` from the account `browser` is signed in to.
async fn revoke(browser: &mut Browser, id: Uuid) -> Answer {
    post_json_with_token(browser, &format!("/user/passkeys/{id}/revoke"), json!({})).await
}

/// A session that removes the password, and then the passkeys, has left the
/// account with nothing but a recent sign in to prove it with, and it is no
/// longer one: each removal forgets when the session signed in.
#[test]
fn removing_the_password_and_the_passkeys_is_no_way_to_a_recent_sign_in() {
    run_test(async {
        let account = Account::new("b674_strip").await;
        let mut browser = signed_in(&account).await;
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        // Recovery codes are the path that lets the password go.
        let made = post_json_with_token(
            &mut browser,
            "/user/recovery-codes/generate",
            json!({"current_password": PASSWORD}),
        )
        .await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.html);
        let removed = post_json_with_token(&mut browser, "/user/password/remove", json!({})).await;
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.html);
        assert!(!browser.record().await.contains_key(SIGNED_IN_AT));

        // Even had the session signed in a moment before, removing the
        // passkey forgets it.
        sign_in_was(&browser, Some(0)).await;
        let id = passkey_ids(&account).await[0];
        let revoked = revoke(&mut browser, id).await;
        assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.html);
        assert_eq!(passkeys(&account).await, 0);
        assert!(!browser.record().await.contains_key(SIGNED_IN_AT));

        refused(
            &start_with(&mut browser, json!({})).await,
            "sign_in_again",
            &["recent_sign_in"],
        );
        not_set_up(&setup_with(&mut browser, "").await);
        assert!(!has_app_setup(&account).await);
        assert_eq!(passkeys(&account).await, 0);
    });
}

/// The password is checked against the hash read with the rest of the
/// account, not against a copy of the account loaded earlier: once the
/// password has changed, the old one proves nothing, even where the account
/// is still cached with it.
#[test]
fn a_password_changed_behind_a_cached_account_proves_only_the_new_one() {
    run_test(async {
        const NEW: &str = "Another-b674-pass-1234";
        let account = Account::new("b674_stale").await;
        let mut browser = signed_in(&account).await;
        // An account whose hash is that of the new password.
        let donor = common::username("b674_donor");
        account
            .app
            .create_test_user(&donor, NEW, &format!("{donor}@test.local"))
            .await;
        let donor_id = common::user_id_of(account.app, &donor).await;
        let db = account.app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(donor_id)
                .execute(&db)
                .await;
        });
        // Cached with the old hash (creating the donor cleared the cache),
        // and then changed behind the cache.
        account
            .app
            .state
            .users()
            .find_by_id(account.id)
            .await
            .unwrap();
        sqlx::query("UPDATE users SET pass = (SELECT pass FROM users WHERE id = $2) WHERE id = $1")
            .bind(account.id)
            .bind(donor_id)
            .execute(&account.app.db)
            .await
            .unwrap();

        refused(
            &start_with(&mut browser, json!({"current_password": PASSWORD})).await,
            "proof_wrong",
            &["password"],
        );
        account.forget_attempts().await;
        register_with(&mut browser, json!({"current_password": NEW})).await;
        assert_eq!(passkeys(&account).await, 1);
    });
}

/// With an app on, a setup is refused before anything is stored, whatever is
/// posted: no new secret, and the confirmed one untouched.
#[test]
fn a_setup_with_an_app_on_stores_nothing() {
    run_test(async {
        let account = Account::new("b674_setup_on").await;
        let mut browser = signed_in(&account).await;
        // The form is drawn before the app is turned on, and sent after.
        let page = browser.get(TWO_FACTOR).await;
        let fields = common::form_fields(&page.html, SETUP_FORM);
        account.enrol().await;
        let before: Vec<u8> = sqlx::query_scalar("SELECT secret FROM user_totp WHERE user_id = $1")
            .bind(account.id)
            .fetch_one(&account.app.db)
            .await
            .unwrap();
        let answer = browser
            .post(SETUP, format!("{fields}&current_password={PASSWORD}"))
            .await;
        assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.html);
        assert!(!answer.html.contains("two-factor-key"), "{}", answer.html);
        let after: Vec<(Vec<u8>, bool)> = sqlx::query_as(
            "SELECT secret, confirmed_at IS NOT NULL FROM user_totp WHERE user_id = $1",
        )
        .bind(account.id)
        .fetch_all(&account.app.db)
        .await
        .unwrap();
        assert_eq!(after, vec![(before, true)]);
    });
}

/// One passkey assertion proves one start: of two sent at once, each with a
/// CSRF token of its own, one is refused.
#[test]
fn one_passkey_assertion_proves_one_of_two_starts_at_once() {
    run_test(async {
        let account = Account::new("b674_assert_once").await;
        let mut browser = signed_in(&account).await;
        let mut passkey = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let proof = passkey_proof(&mut browser, &mut passkey, "add_passkey").await;
        let (mut a, mut b) = (browser.clone(), browser.clone());
        let (ta, tb) = (page_token(&mut a).await, page_token(&mut b).await);
        let body = json!({"passkey": proof});
        let (ra, rb) = tokio::join!(
            a.send(json_request(START, &ta, &body)),
            b.send(json_request(START, &tb, &body)),
        );
        let ok = [&ra, &rb]
            .iter()
            .filter(|r| r.status == StatusCode::OK)
            .count();
        assert_eq!(ok, 1, "{} / {}", ra.html, rb.html);
        assert!(
            [&ra, &rb].iter().any(|r| r.json()["code"] == "proof_wrong"),
            "{} / {}",
            ra.html,
            rb.html
        );
    });
}

/// The proof recorded at the start names what gave it: a passkey removed, or
/// an app replaced, before the finish refuses the passkey even though the
/// account still has another of the same kind.
#[test]
fn the_passkey_or_app_that_proved_must_still_be_there_at_the_finish() {
    run_test(async {
        let account = Account::new("b674_same_one").await;
        let mut browser = signed_in(&account).await;
        let mut first = register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let proof = passkey_proof(&mut browser, &mut first, "add_passkey").await;
        let started = start_with(&mut browser, json!({"passkey": proof})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        let first_id = passkey_ids(&account).await[0];
        assert_eq!(revoke(&mut browser, first_id).await.status, StatusCode::OK);
        let (_, done) = finish(&mut browser, &started).await;
        assert_eq!(done.status, StatusCode::FORBIDDEN, "{}", done.html);
        assert_eq!(done.json()["code"], "proof_no_longer_accepted");
        assert_eq!(passkeys(&account).await, 1);

        let factor = account.enrol().await;
        let started = start_with(&mut browser, json!({"code": factor.code(0)})).await;
        assert_eq!(started.status, StatusCode::OK, "{}", started.html);
        // Another app in its place: a new sealed secret.
        account
            .sql("UPDATE user_totp SET secret = secret || '\\x00'::bytea WHERE user_id = $1")
            .await;
        let (_, done) = finish(&mut browser, &started).await;
        assert_eq!(done.status, StatusCode::FORBIDDEN, "{}", done.html);
        assert_eq!(done.json()["code"], "proof_no_longer_accepted");
        assert_eq!(passkeys(&account).await, 1);
    });
}

/// Asking for a passkey proof on an account that may not give one is refused
/// as every other proof is: a security event with the reason and the purpose.
#[test]
fn a_passkey_proof_an_account_may_not_give_is_a_security_event() {
    run_test(async {
        let account = Account::new("b674_proof_start").await;
        let mut browser = signed_in(&account).await;
        refused(
            &post_json_with_token(&mut browser, PROOF, json!({"purpose": "set_up_app"})).await,
            "proof_required",
            &["password"],
        );
        let events = account.events(REFUSED).await;
        let event = events.last().unwrap();
        assert_eq!(event["reason"], "proof_required", "{event}");
        assert_eq!(event["purpose"], "set_up_app", "{event}");
        assert_eq!(event["proof"], "passkey", "{event}");
    });
}

// ---------------------------------------------------------------------------
// Nothing typed is kept
// ---------------------------------------------------------------------------

/// Everything logged by this test binary, at every level, while `on` is set:
/// the one test that reads it turns it off when it is done, and nothing more
/// is kept for the rest of the binary.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>, Arc<std::sync::atomic::AtomicBool>);

impl Captured {
    fn on(&self, on: bool) {
        self.1.store(on, std::sync::atomic::Ordering::SeqCst);
        if !on {
            *self.0.lock().unwrap() = Vec::new();
        }
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.1.load(std::sync::atomic::Ordering::SeqCst) {
            self.0.lock().unwrap().extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The typed password and code are in no log line and no security event, and
/// the setup's form state holds neither.
#[test]
fn a_typed_password_or_code_is_kept_nowhere() {
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("one subscriber per test binary");
    logs.on(true);
    let capture = logs.clone();
    run_test(async move {
        let provider = Provider::start(false).await;
        let account = Account::new("b674_leak").await;
        let mut browser = signed_in(&account).await;
        let wrong_password = format!("Wrong-{}", Uuid::new_v4().simple());
        start_with(&mut browser, json!({"current_password": wrong_password})).await;
        setup_with(&mut browser, &format!("&current_password={wrong_password}")).await;
        let page = browser.get("/user/linked-accounts").await;
        let fields = common::form_fields(&page.html, "user_external_link");
        let linked = browser
            .post(
                "/user/linked-accounts",
                format!(
                    "{fields}&action=link&choice={}&current_password={wrong_password}",
                    provider.key
                ),
            )
            .await;
        assert_eq!(linked.status, StatusCode::UNPROCESSABLE_ENTITY);
        account.forget_attempts().await;
        register_with(&mut browser, json!({"current_password": PASSWORD})).await;
        let factor = account.enrol().await;
        let wrong_code = factor.wrong();
        start_with(&mut browser, json!({"code": wrong_code})).await;
        let right_code = factor.code(0);
        register_with(&mut browser, json!({"code": right_code})).await;
        let recovery = factor.recovery[1].clone();
        register_with(&mut browser, json!({"code": recovery})).await;

        let events: Vec<String> =
            sqlx::query_scalar("SELECT details::text FROM security_audit_log WHERE user_id = $1")
                .bind(account.id)
                .fetch_all(&account.app.db)
                .await
                .unwrap();
        assert!(events.iter().any(|e| e.contains("wrong_password")));
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT state::text FROM form_state_cache WHERE state::text LIKE $1",
        )
        .bind(format!("%{wrong_password}%"))
        .fetch_all(&account.app.db)
        .await
        .unwrap();
        assert!(states.is_empty(), "{states:?}");
        let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
        assert!(
            logged.contains(&account.id.to_string()),
            "the capture saw the account's lines"
        );
        for secret in [
            wrong_password.as_str(),
            PASSWORD,
            recovery.as_str(),
            &recovery.replace('-', ""),
        ] {
            assert!(!logged.contains(secret), "{secret} is in the log");
            for event in &events {
                assert!(!event.contains(secret), "{secret} is in {event}");
            }
        }
        for code in [&wrong_code, &right_code] {
            for name in ["code=", "code: ", "code\":\""] {
                let at = format!("{name}{code}");
                assert!(!logged.contains(&at), "{at} is in the log");
                for event in &events {
                    assert!(!event.contains(code.as_str()), "{code} is in {event}");
                }
            }
        }
    });
    capture.on(false);
}
