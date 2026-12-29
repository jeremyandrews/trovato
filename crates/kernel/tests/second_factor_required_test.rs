#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A role that requires a second factor (B353).
//!
//! What must hold: whoever holds such a role and has neither an authenticator
//! app nor a passkey that works here is signed in to a session that reaches the
//! pages that set one up and nothing else, whichever way the sign in came;
//! whoever has such a passkey signs in with it and in no other way; setting a
//! factor up frees the session; the last factor cannot be removed; and nobody
//! is locked out for good.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;
#[path = "second_factor_people/mod.rs"]
mod people;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use common::{SiteLock, TestApp, defer_cleanup, run_test, shared_app};
use people::*;
use serde_json::{Value, json};
use trovato_kernel::models::{SiteConfig, UserTotp};
use trovato_kernel::secret_box::SecretBox;
use trovato_kernel::services::totp;
use uuid::Uuid;
use webauthn_authenticator_rs::WebauthnAuthenticator;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

const PASSKEYS: &str = "/user/passkeys";
/// The session key of the hold.
const HELD: &str = "second_factor_required";
const SETUP_FORM: &str = "user_two_factor_setup";
const CONFIRM_FORM: &str = "user_two_factor_confirm";
const REMOVE_FORM: &str = "user_two_factor_remove";
const ROLE_FORM: &str = "role_form";
const PASSKEY_ONLY: &str = "This account signs in with its passkey.";
const HELP: &str = "Applies the next time each person signs in. People signed in now are not \
                    affected until then.";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// A role of the test's own that requires a second factor.
async fn strict_role(app: &TestApp) -> Uuid {
    let role = common::create_test_role(app, &common::owned_name("b353role")).await;
    require(app, role, true).await;
    role
}

async fn require(app: &TestApp, role: Uuid, required: bool) {
    sqlx::query("UPDATE roles SET requires_second_factor = $2 WHERE id = $1")
        .bind(role)
        .bind(required)
        .execute(&app.db)
        .await
        .unwrap();
}

async fn required(app: &TestApp, role: Uuid) -> bool {
    sqlx::query_scalar("SELECT requires_second_factor FROM roles WHERE id = $1")
        .bind(role)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn hold_role(account: &Account, role: Uuid) {
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(account.id)
        .bind(role)
        .execute(&account.app.db)
        .await
        .unwrap();
}

/// An account whose role requires a second factor, and the role.
async fn bound(app: &'static TestApp, prefix: &str) -> (Account, Uuid) {
    let account = Account::on(app, prefix, false).await;
    let role = strict_role(app).await;
    hold_role(&account, role).await;
    (account, role)
}

/// A browser held after `account` signed in with its password.
async fn held(account: &Account) -> Browser {
    let mut browser = Browser::new(account.app);
    browser
        .sign_in(&account.name, PASSWORD, "&destination=%2Fwelcome")
        .await
        .goes_to(TWO_FACTOR);
    assert!(is_held(&browser).await);
    browser
}

async fn is_held(browser: &Browser) -> bool {
    browser.record().await.get(HELD) == Some(&json!(true))
}

/// A passkey for `account`, registered before any role required one.
async fn passkey_before(account: &Account, role: Uuid) -> WebauthnAuthenticator<SoftPasskey> {
    require(account.app, role, false).await;
    let mut owner = Browser::new(account.app);
    owner
        .sign_in(&account.name, PASSWORD, "")
        .await
        .goes_to("/");
    let passkey = register_passkey(&mut owner).await;
    require(account.app, role, true).await;
    passkey
}

/// Sign `account` in at `browser` with `passkey`.
async fn by_passkey(
    browser: &mut Browser,
    account: &Account,
    passkey: &mut WebauthnAuthenticator<SoftPasskey>,
) -> Answer {
    let challenge = browser
        .post_json(
            "/user/webauthn/login/start",
            json!({"username": account.name}),
        )
        .await;
    assert_eq!(challenge.status, StatusCode::OK, "{}", challenge.html);
    let assertion = passkey
        .do_authentication(
            relying_party(account.app),
            serde_json::from_value(challenge.json()).unwrap(),
        )
        .unwrap();
    browser
        .post_json(
            "/user/webauthn/login/finish",
            json!({"credential": assertion}),
        )
        .await
}

/// Start a setup on the page, and give the code that confirms it.
async fn started(browser: &mut Browser, account: &Account) -> (String, String) {
    let page = browser.get(TWO_FACTOR).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let form = common::form_fields(&page.html, SETUP_FORM);
    let page = browser
        .post(
            &format!("{TWO_FACTOR}/setup"),
            format!("{form}&current_password={PASSWORD}"),
        )
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let row = UserTotp::find(&account.app.db, account.id)
        .await
        .unwrap()
        .unwrap();
    let factor = Factor {
        secret: totp::unseal_secret(&SecretBox::new(KEY), account.id, &row.secret).unwrap(),
        recovery: Vec::new(),
    };
    (
        common::form_fields(&page.html, CONFIRM_FORM),
        factor.code(0),
    )
}

/// Turn the factor on through the pages, as its owner does.
async fn enrol_at(browser: &mut Browser, account: &Account) -> Answer {
    let (form, code) = started(browser, account).await;
    browser
        .post(
            &format!("{TWO_FACTOR}/confirm"),
            format!("{form}&code={code}"),
        )
        .await
}

/// The CSRF token of the passkeys page, for its JSON routes.
async fn passkey_token(browser: &mut Browser) -> String {
    let page = browser.get(PASSKEYS).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.html);
    let marker = r#"name="csrf-token" content=""#;
    let from = page.html.find(marker).unwrap() + marker.len();
    page.html[from..].split('"').next().unwrap().to_string()
}

async fn post_with_token(browser: &mut Browser, path: &str, token: &str, body: Value) -> Answer {
    browser
        .send(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json")
                .header("x-csrf-token", token)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
}

async fn revoke(browser: &mut Browser, passkey: Uuid) -> Answer {
    let token = passkey_token(browser).await;
    let path = format!("{PASSKEYS}/{passkey}/revoke");
    post_with_token(browser, &path, &token, json!({})).await
}

async fn passkey_ids(account: &Account) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM webauthn_credentials WHERE user_id = $1")
        .bind(account.id)
        .fetch_all(&account.app.db)
        .await
        .unwrap()
}

/// An app of the test's own, on a database of its own, for a rule about a role
/// every account holds.
async fn own_app(label: &str, key: Option<[u8; 32]>) -> &'static TestApp {
    let db = common::migrated_db::migrated_scratch_db(label).await;
    let url = db.url();
    defer_cleanup(move || async move { drop(db) });
    let app = Box::pin(TestApp::with_config(move |config| {
        config.database_url = url;
        config.encryption_key = key.map(Into::into);
    }))
    .await;
    Box::leak(Box::new(app))
}

// ---------------------------------------------------------------------------
// The hold
// ---------------------------------------------------------------------------

