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
//! Requires Postgres + Redis; runs in CI.

mod common;
#[path = "second_factor_people/mod.rs"]
mod people;

use axum::http::StatusCode;
use common::run_test;
use people::*;
use serde_json::{Value, json};

const START: &str = "/user/webauthn/register/start";
const SETUP: &str = "/user/two-factor/setup";
const SETUP_FORM: &str = "user_two_factor_setup";
/// The session value that says when the session signed in.
const SIGNED_IN_AT: &str = "signed_in_at";

/// A browser signed in to `account` with its password.
async fn signed_in(account: &Account) -> Browser {
    let mut browser = Browser::new(account.app);
    browser
        .sign_in(&account.name, PASSWORD, "")
        .await
        .goes_to("/");
    browser
}

/// The page's CSRF token, from the passkeys page.
async fn token(browser: &mut Browser) -> String {
    let page = browser.get("/user/passkeys").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let marker = r#"name="csrf-token" content=""#;
    let from = page.html.find(marker).unwrap() + marker.len();
    page.html[from..].split('"').next().unwrap().to_string()
}

/// Ask for a registration challenge with `body` as the proof.
async fn start_with(browser: &mut Browser, body: Value) -> Answer {
    let token = token(browser).await;
    browser
        .send(
            axum::http::Request::post(START)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .header(axum::http::header::ACCEPT, "application/json")
                .header("x-csrf-token", token)
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
}

/// Make the session's sign in `ago` seconds old, or of a time it never
/// recorded when `None`.
async fn sign_in_was(browser: &Browser, ago: Option<i64>) {
    use tower_sessions::session_store::SessionStore;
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

async fn has_app_setup(account: &Account) -> bool {
    trovato_kernel::models::UserTotp::find(&account.app.db, account.id)
        .await
        .unwrap()
        .is_some()
}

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
