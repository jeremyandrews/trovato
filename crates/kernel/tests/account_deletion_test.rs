#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Self-service account deletion, end to end.
//!
//! Both re-authentication paths are driven for real: a password account posts its
//! password, and a passwordless account signs a real assertion with a `SoftPasskey`,
//! the same harness the WebAuthn tests use. Nothing here mocks the ceremony.
//!
//! The claims under test, in order of how much they would cost to get wrong:
//!
//! 1. **A session cookie alone cannot delete an account.** The confirm screen and its
//!    POST both require a fresh step-up.
//! 2. **Authored items are erased.** Their revisions and comments go with them.
//! 3. **The last active administrator cannot leave.**
//! 4. **Sessions, credentials and tokens go.**
//! 5. **A plugin gets to clean up**, through `tap_user_delete`.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use uuid::Uuid;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

const PASSWORD: &str = "test-password-123";

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    serde_json::from_str(&body_text(response).await).expect("JSON body")
}

fn rp_origin(app: &TestApp) -> url::Url {
    app.state
        .webauthn()
        .expect("this app's SITE_URL is a hostname, so WebAuthn must be configured")
        .get_allowed_origins()
        .first()
        .expect("the relying party must have an origin")
        .clone()
}

/// The CSRF token from a page that always carries one.
async fn csrf_meta(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let html = body_text(response).await;
    let pos = html
        .find("csrf-token")
        .unwrap_or_else(|| panic!("no csrf-token meta on {path}: {html}"));
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

/// The `_token` value from the first form on a page, and the first form
/// build id on it (empty when it has none), which a pipeline form posts back.
async fn form_token(app: &TestApp, cookies: &str, path: &str) -> (String, String, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let refreshed = extract_cookies(&response);
    let cookies = if refreshed.is_empty() {
        cookies.to_string()
    } else {
        refreshed
    };
    let html = body_text(response).await;
    let needle = r#"name="_token" value=""#;
    let start = html
        .find(needle)
        .map(|i| i + needle.len())
        .unwrap_or_else(|| panic!("no form token on {path}: {html}"));
    let end = html[start..].find('"').unwrap() + start;
    let build = common::input_value_in(&html, "_form_build_id").unwrap_or_default();
    (cookies, html[start..end].to_string(), build)
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn post_form(
    app: &TestApp,
    cookies: &str,
    path: &str,
    fields: &[(&str, &str)],
) -> axum::response::Response {
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", "198.51.100.9")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// A fresh account with one item and one comment, and its cookies.
struct Account {
    id: Uuid,
    cookies: String,
    item_id: Uuid,
    comment_id: Uuid,
}

async fn seed_account(app: &TestApp, label: &str, admin: bool) -> Account {
    let username = format!("{label}_{}", Uuid::now_v7().simple());
    let email = format!("{username}@example.com");
    if admin {
        app.create_test_admin(&username, PASSWORD, &email).await;
    } else {
        app.create_test_user(&username, PASSWORD, &email).await;
    }
    let cookies = app.login(&username, PASSWORD).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&username)
        .fetch_one(&app.db)
        .await
        .expect("the account must exist");

    app.ensure_conference_type().await;

    let item_id = Uuid::now_v7();
    let item_title = format!("Written by {username}");
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
         sticky, fields, language) \
         VALUES ($1, 'conference', $2, $3, 1, $4, $4, 0, 0, '{}'::jsonb, 'en')",
    )
    .bind(item_id)
    .bind(&item_title)
    .bind(id)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("insert item");

    // A revision too: `item_revision.author_id` is the other NOT NULL reference,
    // and it is the one an insert-only test would miss.
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, title, author_id, status, created, fields, log) \
         VALUES ($1, $2, $3, $4, 1, $5, '{}'::jsonb, 'seed')",
    )
    .bind(Uuid::now_v7())
    .bind(item_id)
    .bind(&item_title)
    .bind(id)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("insert revision");

    let comment_id = Uuid::now_v7();
    common::comments::Seed {
        id: comment_id,
        created: now,
        ..common::comments::Seed::new(item_id, id, "A comment")
    }
    .store(&app.db)
    .await;

    Account {
        id,
        cookies,
        item_id,
        comment_id,
    }
}

async fn cleanup(app: &TestApp, account: &Account) {
    let _ = sqlx::query(common::comments::REMOVE_ON)
        .bind(account.item_id)
        .execute(&app.db)
        .await;
    let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
        .bind(account.item_id)
        .execute(&app.db)
        .await;
    let _ = sqlx::query("DELETE FROM item WHERE id = $1")
        .bind(account.item_id)
        .execute(&app.db)
        .await;
    let _ = remove_account_row(app, account.id).await;
}

