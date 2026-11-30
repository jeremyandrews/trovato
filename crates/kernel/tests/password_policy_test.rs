#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The site's password policy (B351): a minimum length above the old fixed
//! 12, a character class rule, length counted in characters rather than
//! bytes, and a maximum age that forces a password change through one
//! session gate.
//!
//! Password policy settings are site-wide (`site_config`), as the
//! registration mode `registration_mode_test.rs` tests is, so this file
//! serializes its own tests with one mutex and restores every setting it
//! touches, holding the lock until its cleanups have run.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use trovato_kernel::models::{PasswordPolicy, PasswordPolicyInput, RegistrationMode, SiteConfig};

/// Serializes every test in this file against the site-wide policy settings.
static POLICY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Every site-config key the policy reads or writes.
const POLICY_KEYS: &[&str] = &[
    "password_min_length",
    "password_require_lowercase",
    "password_require_uppercase",
    "password_require_digit",
    "password_require_symbol",
    "password_max_age_days",
    "password_max_age_since",
];

/// The default policy: a 12 character minimum, no character class required,
/// no maximum age.
fn default_policy() -> PasswordPolicyInput {
    PasswordPolicyInput {
        min_length: 12,
        require_lowercase: false,
        require_uppercase: false,
        require_digit: false,
        require_symbol: false,
        max_age_days: 0,
    }
}

async fn clear_policy(app: &TestApp) {
    for key in POLICY_KEYS {
        SiteConfig::delete(&app.db, key)
            .await
            .expect("clear policy setting");
    }
}

/// Clears the registration mode too, back to its own default (closed): a
/// test that opens registration to exercise it must not leave it open for
/// whichever test runs against the same database next.
async fn clear_policy_and_registration(app: &TestApp) {
    clear_policy(app).await;
    for key in ["user_registration", "allow_user_registration"] {
        SiteConfig::delete(&app.db, key)
            .await
            .expect("clear registration setting");
    }
}

/// `GET uri`, returning the status, the body, and a redirect's `Location`.
async fn get_full(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    accept: &str,
) -> (StatusCode, String, Option<String>) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header(header::ACCEPT, accept)
                .header("x-forwarded-for", test_ip_for("b351policy"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().expect("ascii header").to_string());
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        location,
    )
}

async fn get(app: &TestApp, cookies: &str, uri: &str, accept: &str) -> (StatusCode, String) {
    let (status, body, _) = get_full(app, cookies, uri, accept).await;
    (status, body)
}