/// From the front page, `/admin`, the profile and everything else, a held
/// browser is led to the page that sets a factor up; other clients get 403.
/// Turning a factor on frees it.
#[test]
fn a_held_session_reaches_only_the_pages_that_set_a_factor_up() {
    run_test(async {
        let app = app();
        let (account, _) = bound(app, "b353_held").await;
        let other = common::create_test_role(app, &common::owned_name("b353admin")).await;
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             VALUES ($1, 'access administration pages'), ($1, 'administer users')",
        )
        .bind(other)
        .execute(&app.db)
        .await
        .unwrap();
        hold_role(&account, other).await;
        let alias = format!("/{}", common::owned_name("b353alias").replace('_', "-"));
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
             VALUES ($1, '/user/profile', $2, 'en', $3, 0, 0)",
        )
        .bind(Uuid::now_v7())
        .bind(&alias)
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .unwrap();
        let (db, name) = (app.db.clone(), alias.clone());
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                .bind(name)
                .execute(&db)
                .await;
        });

        let mut browser = held(&account).await;
        let blocked = [
            "/",
            "/admin",
            "/admin/people",
            "/user/profile",
            "/user/sessions",
            "/user/tokens",
            "/user/login",
            "/user/two-factor/",
            "/user/two-factor/setup",
            "/user/two-factor/remove",
            "/user/passkeys/",
            "/user/webauthn/register/start",
            "/it/user/profile",
            "/it/admin",
            "/it/user/two-factor/",
            "/static",
            alias.as_str(),
        ];
        for path in blocked {
            let answer = browser.get(path).await;
            assert_eq!(answer.status, StatusCode::SEE_OTHER, "{path}");
            assert_eq!(answer.location(), Some(TWO_FACTOR), "{path}");
            let json = browser
                .send(
                    Request::get(path)
                        .header(header::ACCEPT, "application/json")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(json.status, StatusCode::FORBIDDEN, "{path}");
            assert!(
                json.html.contains("second_factor_setup_required"),
                "{path}: {}",
                json.html
            );
        }
        for (method, path) in [
            (Method::POST, "/"),
            (Method::POST, TWO_FACTOR),
            (Method::POST, "/user/two-factor/remove"),
            (Method::POST, "/user/two-factor/setup/"),
            (Method::PUT, "/user/two-factor/setup"),
            (Method::DELETE, TWO_FACTOR),
            (Method::POST, "/user/login"),
            (Method::POST, "/user/login/json"),
            (Method::POST, "/user/profile"),
            (Method::POST, "/user/password"),
            (Method::POST, "/user/password/remove"),
            (Method::POST, "/user/tokens"),
            (Method::POST, "/user/recovery-codes/generate"),
            (Method::POST, "/user/webauthn/login/start"),
            (Method::POST, "/system/ajax"),
            (Method::GET, "/api/v1/items"),
            (Method::POST, "/api/v1/tools/user_unlock"),
        ] {
            let answer = browser
                .send(
                    Request::builder()
                        .method(method.clone())
                        .uri(path)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await;
            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method} {path}");
            assert!(
                answer.html.contains("second_factor_setup_required"),
                "{method} {path}"
            );
        }
        // The API answers 403 whatever the caller accepts.
        assert_eq!(
            browser.get("/api/v1/items").await.status,
            StatusCode::FORBIDDEN
        );

        for open in [
            TWO_FACTOR,
            PASSKEYS,
            "/it/user/two-factor",
            "/it/user/passkeys",
        ] {
            let answer = browser.get(open).await;
            assert_eq!(answer.status, StatusCode::OK, "{open}: {}", answer.html);
        }
        let sheet = browser.get("/static/css/base.css").await;
        assert_eq!(sheet.status, StatusCode::OK);
        assert!(is_held(&browser).await, "a visit freed it");

        // It cannot do through a form what its pages do not offer.
        let page = browser.get(TWO_FACTOR).await.html;
        assert!(page.contains("requires a second factor"), "{page}");
        assert!(!page.contains("Back to my account"), "{page}");

        let done = enrol_at(&mut browser, &account).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        assert!(done.html.contains("Your recovery codes"), "{}", done.html);
        assert!(!is_held(&browser).await);
        assert!(browser.signed_in().await);
        assert_eq!(browser.get("/").await.status, StatusCode::OK);
        assert_eq!(browser.get("/admin/people").await.status, StatusCode::OK);
        Browser::stopped(app, &account).await;
    });
}

/// A held browser can sign out, in any language, and is nobody then.
#[test]
fn a_held_session_can_sign_out() {
    run_test(async {
        let (account, _) = bound(app(), "b353_out").await;
        for path in ["/user/logout", "/it/user/logout"] {
            let mut browser = held(&account).await;
            let page = browser.get(TWO_FACTOR).await.html;
            let form = common::form_in(&page, "site_logout_form").expect("a way out");
            let token = common::input_value_in(form, "_token").unwrap();
            let answer = browser
                .post(path, format!("_token={}", urlencoding::encode(&token)))
                .await;
            assert_ne!(answer.location(), Some(TWO_FACTOR), "{path}");
            assert!(answer.status.is_redirection(), "{path}: {}", answer.html);
            assert!(!browser.signed_in().await);
            assert!(!is_held(&browser).await);
        }
    });
}

/// The hold comes back with every sign in and follows the session; nothing but
/// a factor takes it off.
#[test]
fn a_hold_is_not_shed() {
    run_test(async {
        let app = app();
        let (account, _) = bound(app, "b353_shed").await;
        let mut browser = held(&account).await;
        // Signing in again, remembered or not, in the same browser or another.
        browser.get(LOGIN).await.goes_to(TWO_FACTOR);
        for more in ["", "&remember_me=1"] {
            let mut again = Browser::new(app);
            again
                .sign_in(&account.name, PASSWORD, more)
                .await
                .goes_to(TWO_FACTOR);
            assert!(is_held(&again).await);
        }
        // A second tab shares the session, and a wrong code changes nothing.
        let mut tab = browser.clone();
        let (form, code) = started(&mut browser, &account).await;
        tab.get("/").await.goes_to(TWO_FACTOR);
        let wrong = if code == "000000" { "000001" } else { "000000" };
        let refused = browser
            .post(
                &format!("{TWO_FACTOR}/confirm"),
                format!("{form}&code={wrong}"),
            )
            .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(is_held(&browser).await);
        // So does a passkey that is not verified.
        let token = passkey_token(&mut browser).await;
        let start = post_with_token(
            &mut browser,
            "/user/webauthn/register/start",
            &token,
            json!({}),
        )
        .await;
        assert_eq!(start.status, StatusCode::OK, "{}", start.html);
        let token = start.json()["csrf_token"].as_str().unwrap().to_string();
        let mut other = WebauthnAuthenticator::new(SoftPasskey::new(true));
        let mut options = start.json()["options"].clone();
        options["publicKey"]["challenge"] = json!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let forged = other
            .do_registration(relying_party(app), serde_json::from_value(options).unwrap())
            .unwrap();
        let finish = post_with_token(
            &mut browser,
            "/user/webauthn/register/finish",
            &token,
            json!({"credential": forged}),
        )
        .await;
        assert!(finish.status.is_client_error(), "{}", finish.html);
        assert!(is_held(&browser).await);
        browser.get("/").await.goes_to(TWO_FACTOR);
        assert_eq!(passkeys(&account).await, 0);
    });
}

