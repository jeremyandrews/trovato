#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B391 — passkeys across a domain move, at the HTTP layer: the RP ID a passkey
//! is stored under, the backfill, passkeys of another RP ID, related origins
//! and `/.well-known/webauthn`. A real `SoftPasskey` signs real assertions.
//!
//! Requires Postgres + Redis.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use uuid::Uuid;
use webauthn_authenticator_rs::AuthenticatorBackend;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

async fn json_body(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

async fn text_body(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 2_000_000)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

fn first_origin(app: &TestApp) -> url::Url {
    app.state
        .webauthn()
        .expect("WebAuthn is configured")
        .get_allowed_origins()
        .first()
        .unwrap()
        .clone()
}

async fn csrf_token(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/passkeys").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    let html = text_body(response).await;
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

async fn register_passkey(app: &TestApp, cookies: &str, origin: url::Url) -> SoftPasskey {
    let csrf = csrf_token(app, cookies).await;
    let mut authenticator = SoftPasskey::new(true);
    let start = app
        .request_with_cookies(
            Request::post("/user/webauthn/register/start")
                .header("x-csrf-token", &csrf)
                .header("content-type", "application/json")
                // The proof that the account is its owner's (B674).
                .body(Body::from(
                    serde_json::json!({"current_password": "test-password-123"}).to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK);
    let started = json_body(start).await;
    let finish_csrf = started["csrf_token"].as_str().unwrap().to_string();
    let challenge: webauthn_rs::prelude::CreationChallengeResponse =
        serde_json::from_value(started["options"].clone()).unwrap();
    // The backend directly, not `WebauthnAuthenticator`, which enforces the
    // browser rule that the RP ID is a suffix of the origin: a browser lifts it
    // for a related origin once /.well-known/webauthn lists the origin.
    let credential = authenticator
        .perform_register(origin, challenge.public_key, 60_000)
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
            cookies,
        )
        .await;
    assert_eq!(finish.status(), StatusCode::OK, "registration failed");
    authenticator
}

async fn login_start(app: &TestApp, username: &str, ip: &str) -> axum::response::Response {
    app.state.rate_limiter().reset("login", ip).await.ok();
    app.request(
        Request::post("/user/webauthn/login/start")
            .header("content-type", "application/json")
            .header("x-forwarded-for", ip)
            .body(Body::from(
                serde_json::json!({ "username": username }).to_string(),
            ))
            .unwrap(),
    )
    .await
}

/// A user with a password and one registered passkey; removed when the test ends.
async fn user_with_passkey(app: &TestApp, origin: url::Url) -> (String, Uuid, String, SoftPasskey) {
    let name = format!("dm_{}", &Uuid::now_v7().simple().to_string()[20..]);
    let cookies = app
        .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    let authenticator = register_passkey(app, &cookies, origin).await;
    (name, id, cookies, authenticator)
}

#[test]
fn default_settings_keep_todays_relying_party_and_no_well_known() {
    common::run_test(async {
        let app = TestApp::new().await;
        let settings = app.state.webauthn_settings();
        let site = url::Url::parse(&app.state.runtime().site_url).unwrap();
        assert_eq!(settings.rp_id, site.host_str().unwrap());
        assert!(settings.related_origins.is_empty());
        assert_eq!(
            app.state.webauthn().unwrap().get_allowed_origins().len(),
            1,
            "SITE_URL is the only origin"
        );

        let response = app
            .request(
                Request::get("/.well-known/webauthn")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // A passkey registers under that RP ID and signs in.
        let (name, id, _cookies, mut authenticator) =
            user_with_passkey(&app, first_origin(&app)).await;
        let stored: String =
            sqlx::query_scalar("SELECT rp_id FROM webauthn_credentials WHERE user_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            stored, settings.rp_id,
            "the RP ID is stored on registration"
        );

        let start = login_start(&app, &name, "10.92.0.1").await;
        assert_eq!(start.status(), StatusCode::OK);
        let challenge: webauthn_rs::prelude::RequestChallengeResponse =
            serde_json::from_value(json_body(start).await).unwrap();
        assert!(
            authenticator
                .perform_auth(first_origin(&app), challenge.public_key, 60_000)
                .is_ok()
        );
    });
}

#[test]
fn well_known_lists_the_site_and_related_origins_on_any_host() {
    common::run_test(async {
        let app = TestApp::with_config(|c| {
            c.site_url = "https://new.example.test".to_string();
            c.webauthn_rp_id = Some("old.example.test".to_string());
            c.webauthn_related_origins = vec!["https://new.example.test".to_string()];
        })
        .await;
        for host in ["old.example.test", "new.example.test", "unrelated.test"] {
            let response = app
                .request(
                    Request::get("/.well-known/webauthn")
                        .header(header::HOST, host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK, "host {host}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let cache = response.headers()[header::CACHE_CONTROL].to_str().unwrap();
            assert!(cache.contains("max-age=3600"), "{cache}");
            assert_eq!(
                json_body(response).await,
                serde_json::json!({"origins": ["https://new.example.test"]})
            );
        }
    });
}

#[test]
fn backfill_records_the_rp_id_once() {
    common::run_test(async {
        let app = TestApp::new().await;
        let (_name, id, _cookies, _auth) = user_with_passkey(&app, first_origin(&app)).await;
        let rp = app.state.webauthn_settings().rp_id.clone();
        // The marker, the backfill and the reads all happen in one uncommitted
        // transaction: another test's startup backfill, running on the shared
        // database, can neither consume the marker nor see it.
        let mut tx = app.db.begin().await.unwrap();
        sqlx::query("UPDATE webauthn_credentials SET rp_id = '' WHERE user_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let changed = trovato_kernel::models::WebauthnCredential::backfill_rp_id(&mut *tx, &rp)
            .await
            .unwrap();
        assert!(changed >= 1);
        let stored: String =
            sqlx::query_scalar("SELECT rp_id FROM webauthn_credentials WHERE user_id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(stored, rp);
        // A second run, even under another RP ID, leaves the recorded one alone.
        trovato_kernel::models::WebauthnCredential::backfill_rp_id(&mut *tx, "other.example.test")
            .await
            .unwrap();
        let again: String =
            sqlx::query_scalar("SELECT rp_id FROM webauthn_credentials WHERE user_id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(again, rp, "idempotent: a recorded RP ID is never rewritten");
        tx.rollback().await.unwrap();
    });
}

#[test]
fn a_passkey_of_another_rp_id_is_left_out_shown_and_never_deleted() {
    common::run_test(async {
        let app = TestApp::new().await;
        let (name, id, cookies, _auth) = user_with_passkey(&app, first_origin(&app)).await;
        sqlx::query(
            "UPDATE webauthn_credentials SET rp_id = 'old.example.test' WHERE user_id = $1",
        )
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();

        // Left out of the allow list: with no other passkey there is nothing to offer.
        let start = login_start(&app, &name, "10.92.0.2").await;
        assert_eq!(start.status(), StatusCode::UNAUTHORIZED);

        // Shown with the message and a remove button.
        let page = text_body(
            app.request_with_cookies(
                Request::get("/user/passkeys").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await,
        )
        .await;
        assert!(
            page.contains(
                "Created on old.example.test. It no longer works here; add a new passkey."
            ),
            "{page}"
        );
        assert!(page.contains("passkey-revoke"));

        // A password sign in leaves a one time notice linking to the page.
        let login_cookies = app.login(&name, "test-password-123").await;
        let next = text_body(
            app.request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &login_cookies,
            )
            .await,
        )
        .await;
        assert!(
            next.contains("&#x2F;user&#x2F;passkeys\">Add a new passkey</a>"),
            "notice links to the page: {next}"
        );
        assert!(next.contains("no longer work here"));

        // Never deleted.
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM webauthn_credentials WHERE user_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(count, 1);
    });
}

#[test]
fn a_passkey_of_the_old_rp_id_signs_in_from_the_new_origin_through_related_origins() {
    common::run_test(async {
        let old_origin = url::Url::parse("https://old.example.test").unwrap();
        let new_origin = url::Url::parse("https://new.example.test").unwrap();

        // Before the move: the site is old.example.test.
        let before =
            TestApp::with_config(|c| c.site_url = "https://old.example.test".to_string()).await;
        let (name, id, _cookies, mut authenticator) =
            user_with_passkey(&before, old_origin.clone()).await;
        let stored: String =
            sqlx::query_scalar("SELECT rp_id FROM webauthn_credentials WHERE user_id = $1")
                .bind(id)
                .fetch_one(&before.db)
                .await
                .unwrap();
        assert_eq!(stored, "old.example.test");

        // After the move: SITE_URL is new, the RP ID stays old, the new origin is related.
        let after = TestApp::with_config(|c| {
            c.site_url = "https://new.example.test".to_string();
            c.webauthn_rp_id = Some("old.example.test".to_string());
            c.webauthn_related_origins = vec!["https://new.example.test".to_string()];
        })
        .await;
        let start = login_start(&after, &name, "10.92.0.3").await;
        assert_eq!(start.status(), StatusCode::OK, "the old passkey is offered");
        let cookies = common::extract_cookies(&start);
        let challenge: webauthn_rs::prelude::RequestChallengeResponse =
            serde_json::from_value(json_body(start).await).unwrap();
        let assertion = authenticator
            .perform_auth(new_origin, challenge.public_key, 60_000)
            .expect("the soft passkey signs");
        let finish = after
            .request_with_cookies(
                Request::post("/user/webauthn/login/finish")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", "10.92.0.3")
                    .body(Body::from(
                        serde_json::json!({ "credential": assertion }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            finish.status(),
            StatusCode::OK,
            "{}",
            text_body(finish).await
        );
    });
}

/// A passwordless account with one working and one stale passkey must not be
/// able to remove the working one: the stale one is never offered at sign in,
/// so it is no way in. Removing the stale one is fine.
#[test]
fn the_last_working_passkey_cannot_be_removed_while_a_stale_one_remains() {
    common::run_test(async {
        let app = TestApp::new().await;
        let (_name, id, cookies, _auth) = user_with_passkey(&app, first_origin(&app)).await;
        sqlx::query(
            "INSERT INTO webauthn_credentials (user_id, credential_id, passkey_json, rp_id)
             VALUES ($1, $2, '{}'::jsonb, 'old.example.test')",
        )
        .bind(id)
        .bind(format!("stale-{}", Uuid::now_v7()))
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query("UPDATE users SET pass = '' WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.users().invalidate(id);

        let working: Uuid = sqlx::query_scalar(
            "SELECT id FROM webauthn_credentials WHERE user_id = $1 AND rp_id <> 'old.example.test'",
        )
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let stale: Uuid = sqlx::query_scalar(
            "SELECT id FROM webauthn_credentials WHERE user_id = $1 AND rp_id = 'old.example.test'",
        )
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();

        let csrf = csrf_token(&app, &cookies).await;
        let refused = app
            .request_with_cookies(
                Request::post(format!("/user/passkeys/{working}/revoke"))
                    .header("x-csrf-token", &csrf)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        let csrf = csrf_token(&app, &cookies).await;

        let allowed = app
            .request_with_cookies(
                Request::post(format!("/user/passkeys/{stale}/revoke"))
                    .header("x-csrf-token", &csrf)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(allowed.status(), StatusCode::OK);
    });
}