async fn post_form(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    accept: &str,
    body: String,
) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ACCEPT, accept)
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// Register `name`/`password` through the JSON endpoint, open to the public
/// only while registration is open, and return the response.
async fn register_json(
    app: &TestApp,
    name: &str,
    mail: &str,
    password: &str,
) -> (StatusCode, String) {
    let response = app
        .request(
            Request::post("/user/register/json")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", test_ip_for(name))
                .body(Body::from(
                    serde_json::json!({
                        "username": name,
                        "mail": mail,
                        "password": password,
                        "confirm_password": password,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn forget_user(app: &TestApp, name: &str) {
    let pool = app.db.clone();
    let name = name.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&name)
            .execute(&pool)
            .await;
    });
}

async fn admin_cookies(app: &TestApp, prefix: &str) -> (String, String) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(
            &name,
            "correct-horse-battery-staple",
            &format!("{name}@test.local"),
        )
        .await;
    forget_user(app, &name);
    (name, cookies)
}

/// The minimum a site may now configure is enforced wherever a password is
/// set: registration, a self-service password change, and the admin "Add
/// user" form.
#[test]
fn a_minimum_above_twelve_is_enforced_on_registration_change_and_admin_add() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(POLICY.lock().await);
        clear_policy_and_registration(app).await;
        RegistrationMode::Open
            .save(&app.db)
            .await
            .expect("open registration");

        PasswordPolicy::save(
            &app.db,
            PasswordPolicyInput {
                min_length: 16,
                ..default_policy()
            },
        )
        .await
        .expect("save policy");

        // Registration: a password under 16 is refused, naming the new
        // minimum; one at 16 succeeds.
        let name = common::username("b351reg");
        let (status, body) =
            register_json(app, &name, &format!("{name}@test.local"), "short123456").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.contains("at least 16 characters"),
            "names the configured minimum: {body}"
        );
        let (status, _) = register_json(
            app,
            &name,
            &format!("{name}@test.local"),
            "sixteencharacters",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        forget_user(app, &name);

        // Self-service password change: the profile page's form.
        let changer = common::username("b351chg");
        let cookies = app
            .create_and_login_user(
                &changer,
                "sixteencharacters",
                &format!("{changer}@test.local"),
            )
            .await;
        forget_user(app, &changer);
        let (_, profile_html) = get(app, &cookies, "/user/profile", BROWSER).await;
        let mut body = common::form_fields(&profile_html, "user_password_change");
        body.push_str("&current_password=sixteencharacters&new_password=short1234567");
        body.push_str("&confirm_password=short1234567&op=Change+password");
        let (status, html) = post_form(app, &cookies, "/user/password", BROWSER, body).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("at least 16 characters"),
            "the change password form must refuse a short password: {html}"
        );

        // The admin "Add user" form.
        let (_, admin_cookies) = admin_cookies(app, "b351au").await;
        let (_, add_html) = get(app, &admin_cookies, "/admin/people/add", BROWSER).await;
        let mut body = common::form_fields(&add_html, "user_form");
        let added_name = common::username("b351added");
        body.push_str(&format!(
            "&name={added_name}&mail={added_name}%40test.local&password=short1234567&op=Create+user"
        ));
        let (status, html) =
            post_form(app, &admin_cookies, "/admin/people/add", BROWSER, body).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("at least 16 characters"),
            "the admin add user form must refuse a short password: {html}"
        );
        forget_user(app, &added_name);

        clear_policy_and_registration(app).await;
    });
}

/// A character class rule, switched on, refuses a password missing it and
/// accepts one that has it.
#[test]
fn a_character_class_rule_is_enforced_when_switched_on() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(POLICY.lock().await);
        clear_policy_and_registration(app).await;
        RegistrationMode::Open
            .save(&app.db)
            .await
            .expect("open registration");

        PasswordPolicy::save(
            &app.db,
            PasswordPolicyInput {
                require_symbol: true,
                ..default_policy()
            },
        )
        .await
        .expect("save policy");

        let name = common::username("b351sym");
        let (status, body) =
            register_json(app, &name, &format!("{name}@test.local"), "nosymbolhere12").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.contains("at least one symbol"),
            "names the missing class: {body}"
        );

        let (status, _) =
            register_json(app, &name, &format!("{name}@test.local"), "has-a-symbol-12").await;
        assert_eq!(status, StatusCode::OK);
        forget_user(app, &name);

        clear_policy_and_registration(app).await;
    });
}

/// The maximum length (128) counts characters, not bytes: a password with
/// more bytes than that but no more than 128 characters is accepted, which a
/// byte-counting check would refuse.
#[test]
fn length_counts_characters_not_bytes() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(POLICY.lock().await);
        clear_policy_and_registration(app).await;
        RegistrationMode::Open
            .save(&app.db)
            .await
            .expect("open registration");
        PasswordPolicy::save(&app.db, default_policy())
            .await
            .expect("save policy");

        // 70 of a two-byte character: 70 characters, 140 bytes. Within the
        // 128-character limit; over a 128-*byte* one.
        let password: String = std::iter::repeat_n('\u{e9}', 70).collect();
        assert_eq!(password.chars().count(), 70);
        assert!(password.len() > 128, "the point of the fixture");

        let name = common::username("b351chars");
        let (status, body) =
            register_json(app, &name, &format!("{name}@test.local"), &password).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "128 characters (even at more than 128 bytes) must be accepted: {body}"
        );
        forget_user(app, &name);

        clear_policy_and_registration(app).await;
    });
}