/// Somebody else at a held session cannot add a factor of their own once the
/// account's owner has set one up.
#[test]
fn a_held_session_ends_when_the_owner_sets_a_factor_up_first() {
    run_test(async {
        let app = app();
        let (account, _) = bound(app, "b353_thief").await;
        let mut thief = held(&account).await;
        let token = passkey_token(&mut thief).await;
        let mut owner = held(&account).await;
        register_passkey(&mut owner).await;
        assert!(owner.signed_in().await);
        assert!(!is_held(&owner).await);
        let start = post_with_token(
            &mut thief,
            "/user/webauthn/register/start",
            &token,
            json!({}),
        )
        .await;
        assert!(start.status.is_client_error(), "{}", start.html);
        assert_ne!(thief.get(TWO_FACTOR).await.status, StatusCode::OK);
        assert_eq!(passkeys(&account).await, 1);
    });
}

/// Nor finish a passkey it started before the owner registered one, in a
/// browser signed in since before the role required it. It is answered, which
/// a refusal that waits for its own lock on the account is not.
#[test]
fn a_held_session_cannot_finish_a_passkey_after_the_owners() {
    run_test(async {
        let app = app();
        let (account, role) = bound(app, "b353_finish").await;
        require(app, role, false).await;
        let mut owner = Browser::new(app);
        owner
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        require(app, role, true).await;
        let mut thief = held(&account).await;
        let (_, token, body) = start_passkey(&mut thief).await;
        register_passkey(&mut owner).await;
        let refused = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            finish_passkey(&mut thief, &token, body),
        )
        .await
        .expect("the refusal waits for itself");
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.html);
        assert_eq!(passkeys(&account).await, 1);
        assert!(is_held(&thief).await);
        thief.get("/").await.goes_to(TWO_FACTOR);
    });
}

/// When both are owed the password comes first, then the factor, then the
/// session is free.
#[test]
fn an_expired_password_comes_before_the_factor() {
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
        let (account, _) = bound(app, "b353_both").await;
        account
            .sql("UPDATE users SET pass_changed = NOW() - INTERVAL '100 days' WHERE id = $1")
            .await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/user/profile");
        browser.get(TWO_FACTOR).await.goes_to("/user/profile");
        browser.get("/").await.goes_to("/user/profile");
        let page = browser.get("/user/profile").await.html;
        let form = common::form_fields(&page, "user_password_change");
        let changed = browser
            .post(
                "/user/password",
                format!(
                    "{form}&current_password={PASSWORD}&new_password=a-brand-new-password-99\
                     &confirm_password=a-brand-new-password-99&op=Change+password"
                ),
            )
            .await;
        assert!(!changed.status.is_client_error(), "{}", changed.html);
        browser.get("/").await.goes_to(TWO_FACTOR);
        browser.get("/user/profile").await.goes_to(TWO_FACTOR);
        assert!(is_held(&browser).await);
        register_passkey(&mut browser).await;
        assert!(browser.signed_in().await);
        assert_eq!(browser.get("/").await.status, StatusCode::OK);
    });
}

/// The JSON sign in says what is owed, and other ways in are held too. A held
/// external sign in is not linked to the account yet.
#[test]
fn every_way_to_sign_in_is_held() {
    // Under the name `recovery_flow_test` takes for the recovery settings.
    static RECOVERY: SiteLock = SiteLock::new("account_recovery");
    run_test(async {
        RECOVERY.hold().await;
        let app = app();
        let (account, role) = bound(app, "b353_ways").await;

        let mut client = Browser::new(app);
        let body = json!({"username": account.name, "password": PASSWORD});
        let answer = client.post_json(JSON_LOGIN, body.clone()).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
        assert_eq!(answer.json()["success"], true);
        assert_eq!(
            answer.json()["required_action"],
            "second_factor_setup_required"
        );
        assert_eq!(answer.json()["location"], TWO_FACTOR);
        assert!(is_held(&client).await);

        let provider = Provider::start(true).await;
        let mut outside = Browser::new(app);
        provider
            .sign_in(&mut outside, "b353-held", &account.mail)
            .await
            .goes_to(TWO_FACTOR);
        assert!(is_held(&outside).await);

        let (reset, recovered) = recover(&account).await;
        assert_eq!(reset.status, StatusCode::OK, "{}", reset.html);
        assert_eq!(reset.json()["location"], TWO_FACTOR);
        assert!(is_held(&recovered).await);

        // A role that requires nothing holds nobody, and adds nothing to the
        // answer a client gets.
        require(app, role, false).await;
        let mut free = Browser::new(app);
        let body = json!({"username": account.name, "password": RECOVERED});
        let answer = free.post_json(JSON_LOGIN, body).await;
        assert_eq!(
            answer.json(),
            json!({"success": true, "message": "Login successful"})
        );
        assert!(free.signed_in().await);
    });
}

const RECOVERED: &str = "a-brand-new-password-1";

/// Recover `account` with a recovery code of its own, to [`RECOVERED`].
async fn recover(account: &Account) -> (Answer, Browser) {
    let app = account.app;
    let codes = trovato_kernel::services::recovery_builtins::RecoveryCodesProvider::generate(
        &app.db, account.id,
    )
    .await
    .unwrap();
    let mut browser = Browser::new(app);
    let mut flow = common::RecoveryVisit::open(app, &browser.ip).await;
    let mut last = None;
    for (step, body) in [
        ("start", json!({"identifier": account.name})),
        (
            "choose",
            json!({"method_id": "trovato_recovery_codes:code"}),
        ),
        ("verify", json!({"response": codes[0]})),
        ("reset", json!({"new_password": RECOVERED})),
    ] {
        let answer = flow
            .post(app, &format!("/user/recover/{step}"), body.to_string())
            .await;
        let (parts, body) = answer.into_parts();
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        last = Some(Answer {
            status: parts.status,
            headers: parts.headers,
            html: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
    browser.cookies = flow.cookies.clone();
    (last.unwrap(), browser)
}

// ---------------------------------------------------------------------------
// Passkeys
// ---------------------------------------------------------------------------

/// An account with a passkey that works here and no app signs in with the
/// passkey, is never held then, and is refused every other way.
#[test]
fn an_account_with_a_passkey_signs_in_with_it_alone() {
    static RECOVERY: SiteLock = SiteLock::new("account_recovery");
    run_test(async {
        RECOVERY.hold().await;
        let app = app();
        let (account, role) = bound(app, "b353_passkey").await;
        let mut passkey = passkey_before(&account, role).await;

        let mut browser = Browser::new(app);
        let refused = browser.sign_in(&account.name, PASSWORD, "").await;
        assert_eq!(refused.status, StatusCode::OK);
        assert!(refused.html.contains(PASSKEY_ONLY), "{}", refused.html);
        browser.is_nobody().await;
        let body = json!({"username": account.name, "password": PASSWORD});
        let answer = browser.post_json(JSON_LOGIN, body).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.html);
        assert!(answer.html.contains("passkey_required"), "{}", answer.html);
        assert!(answer.html.contains(PASSKEY_ONLY), "{}", answer.html);
        browser.is_nobody().await;

        let provider = Provider::start(true).await;
        let mut outside = Browser::new(app);
        let answer = provider
            .sign_in(&mut outside, "b353-passkey", &account.mail)
            .await;
        let shown = if answer.status.is_redirection() {
            let to = answer.location().unwrap().to_string();
            outside.get(&to).await.html
        } else {
            answer.html
        };
        assert!(shown.contains(PASSKEY_ONLY), "{shown}");
        outside.is_nobody().await;
        assert_eq!(provider.links(&account).await, 0);

        let failed = account.events(FAILED).await;
        assert_eq!(failed.len(), 3, "{failed:?}");
        assert!(failed.iter().all(|e| e["reason"] == "passkey_required"));
        // Nobody guessed anything.
        let lockout = app.state.lockout();
        assert!(!lockout.is_locked(&account.name, &browser.ip).await.unwrap());
        assert_eq!(account.methods().await, ["password"]);

        let done = by_passkey(&mut browser, &account, &mut passkey).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        assert!(browser.signed_in().await);
        assert!(!is_held(&browser).await);

        // Recovery sets the password, and says how to sign in.
        let (reset, recovered) = recover(&account).await;
        assert_eq!(reset.status, StatusCode::FORBIDDEN, "{}", reset.html);
        assert!(
            reset.html.contains("Your new password is set"),
            "{}",
            reset.html
        );
        assert!(reset.html.contains(PASSKEY_ONLY), "{}", reset.html);
        recovered.is_nobody().await;

        // With an app as well, the password and a code do.
        let factor = account.enrol().await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, RECOVERED, "")
            .await
            .goes_to(VERIFY);
        browser.type_code(&factor.code(0)).await.goes_to("/");
        assert!(!is_held(&browser).await);
        assert!(browser.signed_in().await);
    });
}

/// A wrong password gets the answer it gets from any account, so it tells
/// nothing about a passkey or a role.
#[test]
fn a_wrong_password_learns_nothing() {
    run_test(async {
        let app = app();
        let plain = Account::new("b353_plain").await;
        let (bare, _) = bound(app, "b353_bare").await;
        let (keyed, role) = bound(app, "b353_keyed").await;
        passkey_before(&keyed, role).await;
        let nobody = common::username("b353_nobody");
        let mut answers = Vec::new();
        for name in [&plain.name, &bare.name, &keyed.name, &nobody] {
            let mut browser = Browser::new(app);
            let page = browser.sign_in(name, "not-the-password", "").await;
            assert!(!page.html.contains("passkey."), "{}", page.html);
            assert!(!page.html.contains("second factor"), "{}", page.html);
            assert!(page.html.contains("Invalid username or password"));
            let json = browser
                .post_json(
                    JSON_LOGIN,
                    json!({"username": name, "password": "not-the-password"}),
                )
                .await;
            let mut body = json.json();
            body.as_object_mut().unwrap().remove("request_id");
            answers.push((page.status, json.status, body));
            browser.is_nobody().await;
        }
        assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:?}");
    });
}