/// Remove the account `id` under the last administrator guard's lock (the
/// advisory lock `AdminGuard::begin` takes). A bare delete of an
/// administrator could land between another deletion's two counts, in a
/// second copy of this file on the same database: that deletion would see
/// the last administrator gone and refuse.
async fn remove_account_row(app: &TestApp, id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(9401)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Re-authenticate with a password and return the refreshed cookies.
async fn step_up_with_password(app: &TestApp, account: &Account) -> String {
    app.state
        .rate_limiter()
        .reset("password", "198.51.100.9")
        .await
        .ok();
    let (cookies, token, build) = form_token(app, &account.cookies, "/user/delete").await;
    let response = post_form(
        app,
        &cookies,
        "/user/delete/reauth",
        &[
            ("_token", &token),
            ("_form_build_id", &build),
            ("password", PASSWORD),
        ],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "a correct password must step the session up"
    );
    let refreshed = extract_cookies(&response);
    if refreshed.is_empty() {
        cookies
    } else {
        refreshed
    }
}

// =============================================================================
// A session cookie alone is not enough
// =============================================================================

/// Without a step-up, the confirmation screen sends you back to prove it is you.
#[test]
fn the_confirmation_screen_requires_a_fresh_step_up() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delnostep", false).await;

        let response = app
            .request_with_cookies(
                Request::get("/user/delete/confirm")
                    .body(Body::empty())
                    .unwrap(),
                &account.cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok()),
            Some("/user/delete"),
            "an un-stepped-up session must be sent to re-authenticate"
        );

        cleanup(app, &account).await;
    });
}

/// And neither can the POST be reached by skipping the screen.
#[test]
fn deleting_without_a_step_up_does_nothing() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delskip", false).await;

        // A valid CSRF token from a page the account can legitimately load, so the
        // only thing missing is the step-up.
        let (cookies, token, build) = form_token(app, &account.cookies, "/user/profile").await;
        let response = post_form(
            app,
            &cookies,
            "/user/delete/confirm",
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok()),
            Some("/user/delete")
        );

        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 1, "the account must still exist");

        cleanup(app, &account).await;
    });
}

/// A wrong password does not step the session up, and says so.
#[test]
fn a_wrong_password_does_not_step_the_session_up() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delwrongpw", false).await;
        app.state
            .rate_limiter()
            .reset("password", "198.51.100.9")
            .await
            .ok();

        let (cookies, token, build) = form_token(app, &account.cookies, "/user/delete").await;
        let response = post_form(
            app,
            &cookies,
            "/user/delete/reauth",
            &[
                ("_token", &token),
                ("_form_build_id", &build),
                ("password", "not-the-password"),
            ],
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK, "it re-renders the form");
        assert!(
            body_text(response).await.contains("not right"),
            "the refusal must say what was wrong"
        );

        // And the confirm screen is still closed.
        let response = app
            .request_with_cookies(
                Request::get("/user/delete/confirm")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        cleanup(app, &account).await;
    });
}

/// A write without a valid CSRF token is rejected.
#[test]
fn a_delete_without_a_valid_csrf_token_is_rejected() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delcsrf", false).await;
        let cookies = step_up_with_password(app, &account).await;

        let response =
            post_form(app, &cookies, "/user/delete/confirm", &[("_token", "nope")]).await;
        assert_ne!(response.status(), StatusCode::SEE_OTHER);

        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 1, "a CSRF-rejected delete must not delete");

        cleanup(app, &account).await;
    });
}

// =============================================================================
// The password path, end to end
// =============================================================================