/// An account whose password predates the maximum age, found by a password
/// login, is flagged: every other page redirects to the change password
/// form (a browser) or answers 403 (JSON, and every `/api` path whatever it
/// sent as `Accept`); logging out still works; changing the password frees
/// the session.
#[test]
fn an_expired_password_forces_a_change_through_one_session_gate() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(POLICY.lock().await);
        clear_policy(app).await;

        let name = common::username("b351expired");
        const OLD_PASSWORD: &str = "the-original-password-16";
        app.create_test_user(&name, OLD_PASSWORD, &format!("{name}@test.local"))
            .await;
        let id = common::user_id_of(app, &name).await;
        forget_user(app, &name);

        // Backdated well past any maximum age this test sets: the one
        // account the policy must find expired.
        sqlx::query("UPDATE users SET pass_changed = NOW() - INTERVAL '100 days' WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .expect("backdate pass_changed");

        PasswordPolicy::save(
            &app.db,
            PasswordPolicyInput {
                max_age_days: 30,
                ..default_policy()
            },
        )
        .await
        .expect("save policy");

        let cookies = app.login(&name, OLD_PASSWORD).await;

        // Any other page: a browser is redirected to the change password
        // form.
        let (status, _, location) = get_full(app, &cookies, "/", BROWSER).await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "an HTML caller is redirected"
        );
        assert_eq!(location.as_deref(), Some("/user/profile"));

        // A JSON caller, and any `/api` caller whatever its `Accept`, gets a
        // refusal rather than a redirect.
        let (status, _) = get(app, &cookies, "/", "application/json").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = get(app, &cookies, "/api/v1/items", BROWSER).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "an /api path is refused even when the caller asks for HTML"
        );

        // The change password form itself is reachable.
        let (status, profile_html) = get(app, &cookies, "/user/profile", BROWSER).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the page that clears the flag stays reachable"
        );
        assert!(
            profile_html.contains("user_password_change"),
            "the password change form is on the page"
        );

        // `/user/profile` is exempt for `GET` (the page above), not for
        // `POST`: that address is also the full profile editor, and letting
        // it through would let a flagged session go on changing its name,
        // mail and timezone without ever clearing the flag.
        let edit_body = common::form_fields(&profile_html, "user_profile_form");
        let (status, _) = post_form(app, &cookies, "/user/profile", BROWSER, edit_body).await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "editing the profile itself must stay gated while a change is required"
        );

        // Logging out still works.
        // The logout form carries no `_form_build_id` (it saves no state), so
        // `form_fields` (which requires one) does not fit it: just its token.
        let logout_form = common::form_in(&profile_html, "site_logout_form")
            .expect("the page carries a logout form");
        let logout_token = common::input_value_in(logout_form, "_token")
            .expect("the logout form carries a CSRF token");
        let logout_body = format!("_token={}", urlencoding::encode(&logout_token));
        let (status, _) = post_form(app, &cookies, "/user/logout", BROWSER, logout_body).await;
        assert!(
            status.is_redirection(),
            "logging out must still work while a change is required: {status}"
        );

        // Signed back in, changing the password frees the session.
        let cookies = app.login(&name, OLD_PASSWORD).await;
        let (_, profile_html) = get(app, &cookies, "/user/profile", BROWSER).await;
        let mut body = common::form_fields(&profile_html, "user_password_change");
        body.push_str(&format!(
            "&current_password={OLD_PASSWORD}&new_password=a-brand-new-password-99\
             &confirm_password=a-brand-new-password-99&op=Change+password"
        ));
        let (status, _) = post_form(app, &cookies, "/user/password", BROWSER, body).await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = get(app, &cookies, "/", BROWSER).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "changing the password must free the session"
        );

        clear_policy(app).await;
    });
}

/// The settings page needs `administer site`: an administrator may open and
/// save it, another signed-in account without the permission may not.
#[test]
fn the_settings_page_needs_administer_site() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(POLICY.lock().await);
        clear_policy(app).await;

        let (_, admin_cookies) = admin_cookies(app, "b351set").await;
        let (status, _) = get(
            app,
            &admin_cookies,
            "/admin/config/people/security",
            BROWSER,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (_, plain_cookies) = common::user_holding(app, "b351plain", &[]).await;
        let (status, _) = get(
            app,
            &plain_cookies,
            "/admin/config/people/security",
            BROWSER,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        clear_policy(app).await;
    });
}