/// A passkey made for another address, or one this server cannot read, is no
/// factor here: the account is held, not refused, and can set up another.
#[test]
fn a_passkey_that_does_not_work_here_is_no_factor() {
    run_test(async {
        for broken in [
            "UPDATE webauthn_credentials SET rp_id = 'old.example' WHERE user_id = $1",
            "UPDATE webauthn_credentials SET passkey_json = '{}' WHERE user_id = $1",
        ] {
            let (account, role) = bound(app(), "b353_stale").await;
            passkey_before(&account, role).await;
            account.sql(broken).await;
            let mut browser = held(&account).await;
            register_passkey(&mut browser).await;
            assert!(!is_held(&browser).await);
            assert!(browser.signed_in().await);
        }
    });
}

/// Registering a passkey frees a held session as an app does, and on a server
/// without `ENCRYPTION_KEY` it is the way.
#[test]
fn a_passkey_clears_the_hold_with_or_without_a_key() {
    run_test(async {
        for (app, keyed) in [(app(), true), (shared_app().await, false)] {
            let (account, _) = bound(app, "b353_nokey").await;
            let mut browser = held(&account).await;
            let page = browser.get(TWO_FACTOR).await.html;
            assert_eq!(page.contains(SETUP_FORM), keyed, "{page}");
            assert!(page.contains("href=\"/user/passkeys\""), "{page}");
            assert!(page.contains("requires a second factor"), "{page}");
            let page = browser.get(PASSKEYS).await.html;
            assert!(page.contains("requires a second factor"), "{page}");
            assert!(page.contains("register-passkey"), "{page}");

            let mut elsewhere = held(&account).await;
            let mut passkey = register_passkey(&mut browser).await;
            assert!(!is_held(&browser).await);
            assert!(browser.signed_in().await);
            assert_eq!(browser.get("/").await.status, StatusCode::OK);
            assert!(!elsewhere.signed_in().await);
            assert_ne!(elsewhere.get(TWO_FACTOR).await.status, StatusCode::OK);

            let mut next = Browser::new(app);
            let done = by_passkey(&mut next, &account, &mut passkey).await;
            assert_eq!(done.status, StatusCode::OK, "{}", done.html);
            assert!(!is_held(&next).await);
            assert!(next.signed_in().await);
        }
    });
}

/// Who lost the passkey gets back in: an administrator's reset with the
/// passkeys, or the command line, and then a new factor.
#[test]
fn a_lost_passkey_is_not_the_end() {
    run_test(async {
        let app = app();
        let admin = Account::on(app, "b353_boss", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        for by_command in [false, true] {
            let (account, role) = bound(app, "b353_lost").await;
            passkey_before(&account, role).await;
            let mut browser = Browser::new(app);
            let refused = browser.sign_in(&account.name, PASSWORD, "").await;
            assert!(refused.html.contains(PASSKEY_ONLY), "{}", refused.html);
            assert!(refused.html.contains("administrator"), "{}", refused.html);
            if by_command {
                let args = ["user", "reset-second-factor", &account.name, "--passkeys"];
                let (code, out) = cli(&args).await;
                assert_eq!(code, Some(0), "{out}");
            } else {
                let edit = format!("/admin/people/{}/edit", account.id);
                let page = boss.get(&edit).await.html;
                let fields = common::form_fields(&page, RESET_FORM);
                boss.post(
                    &format!("/admin/people/{}/second-factor/reset", account.id),
                    format!("{fields}&remove_passkeys=1"),
                )
                .await
                .goes_to(&edit);
            }
            assert_eq!(passkeys(&account).await, 0);
            let mut browser = held(&account).await;
            let done = enrol_at(&mut browser, &account).await;
            assert_eq!(done.status, StatusCode::OK, "{}", done.html);
            assert!(browser.signed_in().await);
        }
    });
}

// ---------------------------------------------------------------------------
// The last factor
// ---------------------------------------------------------------------------

/// The app cannot be taken off while a role requires a factor and nothing else
/// is one, and no code is spent on the attempt.
#[test]
fn the_last_app_stays_while_a_role_requires_a_factor() {
    run_test(async {
        let app = app();
        let (account, role) = bound(app, "b353_app").await;
        require(app, role, false).await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        let factor = account.enrol().await;
        let page = browser.get(TWO_FACTOR).await.html;
        let form = common::form_fields(&page, REMOVE_FORM);
        require(app, role, true).await;

        let remove = format!("{TWO_FACTOR}/remove");
        let body = format!("{form}&code={}", factor.recovery[0]);
        let refused = browser.post(&remove, body).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.html);
        assert!(
            refused.html.contains("requires a second factor"),
            "{}",
            refused.html
        );
        assert!(account.has_factor().await);
        assert_eq!(codes_left(&account).await, 10, "the refusal spent a code");
        let page = browser.get(TWO_FACTOR).await.html;
        assert!(!page.contains(REMOVE_FORM), "{page}");
        assert!(page.contains("requires a second factor"), "{page}");
        let blocked = account.events("credential.removal_blocked").await;
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0]["reason"], "second_factor_required");

        // A passkey that works here is another one, so the app may go.
        let passkey = register_passkey(&mut browser).await;
        drop(passkey);
        let page = browser.get(TWO_FACTOR).await.html;
        let form = common::form_fields(&page, REMOVE_FORM);
        let body = format!("{form}&code={}", factor.recovery[1]);
        let removed = browser.post(&remove, body).await;
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.html);
        assert!(!account.has_factor().await);

        // And now that passkey is the last.
        let last = passkey_ids(&account).await[0];
        let refused = revoke(&mut browser, last).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.html);
        assert!(
            refused.html.contains("requires a second factor"),
            "{}",
            refused.html
        );
        assert_eq!(passkeys(&account).await, 1);

        // Nothing requires one any more: it may go.
        require(app, role, false).await;
        let gone = revoke(&mut browser, last).await;
        assert_eq!(gone.status, StatusCode::OK, "{}", gone.html);
        assert_eq!(passkeys(&account).await, 0);
        let factor = account.enrol().await;
        let page = browser.get(TWO_FACTOR).await.html;
        let form = common::form_fields(&page, REMOVE_FORM);
        let body = format!("{form}&code={}", factor.recovery[0]);
        let removed = browser.post(&remove, body).await;
        assert_eq!(removed.status, StatusCode::OK, "{}", removed.html);
    });
}