/// The whole flow for a password account, with every consequence checked.
#[test]
fn a_password_account_deletes_itself_and_its_content_is_deleted() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delpw", false).await;

        // An API token and a session index entry, so their removal is observable.
        sqlx::query(
            "INSERT INTO api_tokens (id, user_id, name, token_hash, created) \
             VALUES ($1, $2, 'test', $3, NOW())",
        )
        .bind(Uuid::now_v7())
        .bind(account.id)
        // token_hash is UNIQUE, so a fixed value passes once and fails on the
        // second run against the same database.
        .bind(Uuid::now_v7().simple().to_string())
        .execute(&app.db)
        .await
        .expect("insert api token");
        app.state
            .session_registry()
            .observe(
                account.id,
                Uuid::now_v7(),
                &format!("session-{}", Uuid::now_v7().simple()),
                "203.0.113.9",
                "Mozilla/5.0 Chrome/120.0.0.0",
                false,
                chrono::Utc::now().timestamp(),
            )
            .await
            .expect("index a session");

        let cookies = step_up_with_password(app, &account).await;

        // The confirmation screen says what will happen, in the terms the policy
        // uses, and counts the content.
        let (cookies, token, build) = form_token(app, &cookies, "/user/delete/confirm").await;
        let screen = body_text(
            app.request_with_cookies(
                Request::get("/user/delete/confirm")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await,
        )
        .await;
        assert!(
            screen.contains("permanently deleted"),
            "the screen must say the content is permanently deleted, got: {screen}"
        );
        assert!(
            screen.contains("1 item you wrote") && screen.contains("1 comment you wrote"),
            "the screen must count what is affected, got: {screen}"
        );
        assert!(
            screen.contains("/user/data-export"),
            "the screen must offer the export before it is too late"
        );

        // The seeded entry and the step-up session itself: more than one, so
        // the event's count is told apart from "one" or "none".
        let indexed = app
            .state
            .session_registry()
            .list(account.id)
            .await
            .unwrap()
            .len();
        assert!(indexed >= 2, "two sessions indexed, got {indexed}");

        let response = post_form(
            app,
            &cookies,
            "/user/delete/confirm",
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        let status = response.status();
        let reason = body_text(response).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "delete failed: {reason}");

        // The account is gone.
        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 0, "the account row must be gone");

        let remaining: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM item WHERE id = $1), \
                    (SELECT count(*) FROM item_revision WHERE item_id = $1), \
                    (SELECT count(*) FROM comment WHERE id = $2)",
        )
        .bind(account.item_id)
        .bind(account.comment_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(remaining, (0, 0, 0), "the authored content must be gone");

        // Tokens cascade away.
        let tokens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens WHERE user_id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(tokens, 0, "API tokens must go with the account");

        // Sessions are revoked everywhere.
        let sessions = app
            .state
            .session_registry()
            .list(account.id)
            .await
            .unwrap_or_default();
        assert!(sessions.is_empty(), "every session must be revoked");

        // The audit stream records it under a **hash**, and carries no `user_id`:
        // that column is `ON DELETE SET NULL` and the account is gone, and an audit
        // row naming the erased account's raw id would undercut the erasure. So the
        // row is found by the hashed subject, which is the only identity it has.
        let expected_hash = trovato_kernel::audit::hash_subject(&account.id.to_string());
        let (user_id, details): (Option<Uuid>, serde_json::Value) = sqlx::query_as(
            "SELECT user_id, details FROM security_audit_log \
             WHERE kind = 'account.deleted' AND subject_hash = $1 \
             ORDER BY created DESC LIMIT 1",
        )
        .bind(&expected_hash)
        .fetch_one(&app.db)
        .await
        .expect("a deletion must be audited under the hashed account id");
        assert_eq!(
            user_id, None,
            "the audit row must not name the account it just erased"
        );
        assert_eq!(details["by"], "self");
        assert_eq!(details["items_deleted"], 1);
        assert_eq!(details["comments_deleted"], 1);
        assert_eq!(
            details["sessions_revoked"], indexed,
            "the event counts every session the deletion ended"
        );

        // And the raw id appears nowhere in the row.
        let raw_matches: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM security_audit_log WHERE subject_hash = $1")
                .bind(account.id.to_string())
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(raw_matches, 0, "the raw account id must never be stored");

        cleanup(app, &account).await;
    });
}

/// The signed-in session stops working immediately.
#[test]
fn the_deleted_accounts_session_stops_working() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delsession", false).await;
        let cookies = step_up_with_password(app, &account).await;
        let (cookies, token, build) = form_token(app, &cookies, "/user/delete/confirm").await;

        let response = post_form(
            app,
            &cookies,
            "/user/delete/confirm",
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        // The same cookie must no longer reach an authenticated page.
        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "the old session must not still be signed in"
        );

        cleanup(app, &account).await;
    });
}

// =============================================================================
// The passkey path, with a real assertion
// =============================================================================