/// Saving the settings page: a value under the floor is refused with the
/// page re-shown, and a valid save persists (a later load reflects it) and
/// is recorded as `password.policy_changed`.
#[test]
fn saving_the_settings_page_validates_persists_and_is_audited() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(POLICY.lock().await);
        clear_policy(app).await;

        let (admin_name, admin_cookies) = admin_cookies(app, "b351save").await;
        let (_, page_html) = get(
            app,
            &admin_cookies,
            "/admin/config/people/security",
            BROWSER,
        )
        .await;

        // Below the floor (8): refused, the page re-shown rather than saved.
        let mut body = common::form_fields(&page_html, "password_policy_form");
        body.push_str("&min_length=3&max_age_days=0&op=Save+password+policy");
        let (status, html) = post_form(
            app,
            &admin_cookies,
            "/admin/config/people/security",
            BROWSER,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("at least 8"),
            "names the floor rather than saving: {html}"
        );
        assert_eq!(
            SiteConfig::get(&app.db, "password_min_length")
                .await
                .expect("read min_length"),
            None,
            "the refused value must not be stored"
        );

        // A valid save: persists, and a later load reflects it. Its CSRF
        // fields come from the refused submission's own re-rendered page,
        // not the original `GET`, in case a spent form state is not good
        // for a second submission.
        let mut body = common::form_fields(&html, "password_policy_form");
        body.push_str("&min_length=20&require_digit=on&max_age_days=45&op=Save+password+policy");
        let (status, _) = post_form(
            app,
            &admin_cookies,
            "/admin/config/people/security",
            BROWSER,
            body,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "a valid save redirects");

        let saved = PasswordPolicy::load(&app.db).await;
        assert_eq!(saved.min_length, 20);
        assert!(saved.require_digit);
        assert!(!saved.require_uppercase);
        assert_eq!(saved.max_age_days, 45);

        let (_, reloaded_html) = get(
            app,
            &admin_cookies,
            "/admin/config/people/security",
            BROWSER,
        )
        .await;
        assert!(
            reloaded_html.contains(r#"value="20""#),
            "a later load shows the saved minimum: {reloaded_html}"
        );

        // Recorded as `password.policy_changed`, with the old and new
        // minimum in its details.
        let event: (Option<uuid::Uuid>, serde_json::Value) = sqlx::query_as(
            "SELECT actor_id, details FROM security_audit_log \
             WHERE kind = 'password.policy_changed' ORDER BY created DESC, id DESC LIMIT 1",
        )
        .fetch_one(&app.db)
        .await
        .expect("read security_audit_log");
        let (actor_id, details) = event;
        assert_eq!(actor_id, Some(common::user_id_of(app, &admin_name).await));
        assert_eq!(details["before"]["min_length"], 12);
        assert_eq!(details["after"]["min_length"], 20);

        clear_policy(app).await;
    });
}

/// `pass_changed` tracks a password's own lifecycle, not the account's:
/// set when one is chosen, cleared when it is removed, so an account with
/// no password has no age to be expired by.
#[test]
fn clearing_a_password_clears_its_pass_changed_too() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b351clear");
        app.create_test_user(
            &name,
            "a-password-that-is-long-enough",
            &format!("{name}@test.local"),
        )
        .await;
        let id = common::user_id_of(app, &name).await;
        forget_user(app, &name);

        // The direct-SQL test fixture leaves `pass_changed` NULL (it does
        // not go through `User::create`); set it so clearing has something
        // to undo.
        sqlx::query("UPDATE users SET pass_changed = NOW() WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .expect("set pass_changed");

        trovato_kernel::models::User::clear_password(&app.db, id)
            .await
            .expect("clear password");

        let pass_changed: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT pass_changed FROM users WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .expect("read pass_changed");
        assert_eq!(pass_changed, None, "no password left means no age for one");
    });
}