async fn codes_left(account: &Account) -> i64 {
    trovato_kernel::models::UserRecoveryCode::count_unused(&account.app.db, account.id)
        .await
        .unwrap()
}

/// A passkey of another address is no factor: it can always go, and it does
/// not let the last working one go.
#[test]
fn a_passkey_that_does_not_work_does_not_count_as_one_left() {
    run_test(async {
        let app = app();
        let (account, role) = bound(app, "b353_count").await;
        passkey_before(&account, role).await;
        account
            .sql("UPDATE webauthn_credentials SET rp_id = 'old.example' WHERE user_id = $1")
            .await;
        let stale = passkey_ids(&account).await[0];
        let mut browser = held(&account).await;
        register_passkey(&mut browser).await;
        let working = passkey_ids(&account)
            .await
            .into_iter()
            .find(|id| *id != stale)
            .unwrap();
        let refused = revoke(&mut browser, working).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.html);
        let gone = revoke(&mut browser, stale).await;
        assert_eq!(gone.status, StatusCode::OK, "{}", gone.html);
        assert_eq!(passkey_ids(&account).await, [working]);
    });
}

/// Two removals that arrive together cannot both pass: of two factors one is
/// left, whichever two they are.
#[test]
fn two_removals_at_once_leave_a_factor() {
    run_test(async {
        let app = app();
        // Two passkeys.
        let (account, _) = bound(app, "b353_race").await;
        let mut first = held(&account).await;
        register_passkey(&mut first).await;
        register_passkey(&mut first).await;
        let ids = passkey_ids(&account).await;
        assert_eq!(ids.len(), 2);
        let mut second = first.clone();
        let one = passkey_token(&mut first).await;
        let two = passkey_token(&mut second).await;
        let (path_a, path_b) = (
            format!("{PASSKEYS}/{}/revoke", ids[0]),
            format!("{PASSKEYS}/{}/revoke", ids[1]),
        );
        let hold = lock(&account).await;
        let release = async {
            wait_for_blocked(app, hold.1, 2).await;
            hold.0.rollback().await.unwrap();
        };
        let (a, b, ()) = tokio::join!(
            post_with_token(&mut first, &path_a, &one, json!({})),
            post_with_token(&mut second, &path_b, &two, json!({})),
            release
        );
        let mut answers = [a.status, b.status];
        answers.sort();
        assert_eq!(answers, [StatusCode::OK, StatusCode::CONFLICT]);
        assert_eq!(passkeys(&account).await, 1);

        // An app and a passkey.
        let factor = account.enrol().await;
        let page = first.get(TWO_FACTOR).await.html;
        let form = common::form_fields(&page, REMOVE_FORM);
        let mut second = first.clone();
        let token = passkey_token(&mut second).await;
        let last = passkey_ids(&account).await[0];
        let path = format!("{PASSKEYS}/{last}/revoke");
        let hold = lock(&account).await;
        let release = async {
            wait_for_blocked(app, hold.1, 2).await;
            hold.0.rollback().await.unwrap();
        };
        let remove = format!("{TWO_FACTOR}/remove");
        let (a, b, ()) = tokio::join!(
            first.post(&remove, format!("{form}&code={}", factor.recovery[0])),
            post_with_token(&mut second, &path, &token, json!({})),
            release
        );
        let mut answers = [a.status, b.status];
        answers.sort();
        assert_eq!(
            answers,
            [StatusCode::OK, StatusCode::CONFLICT],
            "{} {}",
            a.html,
            b.html
        );
        let left = usize::from(account.has_factor().await) + passkeys(&account).await;
        assert_eq!(left, 1);
    });
}