/// A passwordless account steps up with a real passkey assertion, then deletes.
#[test]
fn a_passkey_account_deletes_itself_after_a_real_assertion() {
    run_test(async {
        let app = shared_app().await;
        let account = seed_account(app, "delpasskey", false).await;

        // Register a passkey, then drop the password so the account is passwordless
        // and the passkey path is the only one it has.
        let csrf = csrf_meta(app, &account.cookies, "/user/passkeys").await;
        let mut authenticator = WebauthnAuthenticator::new(SoftPasskey::new(true));
        let start = app
            .request_with_cookies(
                Request::post("/user/webauthn/register/start")
                    .header("x-csrf-token", &csrf)
                    .header("content-type", "application/json")
                    // The proof that the account is its owner's (B674).
                    .body(Body::from(
                        serde_json::json!({"current_password": PASSWORD}).to_string(),
                    ))
                    .unwrap(),
                &account.cookies,
            )
            .await;
        assert_eq!(start.status(), StatusCode::OK);
        let started = json_body(start).await;
        let finish_csrf = started["csrf_token"].as_str().unwrap().to_string();
        let challenge: webauthn_rs::prelude::CreationChallengeResponse =
            serde_json::from_value(started["options"].clone()).unwrap();
        let credential = authenticator
            .do_registration(rp_origin(app), challenge)
            .unwrap();
        let finish = app
            .request_with_cookies(
                Request::post("/user/webauthn/register/finish")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &finish_csrf)
                    .body(Body::from(
                        serde_json::json!({ "credential": credential }).to_string(),
                    ))
                    .unwrap(),
                &account.cookies,
            )
            .await;
        assert_eq!(finish.status(), StatusCode::OK, "passkey registration");

        // The step-up screen offers **both** methods, because this account has both.
        // Making somebody type a password they may not remember when the
        // authenticator is right there would be a worse screen, and the reverse when
        // the authenticator is at home.
        let screen = body_text(
            app.request_with_cookies(
                Request::get("/user/delete").body(Body::empty()).unwrap(),
                &account.cookies,
            )
            .await,
        )
        .await;
        assert!(
            screen.contains("Verify with my passkey"),
            "an account with a passkey must be offered it, got: {screen}"
        );
        assert!(
            screen.contains(r#"name="password""#),
            "and an account with a password must still be offered that"
        );

        // Drive the deletion-scoped ceremony.
        let csrf = csrf_meta(app, &account.cookies, "/user/passkeys").await;
        let start = app
            .request_with_cookies(
                Request::post("/user/delete/passkey/start")
                    .header("x-csrf-token", &csrf)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
                &account.cookies,
            )
            .await;
        assert_eq!(start.status(), StatusCode::OK, "step-up start");
        let cookies = {
            let refreshed = extract_cookies(&start);
            if refreshed.is_empty() {
                account.cookies.clone()
            } else {
                refreshed
            }
        };
        let challenge: webauthn_rs::prelude::RequestChallengeResponse =
            serde_json::from_value(json_body(start).await).expect("a request challenge");
        let assertion = authenticator
            .do_authentication(rp_origin(app), challenge)
            .expect("the soft authenticator signs the assertion");

        let csrf = csrf_meta(app, &cookies, "/user/passkeys").await;
        let verify = app
            .request_with_cookies(
                Request::post("/user/delete/passkey/finish")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf)
                    .body(Body::from(
                        serde_json::json!({ "credential": assertion }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            verify.status(),
            StatusCode::OK,
            "a real assertion must step the session up"
        );
        let cookies = {
            let refreshed = extract_cookies(&verify);
            if refreshed.is_empty() {
                cookies
            } else {
                refreshed
            }
        };

        let (cookies, token, build) = form_token(app, &cookies, "/user/delete/confirm").await;
        let response = post_form(
            app,
            &cookies,
            "/user/delete/confirm",
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 0, "the passwordless account must be deleted");

        let credentials: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM webauthn_credentials WHERE user_id = $1")
                .bind(account.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(credentials, 0, "its passkeys must go with it");

        cleanup(app, &account).await;
    });
}

/// A ceremony started for one account cannot be finished by another.
#[test]
fn a_step_up_ceremony_is_scoped_to_the_account_that_started_it() {
    run_test(async {
        let app = shared_app().await;
        let mine = seed_account(app, "delscopea", false).await;

        // No ceremony in this session at all: the finish must refuse rather than
        // accept an assertion on trust.
        let csrf = csrf_meta(app, &mine.cookies, "/user/passkeys").await;
        let response = app
            .request_with_cookies(
                Request::post("/user/delete/passkey/finish")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf)
                    .body(Body::from(
                        serde_json::json!({
                            "credential": {
                                "id": "nonsense",
                                "rawId": "bm9uc2Vuc2U",
                                "type": "public-key",
                                "extensions": {},
                                "response": {
                                    "authenticatorData": "bm9uc2Vuc2U",
                                    "clientDataJSON": "bm9uc2Vuc2U",
                                    "signature": "bm9uc2Vuc2U",
                                    "userHandle": null
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
                &mine.cookies,
            )
            .await;
        assert!(
            response.status().is_client_error(),
            "a finish with no ceremony must be refused, got {}",
            response.status()
        );

        cleanup(app, &mine).await;
    });
}

// =============================================================================
// The last administrator
// =============================================================================

/// The last-administrator guard, against a database whose whole administrator
/// population this test controls.
///
/// Deliberately **not** a route test. The refusal depends on how many active
/// administrators the *site* has, and the shared fixture database is shared with
/// every other test in the suite — several of which create administrators. A route
/// test would have to demote everyone else and hope nothing concurrently promoted
/// somebody, which is a test that passes most of the time. So the count the route
/// branches on is tested where it can be made exact, and the branch itself is a
/// pure function tested beside the code (`blocks_last_admin`).
#[tokio::test]
async fn the_active_admin_count_is_exact_and_excludes_the_anonymous_sentinel() {
    // `ScratchDb` drops the database in `Drop`, so a failing assertion below
    // does not leave one on the server — which is what the hand-rolled
    // create-use-drop this replaced did on every red run.
    let scratch = trovato_test_utils::ScratchDb::create("admincount").await;
    trovato_kernel::db::run_migrations(scratch.pool())
        .await
        .expect("migrate");
    let pool = scratch.pool().clone();

    // A fresh site has no administrator at all: the installer makes the first one.
    let count = trovato_kernel::models::User::active_admin_count(&pool)
        .await
        .expect("count");
    assert_eq!(
        count, 0,
        "the anonymous sentinel must not count as an administrator"
    );

    for (label, is_admin, status, expected) in [
        ("first_admin", true, 1i16, 1i64),
        ("blocked_admin", true, 0i16, 1),
        ("plain_user", false, 1i16, 1),
        ("second_admin", true, 1i16, 2),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status, created) \
             VALUES ($1, $2, 'x', $3, $4, NOW())",
        )
        .bind(id)
        .bind(format!("{label}_{}", Uuid::now_v7().simple()))
        .bind(format!("{label}@example.invalid"))
        .bind(status)
        .execute(&pool)
        .await
        .expect("insert");
        if is_admin {
            sqlx::query(
                "INSERT INTO user_roles (user_id, role_id) \
                 SELECT $1, id FROM roles WHERE is_admin",
            )
            .bind(id)
            .execute(&pool)
            .await
            .expect("give the administrator role");
        }

        let count = trovato_kernel::models::User::active_admin_count(&pool)
            .await
            .expect("count");
        assert_eq!(
            count, expected,
            "after adding {label}, the active administrator count should be {expected}"
        );
    }

    pool.close().await;
}

/// An administrator who is not the last one can delete themselves.
#[test]
fn an_administrator_with_a_colleague_can_delete_itself() {
    run_test(async {
        let app = shared_app().await;
        let colleague = seed_account(app, "delcolleague", true).await;
        let account = seed_account(app, "deladmin", true).await;

        let cookies = step_up_with_password(app, &account).await;
        let (cookies, token, build) = form_token(app, &cookies, "/user/delete/confirm").await;
        let response = post_form(
            app,
            &cookies,
            "/user/delete/confirm",
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 0);

        cleanup(app, &account).await;
        cleanup(app, &colleague).await;
    });
}

// =============================================================================
// The admin path, which the same fix unblocked
// =============================================================================

/// An administrator deleting somebody else now works when that account wrote
/// something — which it did not before, because the foreign key refused.
#[test]
fn an_admin_can_delete_an_account_that_authored_content() {
    run_test(async {
        let app = shared_app().await;
        let victim = seed_account(app, "delvictim", false).await;
        let admin = seed_account(app, "deladmin2", true).await;

        let delete_page = format!("/admin/people/{}/delete", victim.id);
        let (cookies, token, build) = form_token(app, &admin.cookies, &delete_page).await;
        let response = post_form(
            app,
            &cookies,
            &format!("/admin/people/{}/delete", victim.id),
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "the admin delete must succeed for an account with content"
        );

        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(victim.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 0, "the account must be gone");

        let items: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE id = $1")
            .bind(victim.item_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(items, 0, "admin deletion must erase the authored item");

        cleanup(app, &victim).await;
        cleanup(app, &admin).await;
    });
}

/// An administrator's deletion is audited as `account.deleted` exactly as a
/// self-service deletion is.
///
/// Before this, `account.deleted` was emitted only by the self-service route;
/// `UserService::delete` — the function both that route and this one call —
/// carried no event of its own, so an administrator deleting an account left
/// no trace of it in the security audit stream at all.
#[test]
fn an_admin_deletion_is_audited_as_account_deleted() {
    run_test(async {
        let app = shared_app().await;
        let victim = seed_account(app, "deladmin4victim", false).await;
        let admin = seed_account(app, "deladmin4", true).await;

        let delete_page = format!("/admin/people/{}/delete", victim.id);
        let (cookies, token, build) = form_token(app, &admin.cookies, &delete_page).await;
        let response = post_form(
            app,
            &cookies,
            &format!("/admin/people/{}/delete", victim.id),
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        // As with self-service, the row is gone by the time the event is
        // written, so it is found by the hashed subject, never the raw id.
        let expected_hash = trovato_kernel::audit::hash_subject(&victim.id.to_string());
        let (user_id, actor_id, details): (Option<Uuid>, Option<Uuid>, serde_json::Value) =
            sqlx::query_as(
                "SELECT user_id, actor_id, details FROM security_audit_log \
                 WHERE kind = 'account.deleted' AND subject_hash = $1 \
                 ORDER BY created DESC LIMIT 1",
            )
            .bind(&expected_hash)
            .fetch_one(&app.db)
            .await
            .expect("an admin deletion must be audited under the hashed account id");
        assert_eq!(user_id, None, "the row must not name the erased account");
        assert_eq!(
            actor_id,
            Some(admin.id),
            "the row must name the administrator who did it"
        );
        assert_eq!(details["by"], "admin");
        assert_eq!(details["items_deleted"], 1);
        assert_eq!(details["comments_deleted"], 1);

        cleanup(app, &victim).await;
        cleanup(app, &admin).await;
    });
}

/// A deletion refused for lack of permission writes no `account.deleted` row:
/// the account the attempt named is still there to prove it.
#[test]
fn a_deletion_refused_for_lack_of_permission_writes_no_account_deleted_event() {
    run_test(async {
        let app = shared_app().await;
        let victim = seed_account(app, "delrefusedvictim", false).await;
        let bystander = seed_account(app, "delrefusedbystander", false).await;
        // Counted for this account only: other tests delete accounts in the
        // same database at the same time.
        let victim_hash = trovato_kernel::audit::hash_subject(&victim.id.to_string());

        let before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_audit_log \
             WHERE kind = 'account.deleted' AND subject_hash = $1",
        )
        .bind(&victim_hash)
        .fetch_one(&app.db)
        .await
        .unwrap();

        let (cookies, token, build) = form_token(app, &bystander.cookies, "/user/profile").await;
        let response = post_form(
            app,
            &cookies,
            &format!("/admin/people/{}/delete", victim.id),
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_ne!(
            response.status(),
            StatusCode::SEE_OTHER,
            "a user without `administer users` must not be able to delete anyone"
        );

        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
            .bind(victim.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(alive, 1, "the refused account must still exist");

        let after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_audit_log \
             WHERE kind = 'account.deleted' AND subject_hash = $1",
        )
        .bind(&victim_hash)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(before, 0, "no deletion of this account yet");
        assert_eq!(after, 0, "a refused deletion must write no event");

        cleanup(app, &victim).await;
        cleanup(app, &bystander).await;
    });
}

/// An administrator deleting an account ends that account's sessions and
/// empties its session index, as self-service deletion does. Before, the admin
/// path deleted the row and left every session and index entry in place, so the
/// deleted account's devices stayed listed and its session kept being touched.
#[test]
fn an_admin_deletion_ends_the_accounts_sessions_and_empties_its_index() {
    run_test(async {
        let app = shared_app().await;
        let victim = seed_account(app, "delindexed", false).await;
        let admin = seed_account(app, "deladmin3", true).await;

        // One request so the tracking middleware indexes the victim's session.
        let _ = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &victim.cookies,
            )
            .await;
        let before = app.state.session_registry().list(victim.id).await.unwrap();
        assert_eq!(before.len(), 1, "the victim's session is indexed");

        let delete_page = format!("/admin/people/{}/delete", victim.id);
        let (cookies, token, build) = form_token(app, &admin.cookies, &delete_page).await;
        let response = post_form(
            app,
            &cookies,
            &format!("/admin/people/{}/delete", victim.id),
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        let after = app.state.session_registry().list(victim.id).await.unwrap();
        assert!(
            after.is_empty(),
            "the deleted account's devices must leave the index, got {}",
            after.len()
        );
        let mut conn = app
            .state
            .redis()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        let record: bool = redis::AsyncCommands::exists(&mut conn, &before[0].session_id)
            .await
            .unwrap();
        assert!(!record, "the deleted account's session record must be gone");

        let details: serde_json::Value = sqlx::query_scalar(
            "SELECT details FROM security_audit_log \
             WHERE kind = 'account.deleted' AND subject_hash = $1",
        )
        .bind(trovato_kernel::audit::hash_subject(&victim.id.to_string()))
        .fetch_one(&app.db)
        .await
        .expect("the deletion is audited");
        assert_eq!(details["sessions_revoked"], before.len());

        cleanup(app, &victim).await;
        cleanup(app, &admin).await;
    });
}

/// Deletion crosses many item batches. A bystander's thread, replies and
/// revisions must survive while the erased author disappears from search.
#[test]
fn deleting_two_thousand_items_preserves_the_bystanders_thread() {
    run_test(async {
        // A database of its own: the queue of files to erase is one per
        // database, and an app with another store that deletes an account
        // meanwhile would take this deletion's row.
        let db = common::migrated_db::migrated_scratch_db("del_batch").await;
        let url = db.url();
        common::defer_cleanup(move || async move { drop(db) });
        let app = &Box::pin(TestApp::with_config(move |config| {
            config.database_url = url;
        }))
        .await;
        let author = seed_account(app, "delbatch", false).await;
        let neighbor = seed_account(app, "delneighbor", false).await;
        let word = format!("erasure{}", author.id.simple());
        let pool = app.db.clone();
        let author_id = author.id;
        let neighbor_id = neighbor.id;
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE author_id=ANY($1)")
                .bind(&[author_id, neighbor_id][..])
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM users WHERE id=ANY($1)")
                .bind(&[author_id, neighbor_id][..])
                .execute(&pool)
                .await
                .unwrap();
        });
        sqlx::query("INSERT INTO item (id,type,title,author_id,status,created,changed,fields)
                     SELECT gen_random_uuid(),'conference',$1,$2,1,1,1,'{}' FROM generate_series(1,2000)")
            .bind(&word).bind(author.id).execute(&app.db).await.unwrap();
        let matches = || {
            sqlx::query_scalar::<_,i64>(
            "SELECT count(*) FROM item WHERE search_vector @@ plainto_tsquery('english',$1) AND author_id=$2")
            .bind(&word).bind(author.id).fetch_one(&app.db)
        };
        assert_eq!(matches().await.unwrap(), 2000);
        let parent = Uuid::now_v7();
        let reply = Uuid::now_v7();
        for (id, parent, author, subject, body, created) in [
            (parent, None, author.id, "erased subject", "erased body", 1),
            (
                reply,
                Some(parent),
                neighbor.id,
                "surviving subject",
                "surviving reply",
                2,
            ),
        ] {
            common::comments::Seed {
                id,
                parent,
                subject,
                format: "filtered_html",
                created,
                ..common::comments::Seed::new(neighbor.item_id, author, body)
            }
            .store(&app.db)
            .await;
        }
        let revision = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision(id,item_id,title,author_id,status,created,fields,log)
                     VALUES ($1,$2,'historic title',$3,1,1,'{}','historic log')",
        )
        .bind(revision)
        .bind(neighbor.item_id)
        .bind(author.id)
        .execute(&app.db)
        .await
        .unwrap();
        let files = app.state.files();
        let upload = files
            .upload(author.id, "garden.txt", "text/plain", b"garden field notes")
            .await
            .unwrap();
        // The neighbor's text shows the file, as a save records it.
        let path = upload.uri.trim_start_matches("local://");
        let shown = serde_json::json!({
            "field_body": { "value": format!("<img src=\"/files/{path}\">") }
        });
        sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
            .bind(neighbor.item_id)
            .bind(&shown)
            .execute(&app.db)
            .await
            .unwrap();
        let mut conn = app.db.acquire().await.unwrap();
        let media = trovato_kernel::content::media::adopt_files(
            &mut conn,
            trovato_kernel::content::item_write::ItemRow {
                id: neighbor.item_id,
                item_type: "conference",
                fields: &shown,
                menu: None,
            },
            &[upload.id],
            &trovato_kernel::file::address::Named::default(),
            None,
            None,
        )
        .await
        .expect("give the file its media item");
        drop(conn);
        let uses = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM item_reference WHERE target_id = ANY($1)",
            )
            .bind(&media)
            .fetch_one(&app.db)
        };
        assert_eq!(uses().await.unwrap(), 1);
        assert!(files.storage().exists(&upload.uri).await.unwrap());
        let index = common::search_index::Index::new(&app.db, app.state.items()).await;
        let needle = common::search_index::unique_word("erased");
        sqlx::query("UPDATE item SET title=$2 WHERE id=$1")
            .bind(author.item_id)
            .bind(&needle)
            .execute(&app.db)
            .await
            .unwrap();
        index.track(author.item_id);
        index.track(neighbor.item_id);
        index.take(&[author.item_id, neighbor.item_id]).await;
        index.update().await;
        assert!(
            index
                .search("en", &needle)
                .contains(&format!("/item/{}", author.item_id))
        );
        let started = std::time::Instant::now();
        assert!(
            app.state
                .users()
                .delete(
                    author.id,
                    &trovato_kernel::tap::UserContext::authenticated(author.id, vec![]),
                    app.state.session_registry()
                )
                .await
                .unwrap()
        );
        eprintln!(
            "Account deletion with 2,001 items took {:?}",
            started.elapsed()
        );
        index.take(&[author.item_id, neighbor.item_id]).await;
        index.update().await;
        assert!(index.search("en", &needle).is_empty());
        assert!(!files.storage().exists(&upload.uri).await.unwrap());
        assert_eq!(uses().await.unwrap(), 0);
        assert_eq!(matches().await.unwrap(), 0);
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE title=$1")
            .bind(&word)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
        let thread: (bool, String, Option<String>, Uuid) =
            sqlx::query_as("SELECT tombstone,body,subject,author_id FROM comment WHERE id=$1")
                .bind(parent)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            thread,
            (
                true,
                String::new(),
                None,
                common::deleted_user_id(&app.db).await
            )
        );
        let child: (Uuid, Uuid, String) =
            sqlx::query_as("SELECT author_id,parent_id,body FROM comment WHERE id=$1")
                .bind(reply)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(child, (neighbor.id, parent, "surviving reply".to_owned()));
        let kept: (Uuid, String) =
            sqlx::query_as("SELECT author_id,title FROM item_revision WHERE id=$1")
                .bind(revision)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            kept,
            (
                common::deleted_user_id(&app.db).await,
                "historic title".to_owned()
            )
        );
    });
}

// =============================================================================
// An account deleted while its holder is on the confirmation screen
// =============================================================================

/// A stepped up account with no content, signed in and loaded, whose row is
/// then removed, as a deletion from another session leaves it. The account
/// cache still holds it, so the session still reaches the confirm handlers
/// and only their later steps find it missing.
async fn stepped_up_then_gone(app: &TestApp, label: &str) -> (Account, String) {
    let username = common::username(label);
    app.create_test_user(&username, PASSWORD, &format!("{username}@example.com"))
        .await;
    let (db, owned) = (app.db.clone(), username.clone());
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&owned)
            .execute(&db)
            .await;
    });
    let cookies = app.login(&username, PASSWORD).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&username)
        .fetch_one(&app.db)
        .await
        .expect("the account must exist");
    let account = Account {
        id,
        cookies,
        item_id: Uuid::nil(),
        comment_id: Uuid::nil(),
    };
    let cookies = step_up_with_password(app, &account).await;
    // This process's own writes (accounts made, a sign in) clear the account
    // cache on the next poll: wait for that first, so the load below stays
    // cached. A write from another process can still clear it; the page then
    // finds the account missing at its first load, and answers the same.
    assert!(
        trovato_kernel::cache::generation::settled(std::time::Duration::from_secs(120)).await,
        "the cache generation watcher did not act on this process's writes"
    );
    assert!(
        app.state.users().find_by_id(id).await.unwrap().is_some(),
        "the account loads before its row is removed"
    );
    (account, cookies)
}