type Held = (sqlx::Transaction<'static, sqlx::Postgres>, i32);

/// Hold the account's row, so whatever changes its factors waits.
async fn lock(account: &Account) -> Held {
    let mut tx = account.app.db.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(account.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

/// Wait until `count` others stand behind the transaction of `holder`.
async fn wait_for_blocked(app: &TestApp, holder: i32, count: i64) {
    for _ in 0..1000 {
        // The second in the queue waits for the first, not for the holder.
        let waiting: i64 = sqlx::query_scalar(
            "WITH RECURSIVE behind(pid) AS ( \
                 SELECT $1 UNION \
                 SELECT a.pid FROM pg_stat_activity a, behind b \
                 WHERE b.pid = ANY(pg_blocking_pids(a.pid))) \
             SELECT count(*) - 1 FROM behind",
        )
        .bind(holder)
        .fetch_one(&app.db)
        .await
        .unwrap();
        if waiting >= count {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the requests never came to the account's row");
}

/// An administrator may still reset somebody's factor; the account sets a new
/// one up when it signs in next.
#[test]
fn an_administrators_reset_still_works() {
    run_test(async {
        let app = app();
        let admin = Account::on(app, "b353_reset", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let (account, _) = bound(app, "b353_whom").await;
        account.enrol().await;
        let edit = format!("/admin/people/{}/edit", account.id);
        let page = boss.get(&edit).await.html;
        let fields = common::form_fields(&page, RESET_FORM);
        let reset = format!("/admin/people/{}/second-factor/reset", account.id);
        boss.post(&reset, fields).await.goes_to(&edit);
        assert!(!account.has_factor().await);
        held(&account).await;
    });
}

// ---------------------------------------------------------------------------
// Which roles count
// ---------------------------------------------------------------------------

/// A role nobody gave the account, one it lost, and one that requires nothing
/// hold nobody.
#[test]
fn only_a_role_the_account_holds_counts() {
    run_test(async {
        let app = app();
        strict_role(app).await;
        let account = Account::new("b353_free").await;
        let role = strict_role(app).await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
        // Given while signed in: from the next sign in on.
        hold_role(&account, role).await;
        assert!(browser.signed_in().await);
        assert_eq!(browser.get("/").await.status, StatusCode::OK);
        held(&account).await;
        account
            .sql("DELETE FROM user_roles WHERE user_id = $1")
            .await;
        let mut browser = Browser::new(app);
        browser
            .sign_in(&account.name, PASSWORD, "")
            .await
            .goes_to("/");
    });
}

/// A session held by mistake is not stuck: once no role requires a factor, the
/// page it is led to lets it go.
#[test]
fn a_hold_ends_when_no_role_requires_a_factor() {
    run_test(async {
        let app = app();
        let (account, role) = bound(app, "b353_ends").await;
        let mut browser = held(&account).await;
        require(app, role, false).await;
        browser.get("/").await.goes_to(TWO_FACTOR);
        browser.get(TWO_FACTOR).await.goes_to("/");
        assert_eq!(browser.get("/").await.status, StatusCode::OK);
        assert!(browser.signed_in().await);
    });
}

/// `authenticated` holds everybody, `administrator` the administrators; a role
/// that cannot be read lets nobody in; and the only administrator, held on a
/// server without a key, still gets in.
#[test]
fn built_in_roles_count_and_nobody_is_locked_out_for_good() {
    run_test(async {
        let app = own_app("b353_builtin", None).await;
        let admin = Account::on(app, "b353_only", true).await;
        let plain = Account::on(app, "b353_member", false).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");

        // The administrator ticks the box on the administrator role, with no
        // factor and no key, and is warned.
        let role: Uuid = sqlx::query_scalar(
            "SELECT r.id FROM roles r JOIN user_roles u ON u.role_id = r.id \
             WHERE u.user_id = $1 AND r.is_admin",
        )
        .bind(admin.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let edit = format!("/admin/people/roles/{role}/edit");
        let page = boss.get(&edit).await.html;
        assert!(page.contains("ENCRYPTION_KEY"), "{page}");
        let label = common::input_value_in(common::form_in(&page, ROLE_FORM).unwrap(), "name");
        let fields = common::form_fields(&page, ROLE_FORM);
        boss.post(
            &edit,
            format!(
                "{fields}&name={}&is_admin=1&requires_second_factor=1",
                urlencoding::encode(&label.unwrap())
            ),
        )
        .await
        .goes_to("/admin/people/roles");
        assert!(required(app, role).await);
        assert!(boss.signed_in().await, "signed in now, not affected");
        let mut other = Browser::new(app);
        other.sign_in(&plain.name, PASSWORD, "").await.goes_to("/");
        let mut boss = held(&admin).await;
        register_passkey(&mut boss).await;
        assert!(boss.signed_in().await);
        assert_eq!(boss.get("/admin/people").await.status, StatusCode::OK);
        require(app, role, false).await;

        // Everybody who signs in is `authenticated`.
        require(app, Uuid::from_u128(2), true).await;
        held(&plain).await;
        require(app, Uuid::from_u128(2), false).await;

        // Not being able to tell is not a no.
        sqlx::query("ALTER TABLE roles RENAME COLUMN requires_second_factor TO unreadable")
            .execute(&app.db)
            .await
            .unwrap();
        let mut browser = Browser::new(app);
        let body = json!({"username": plain.name, "password": PASSWORD});
        let answer = browser.post_json(JSON_LOGIN, body).await;
        assert_eq!(
            answer.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            answer.html
        );
        browser.is_nobody().await;
    });
}

/// A site's own role holds that site's member; a role of another site or a row
/// for a membership that ended does not.
#[test]
fn a_sites_own_role_counts_on_that_site() {
    run_test(async {
        let app = common::own_site::host_app();
        let here = common::own_site::own_site("b353a").await;
        let there = common::own_site::own_site("b353b").await;
        let account = Account::on(app, "b353_site", false).await;
        app.put_account_on_tenant(account.id, here.tenant).await;
        let sign_in = || async {
            let mut browser = Browser::new(app);
            browser.host = Some(here.host.clone());
            let answer = browser.sign_in(&account.name, PASSWORD, "").await;
            (answer.location().unwrap_or_default().to_string(), browser)
        };
        let role = |tenant: Uuid| async move {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO roles (id, name, machine_name, tenant_id, requires_second_factor) \
                 VALUES ($1, $3, 'strict', $2, TRUE)",
            )
            .bind(id)
            .bind(tenant)
            .bind(common::owned_name("b353strict"))
            .execute(&app.db)
            .await
            .unwrap();
            id
        };
        let mine = role(here.tenant).await;
        role(there.tenant).await;
        assert_eq!(sign_in().await.0, "/", "a role it does not hold");

        sqlx::query(
            "INSERT INTO user_tenant (user_id, tenant_id, is_active) VALUES ($1, $2, TRUE) \
             ON CONFLICT (user_id, tenant_id) DO UPDATE SET is_active = TRUE",
        )
        .bind(account.id)
        .bind(here.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO user_tenant_role (user_id, tenant_id, role_id) VALUES ($1, $2, $3)",
        )
        .bind(account.id)
        .bind(here.tenant)
        .bind(mine)
        .execute(&app.db)
        .await
        .unwrap();
        let (to, mut browser) = sign_in().await;
        assert_eq!(to, TWO_FACTOR);
        assert!(is_held_on(&browser).await);
        browser.get("/").await.goes_to(TWO_FACTOR);
        let done = enrol_at(&mut browser, &account).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        assert_eq!(browser.get("/user/profile").await.status, StatusCode::OK);

        // The site's own `authenticated` too.
        account
            .sql("DELETE FROM user_tenant_role WHERE user_id = $1")
            .await;
        account
            .sql("DELETE FROM user_totp WHERE user_id = $1")
            .await;
        assert_eq!(sign_in().await.0, "/");
        sqlx::query(
            "UPDATE roles SET requires_second_factor = TRUE \
             WHERE tenant_id = $1 AND machine_name = 'authenticated'",
        )
        .bind(here.tenant)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(sign_in().await.0, TWO_FACTOR);
    });
}

/// [`is_held`] by what the browser meets: the site's app keeps its sessions in
/// a Redis database of its own.
async fn is_held_on(browser: &Browser) -> bool {
    let mut look = browser.clone();
    look.get("/user/profile").await.location() == Some(TWO_FACTOR)
}

// ---------------------------------------------------------------------------
// The setting
// ---------------------------------------------------------------------------

/// The box is on the role forms with its help text, is saved and shown again,
/// and is not on the form of `anonymous`.
#[test]
fn the_form_saves_and_shows_the_setting() {
    run_test(async {
        let app = app();
        let admin = Account::on(app, "b353_form", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let add = "/admin/people/roles/add";
        let page = boss.get(add).await.html;
        assert!(page.contains("Requires a second factor"), "{page}");
        assert!(page.contains(HELP), "{page}");
        assert!(!page.contains("ENCRYPTION_KEY"), "{page}");
        let name = common::owned_name("b353form");
        let fields = common::form_fields(&page, ROLE_FORM);
        boss.post(
            add,
            format!("{fields}&name={name}&requires_second_factor=1"),
        )
        .await
        .goes_to("/admin/people/roles");
        let role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        common::track_test_role(&app.db, role);
        assert!(required(app, role).await);

        let edit = format!("/admin/people/roles/{role}/edit");
        let page = boss.get(&edit).await.html;
        assert!(page.contains(HELP), "{page}");
        assert!(ticked(&page), "{page}");
        let fields = common::form_fields(&page, ROLE_FORM);
        // Another field alone keeps it.
        boss.post(
            &edit,
            format!("{fields}&name={name}&requires_second_factor=1"),
        )
        .await
        .goes_to("/admin/people/roles");
        assert!(required(app, role).await);
        let page = boss.get(&edit).await.html;
        let fields = common::form_fields(&page, ROLE_FORM);
        boss.post(&edit, format!("{fields}&name={name}"))
            .await
            .goes_to("/admin/people/roles");
        assert!(!required(app, role).await);
        assert!(!ticked(&boss.get(&edit).await.html));
        let changes: Vec<Value> = sqlx::query_scalar(
            "SELECT details FROM security_audit_log WHERE kind = 'role.changed' \
             AND details ->> 'role_id' = $1 AND details ? 'requires_second_factor_was'",
        )
        .bind(role.to_string())
        .fetch_all(&app.db)
        .await
        .unwrap();
        // One change: a save that left the box as it was is none.
        let [change] = changes.as_slice() else {
            panic!("{changes:?}");
        };
        assert_eq!(change["requires_second_factor_was"], true, "{change}");
        assert_eq!(change["requires_second_factor_now"], false, "{change}");

        let anonymous = format!("/admin/people/roles/{}/edit", Uuid::from_u128(1));
        let page = boss.get(&anonymous).await.html;
        assert!(!page.contains("Requires a second factor"), "{page}");
        let authenticated = format!("/admin/people/roles/{}/edit", Uuid::from_u128(2));
        let page = boss.get(&authenticated).await.html;
        assert!(page.contains("Requires a second factor"), "{page}");
    });
}

fn ticked(page: &str) -> bool {
    let form = common::form_in(page, ROLE_FORM).unwrap();
    let at = form.find("name=\"requires_second_factor\"").unwrap();
    let from = form[..at].rfind('<').unwrap();
    let to = at + form[at..].find('>').unwrap();
    form[from..to].contains("checked")
}

/// Only an administrator at a browser changes the setting, on or off: a token
/// cannot, whoever's it is, and anybody else sees it and cannot. Nobody sets it on `anonymous`.
#[test]
fn a_token_and_a_lesser_administrator_cannot_change_the_setting() {
    run_test(async {
        let app = app();
        let role = strict_role(app).await;
        let admin = Account::on(app, "b353_token", true).await;
        let token = common::tool_token(app, admin.id).await;
        for wanted in [false, true] {
            let label = common::owned_name("b353tok");
            let (status, answer) = common::call_tool(
                app,
                &token,
                "role_update",
                json!({"id": role, "label": label, "requires_second_factor": wanted}),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        }
        assert!(required(app, role).await);
        // The rest of the role is a token's to change, and it keeps the setting.
        let label = common::owned_name("b353tok");
        let (status, answer) = common::call_tool(
            app,
            &token,
            "role_update",
            json!({"id": role, "label": label}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(required(app, role).await);

        // The role gives what this one does not hold.
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) VALUES ($1, 'administer site')",
        )
        .bind(role)
        .execute(&app.db)
        .await
        .unwrap();
        let (_, cookies) = common::user_holding(
            app,
            "b353lesser",
            &["administer users", "access administration pages"],
        )
        .await;
        let mut lesser = Browser::new(app);
        lesser.cookies = cookies;
        let edit = format!("/admin/people/roles/{role}/edit");
        let page = lesser.get(&edit).await;
        if page.status == StatusCode::OK {
            let fields = common::form_fields(&page.html, ROLE_FORM);
            let label = common::owned_name("b353les");
            lesser.post(&edit, format!("{fields}&name={label}")).await;
        }
        assert!(required(app, role).await);

        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let edit = format!("/admin/people/roles/{}/edit", Uuid::from_u128(1));
        let page = boss.get(&edit).await.html;
        let form = common::form_in(&page, ROLE_FORM).unwrap();
        let label = common::input_value_in(form, "name").unwrap();
        let fields = common::form_fields(&page, ROLE_FORM);
        boss.post(
            &edit,
            format!(
                "{fields}&name={}&requires_second_factor=1",
                urlencoding::encode(&label)
            ),
        )
        .await;
        assert!(!required(app, Uuid::from_u128(1)).await);
    });
}

/// A role may be there only to make administrators have a factor, and grant
/// nothing: somebody who manages accounts covers what it lists, and still
/// neither changes the setting nor deletes the role. Nor does a token, an
/// administrator's included. An administrator in a browser does both.
#[test]
fn a_role_that_only_requires_a_factor_is_an_administrators() {
    run_test(async {
        let app = app();
        let role = strict_role(app).await;
        let (_, cookies) = common::user_holding(
            app,
            "b353marker",
            &["administer users", "access administration pages"],
        )
        .await;
        let mut lesser = Browser::new(app);
        lesser.cookies = cookies;
        let edit = format!("/admin/people/roles/{role}/edit");
        let page = lesser.get(&edit).await.html;
        assert!(ticked(&page), "{page}");
        assert!(page.contains("Only an administrator may change"), "{page}");
        let label = common::owned_name("b353marker");
        for shown in ["", "&requires_second_factor_shown=1"] {
            let page = lesser.get(&edit).await.html;
            let fields = common::form_fields(&page, ROLE_FORM);
            lesser
                .post(&edit, format!("{fields}&name={label}{shown}"))
                .await
                .goes_to("/admin/people/roles");
            assert!(required(app, role).await);
        }
        let list = lesser.get("/admin/people/roles").await.html;
        let delete = format!("/admin/people/roles/{role}/delete");
        assert!(!list.contains(&delete), "{list}");
        let refused = lesser.get(&delete).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.html);

        let admin = Account::on(app, "b353_marker", true).await;
        let token = common::tool_token(app, admin.id).await;
        let (status, answer) =
            common::call_tool(app, &token, "role_delete", json!({"id": role})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert!(required(app, role).await);

        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let page = boss.get(&delete).await.html;
        let fields = common::form_fields(&page, "role_delete_form");
        boss.post(&delete, fields)
            .await
            .goes_to("/admin/people/roles");
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM roles WHERE id = $1")
            .bind(role)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 0);
    });
}

/// A form opened before somebody else ticked the box, or took the tick off,
/// does not change it back.
#[test]
fn a_form_opened_earlier_does_not_undo_the_setting() {
    run_test(async {
        let app = app();
        let role = strict_role(app).await;
        let admin = Account::on(app, "b353_older", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let edit = format!("/admin/people/roles/{role}/edit");
        for (was, sent) in [(false, ""), (true, "&requires_second_factor=1")] {
            require(app, role, was).await;
            let page = boss.get(&edit).await.html;
            let fields = common::form_fields(&page, ROLE_FORM);
            let shown = common::input_value_in(
                common::form_in(&page, ROLE_FORM).unwrap(),
                "requires_second_factor_shown",
            )
            .expect("the form says what it showed");
            require(app, role, !was).await;
            let label = common::owned_name("b353older");
            boss.post(
                &edit,
                format!("{fields}&name={label}&requires_second_factor_shown={shown}{sent}"),
            )
            .await
            .goes_to("/admin/people/roles");
            assert_eq!(required(app, role).await, !was);
        }
    });
}

/// Somebody who signs in with their email address is told the username, which
/// is what a passkey sign in takes, and where passkeys work: the password is
/// refused, so the passkey is the only way in.
#[test]
fn the_passkey_refusal_says_how_to_use_it() {
    run_test(async {
        let app = app();
        let (account, role) = bound(app, "b353_mail").await;
        let mut passkey = passkey_before(&account, role).await;
        let mail: String = sqlx::query_scalar("SELECT mail FROM users WHERE id = $1")
            .bind(account.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_ne!(mail, account.name);
        let mut browser = Browser::new(app);
        let refused = browser.sign_in(&mail, PASSWORD, "").await.html;
        assert!(refused.contains(PASSKEY_ONLY), "{refused}");
        let named = format!("Its username is {}.", account.name);
        assert!(refused.contains(&named), "{refused}");
        assert!(refused.contains("Passkeys work at http"), "{refused}");
        // A wrong password is told nothing.
        let wrong = Browser::new(app).sign_in(&mail, "not it", "").await.html;
        assert!(!wrong.contains("username is"), "{wrong}");
        // Whether an address has an account is still nobody's to ask.
        let asked = browser
            .post_json("/user/webauthn/login/start", json!({"username": mail}))
            .await;
        assert_eq!(asked.status, StatusCode::UNAUTHORIZED, "{}", asked.html);
        let done = by_passkey(&mut browser, &account, &mut passkey).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        assert!(browser.signed_in().await);
    });
}

/// An app whose codes this server cannot check, since its key was changed, is
/// no factor left: the passkey is what still signs in.
#[test]
fn an_app_that_cannot_be_checked_does_not_count_as_one_left() {
    run_test(async {
        let app = app();
        let (account, role) = bound(app, "b353_otherkey").await;
        let mut passkey = passkey_before(&account, role).await;
        account.enrol_under([9; 32]).await;
        let mut browser = Browser::new(app);
        let done = by_passkey(&mut browser, &account, &mut passkey).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.html);
        let id = passkey_ids(&account).await[0];
        let refused = revoke(&mut browser, id).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.html);
        assert_eq!(passkeys(&account).await, 1);
    });
}

/// On a plain `http://` address a browser has no passkeys, so without an
/// `ENCRYPTION_KEY` nobody could set a factor up: no role can start to require
/// one there.
#[test]
fn it_cannot_be_turned_on_where_no_factor_can_be_set_up() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("b353_plain").await;
        let url = db.url();
        defer_cleanup(move || async move { drop(db) });
        let app: &'static TestApp = Box::leak(Box::new(
            Box::pin(TestApp::with_config(move |config| {
                config.database_url = url;
                config.encryption_key = None;
                config.site_url = "http://intranet.example".to_string();
                config.runtime.site_url = "http://intranet.example".to_string();
            }))
            .await,
        ));
        let admin = Account::on(app, "b353_plain", true).await;
        let mut boss = Browser::new(app);
        boss.sign_in(&admin.name, PASSWORD, "").await.goes_to("/");
        let role = common::create_test_role(app, &common::owned_name("b353plain")).await;
        let edit = format!("/admin/people/roles/{role}/edit");
        let page = boss.get(&edit).await.html;
        assert!(page.contains("nobody can set up a second factor"), "{page}");
        let fields = common::form_fields(&page, ROLE_FORM);
        let label = common::owned_name("b353plain");
        let refused = boss
            .post(
                &edit,
                format!("{fields}&name={label}&requires_second_factor=1"),
            )
            .await;
        assert_ne!(refused.status, StatusCode::SEE_OTHER);
        assert!(
            refused.html.contains("Nobody could set up a second factor"),
            "{}",
            refused.html
        );
        assert!(!required(app, role).await);
    });
}

/// Behind a proxy that speaks HTTPS `SITE_URL` may be `http://`. Passkeys then
/// work at the site's own host where that is a related origin, and never at a
/// domain the site left or at another application's.
#[test]
fn passkeys_work_at_the_sites_own_host_alone() {
    run_test(async {
        let at = async |rp_id: Option<&str>, related: &[&str]| {
            let rp_id = rp_id.map(str::to_string);
            let related: Vec<String> = related.iter().map(ToString::to_string).collect();
            let app = Box::pin(TestApp::with_config(move |config| {
                config.site_url = "http://new.example".to_string();
                config.runtime.site_url = "http://new.example".to_string();
                config.webauthn_rp_id = rp_id;
                config.webauthn_related_origins = related;
            }))
            .await;
            assert_eq!(
                app.state.factors_here().rp_id.is_some(),
                app.state.passkey_address().is_some()
            );
            app.state.passkey_address()
        };
        let new = "https://new.example";
        assert_eq!(at(None, &[]).await, None);
        assert_eq!(at(None, &["https://other.example"]).await, None);
        assert_eq!(at(None, &[new]).await.as_deref(), Some(new));
        let moved = at(Some("old.example"), &[new]).await;
        assert_eq!(moved.as_deref(), Some(new), "not where it was before");
        assert_eq!(at(Some("old.example"), &["https://x.example"]).await, None);
    });
}

/// A config export carries the setting and an import sets it, both ways. A file
/// from before it existed leaves the role as it is, and none gives it to
/// `anonymous`.
#[test]
fn config_files_keep_the_setting() {
    use trovato_kernel::config_storage::yaml::{export_config, import_config};
    run_test(async {
        let app = own_app("b353_config", Some(KEY)).await;
        let role = strict_role(app).await;
        let storage = app.config_storage().as_ref();
        let dir = tempfile::tempdir().unwrap();
        export_config(storage, &app.db, dir.path(), false)
            .await
            .unwrap();
        let file = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|p| p.to_string_lossy().contains(&role.to_string()))
            .expect("the role's file");
        let exported = std::fs::read_to_string(&file).unwrap();
        assert!(
            exported.contains("requires_second_factor: true"),
            "{exported}"
        );

        let import = async |text: String| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(file.file_name().unwrap()), text).unwrap();
            import_config(storage, &app.db, dir.path(), false).await
        };
        // Older: says nothing, changes nothing.
        let older = exported.replace("requires_second_factor: true\n", "");
        assert_ne!(older, exported);
        import(older.clone()).await.unwrap();
        assert!(required(app, role).await, "an older file turned it off");
        import(exported.replace(
            "requires_second_factor: true",
            "requires_second_factor: false",
        ))
        .await
        .unwrap();
        assert!(!required(app, role).await);
        import(exported.clone()).await.unwrap();
        assert!(required(app, role).await);
        // The same role under a new id keeps it too.
        let new = Uuid::now_v7();
        let moved = older.replace(&role.to_string(), &new.to_string());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(format!("role.{new}.yml")), moved).unwrap();
        import_config(storage, &app.db, dir.path(), false)
            .await
            .unwrap();
        assert!(required(app, new).await);

        let anonymous = Uuid::from_u128(1);
        let text = format!(
            "id: {anonymous}\nmachine_name: anonymous\nlabel: anonymous user\n\
             requires_second_factor: true\n"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(format!("role.{anonymous}.yml")), text).unwrap();
        let refused = import_config(storage, &app.db, dir.path(), false).await;
        assert!(refused.is_err(), "{refused:?}");
        assert!(!required(app, anonymous).await);
    });
}