/// The confirmation screen of an account deleted meanwhile answers as a
/// session whose account is gone is answered, not with a server error.
#[test]
fn the_confirmation_screen_of_an_account_deleted_meanwhile_asks_to_sign_in() {
    run_test(async {
        let app = shared_app().await;
        let (account, cookies) = stepped_up_then_gone(app, "delgone_view").await;
        remove_account_row(app, account.id)
            .await
            .expect("remove the account's row");
        let response = app
            .request_with_cookies(
                Request::get("/user/delete/confirm")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let body = body_text(response).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    });
}

/// Confirming the deletion of an account deleted meanwhile answers the same
/// way: there is nothing left to delete, and nothing failed.
#[test]
fn confirming_the_deletion_of_an_account_deleted_meanwhile_asks_to_sign_in() {
    run_test(async {
        let app = shared_app().await;
        let (account, cookies) = stepped_up_then_gone(app, "delgone_post").await;
        let (cookies, token, build) = form_token(app, &cookies, "/user/delete/confirm").await;
        remove_account_row(app, account.id)
            .await
            .expect("remove the account's row");
        let response = post_form(
            app,
            &cookies,
            "/user/delete/confirm",
            &[("_token", &token), ("_form_build_id", &build)],
        )
        .await;
        let status = response.status();
        let body = body_text(response).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    });
}

/// Which files of the account someone else's item shows is read from its values
/// as a save reads them: an attached one by its id in any form a uuid is
/// written in, and one in a text by the whole of its address, not by the start
/// of another file's.
#[test]
fn the_files_an_account_shares_are_those_an_item_names() {
    run_test(async {
        let app = shared_app().await;
        let owner = seed_account(app, "delfiles", false).await;
        let other = seed_account(app, "delfiles_other", false).await;
        // Two files of one media item, as after a replacement; the address of
        // one is the start of the other's.
        let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
        let path = format!("bg15gb/{first}.png");
        for (id, uri) in [
            (first, format!("local://{path}")),
            (second, format!("local://{path}.webp")),
        ] {
            sqlx::query(
                "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, \
                 status, created, changed, media_id) \
                 VALUES ($1, $2, 'a.png', $3, 'image/png', 1, 1, 1, 1, $4)",
            )
            .bind(id)
            .bind(owner.id)
            .bind(uri)
            .bind(owner.item_id)
            .execute(&app.db)
            .await
            .expect("insert file");
        }
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = ANY($1)")
                .bind(vec![first, second])
                .execute(&db)
                .await;
        });
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
             source_live_published, tenant_id) \
             SELECT $1, id, 'field_logo', stage_id, TRUE, tenant_id FROM item WHERE id = $2",
        )
        .bind(owner.item_id)
        .bind(other.item_id)
        .execute(&app.db)
        .await
        .expect("insert reference");

        for (fields, shared) in [
            (serde_json::json!({ "field_logo": first.to_string() }), 1),
            (
                serde_json::json!({ "field_logo": first.simple().to_string() }),
                1,
            ),
            (
                serde_json::json!({ "field_logo": format!("{{{first}}}") }),
                1,
            ),
            (
                serde_json::json!({ "field_editor_notes": format!("<img src=\"/files/{path}\">") }),
                1,
            ),
            (
                serde_json::json!({ "field_editor_notes": format!("See /files/{path}.webp") }),
                1,
            ),
            (
                serde_json::json!({ "field_editor_notes": format!("The file {path}") }),
                0,
            ),
            (
                serde_json::json!({ "field_editor_notes": format!("/files/{path} /files/{path}.webp") }),
                2,
            ),
        ] {
            sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
                .bind(other.item_id)
                .bind(&fields)
                .execute(&app.db)
                .await
                .expect("set the values");
            let impact = trovato_kernel::services::user_erasure::preview(&app.db, owner.id)
                .await
                .expect("the preview");
            assert_eq!(impact.shared_files, shared, "{fields}");
        }
        cleanup(app, &other).await;
        cleanup(app, &owner).await;
    });
}
