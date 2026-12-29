#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The site's password policy (B351): a minimum length above the old fixed
//! 12, a character class rule, length counted in characters rather than
//! bytes, and a maximum age that forces a password change through one
//! session gate.
//!
//! Password policy settings are site-wide (`site_config`), as the
//! registration mode `registration_mode_test.rs` tests is, so this file
//! serializes its own tests with one mutex and restores every setting it
//! touches (`begin`), even when a test panics, holding the lock until its
//! cleanups have run.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use trovato_kernel::models::{
    PasswordPolicy, PasswordPolicyInput, RegistrationMode, SiteConfig, password_policy,
};

/// Serializes every test in this file against the site-wide policy settings,
/// in every process on the database. Named for the registration mode, which
/// other files change too; the policy is this file's alone.
static POLICY: common::SiteLock = common::SiteLock::new("user_registration");

/// Every site setting a test in this file may change: the policy, and the
/// registration mode the registration tests open.
const TOUCHED_KEYS: &[&str] = &[
    password_policy::POLICY_KEY,
    "user_registration",
    "allow_user_registration",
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

/// Take this file's lock, remember every setting in [`TOUCHED_KEYS`] as it
/// is now, and start from no stored policy. Whatever the test then does, and
/// whether it passes or panics, every one of those settings is put back as
/// it was when the test ends (by a deferred cleanup that runs before the lock
/// is released).
async fn begin(app: &'static TestApp) {
    POLICY.hold().await;
    let mut saved = Vec::new();
    for key in TOUCHED_KEYS {
        let value = SiteConfig::get(&app.db, key)
            .await
            .expect("read a setting to restore");
        saved.push((*key, value));
    }
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for (key, value) in saved {
            match value {
                Some(value) => SiteConfig::set(&pool, key, value)
                    .await
                    .expect("restore a setting"),
                None => {
                    SiteConfig::delete(&pool, key)
                        .await
                        .expect("restore an unset setting");
                }
            }
        }
    });
    SiteConfig::delete(&app.db, password_policy::POLICY_KEY)
        .await
        .expect("start from the default policy");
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
        begin(app).await;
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
    });
}

/// A character class rule, switched on, refuses a password missing it and
/// accepts one that has it.
#[test]
fn a_character_class_rule_is_enforced_when_switched_on() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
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
    });
}

/// The maximum length (128) counts characters, not bytes: a password with
/// more bytes than that but no more than 128 characters is accepted, which a
/// byte-counting check would refuse.
#[test]
fn length_counts_characters_not_bytes() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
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
    });
}

/// Create `name` with `password`, its `pass_changed` backdated 100 days, and
/// switch a 30 day maximum age on: the one account the policy finds expired.
async fn expired_account(app: &TestApp, prefix: &str, password: &str) -> String {
    let name = common::username(prefix);
    app.create_test_user(&name, password, &format!("{name}@test.local"))
        .await;
    let id = common::user_id_of(app, &name).await;
    forget_user(app, &name);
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
    name
}

/// Sign `name` in through the browser login form, asking to land on
/// `destination`. Returns the answer's status, its `Location`, and the
/// signed-in session's cookies.
async fn browser_login(
    app: &TestApp,
    name: &str,
    password: &str,
    destination: &str,
) -> (StatusCode, Option<String>, String) {
    let ip = test_ip_for(name);
    let form = app
        .request(
            Request::get(format!(
                "/user/login?destination={}",
                urlencoding::encode(destination)
            ))
            .header(header::ACCEPT, BROWSER)
            .header("x-forwarded-for", &ip)
            .body(Body::empty())
            .unwrap(),
        )
        .await;
    let form_cookies = common::extract_cookies(&form);
    let bytes = axum::body::to_bytes(form.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let body = format!(
        "{}&username={}&password={}&destination={}",
        common::form_fields(&html, "user_login"),
        urlencoding::encode(name),
        urlencoding::encode(password),
        urlencoding::encode(destination),
    );
    app.state.lockout().clear_all(name).await.ok();
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request_with_cookies(
            Request::post("/user/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ACCEPT, BROWSER)
                .header("x-forwarded-for", &ip)
                .body(Body::from(body))
                .unwrap(),
            &form_cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().expect("ascii header").to_string());
    let cookies = common::extract_cookies(&response);
    (status, location, cookies)
}

/// `POST uri` as a browser, returning the status and the `Location`.
async fn post_form_location(
    app: &TestApp,
    cookies: &str,
    uri: &str,
    body: String,
) -> (StatusCode, Option<String>) {
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ACCEPT, BROWSER)
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().expect("ascii header").to_string());
    (response.status(), location)
}

/// The account's `pass_changed`.
async fn pass_changed_of(app: &TestApp, name: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT pass_changed FROM users WHERE name = $1")
        .bind(name)
        .fetch_one(&app.db)
        .await
        .expect("read pass_changed")
}

/// An account whose password predates the maximum age, found by a browser
/// password login, is flagged: the login itself lands on the change password
/// form with a notice, whatever destination it asked for; every other page
/// redirects there (a browser) or answers 403 (JSON, and every `/api` path
/// whatever it sent as `Accept`); a page whose address merely begins like
/// the static directory is gated too; logging out still works; changing the
/// password frees the session.
#[test]
fn an_expired_password_forces_a_change_through_one_session_gate() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
        const OLD_PASSWORD: &str = "the-original-password-16";
        let name = expired_account(app, "b351expired", OLD_PASSWORD).await;

        // The login itself goes to the change form, not to the `/api` path
        // it asked for (which would only answer 403).
        let (status, location, cookies) =
            browser_login(app, &name, OLD_PASSWORD, "/api/v1/items").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            location.as_deref(),
            Some("/user/profile"),
            "an expired login lands on the change password form"
        );

        // The change form explains why the visitor is there.
        let (status, profile_html) = get(app, &cookies, "/user/profile", BROWSER).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the page that clears the flag stays reachable"
        );
        assert!(
            profile_html.contains("Your password has expired"),
            "the change form carries the expiry notice: {profile_html}"
        );
        assert!(
            profile_html.contains("user_password_change"),
            "the password change form is on the page"
        );

        // Any other page: a browser is redirected to the change password
        // form.
        for path in ["/", "/user/two-factor"] {
            let (status, _, location) = get_full(app, &cookies, path, BROWSER).await;
            assert_eq!(
                status,
                StatusCode::SEE_OTHER,
                "an HTML caller is redirected from {path}"
            );
            assert_eq!(location.as_deref(), Some("/user/profile"));
        }

        // A page whose address only begins like the static directory is a
        // page like any other; a real static asset stays reachable.
        let (status, _, location) = get_full(app, &cookies, "/static-example", BROWSER).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location.as_deref(), Some("/user/profile"));
        let (status, _, location) = get_full(app, &cookies, "/static/css/admin.css", "*/*").await;
        assert_eq!(status, StatusCode::OK, "{location:?}");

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

        // `/user/profile` is exempt for `GET` (the page above), not for
        // `POST`: that address is also the full profile editor, and letting
        // it through would let a flagged session go on changing its name,
        // mail and timezone without ever clearing the flag.
        let edit_body = common::form_fields(&profile_html, "user_profile_form");
        let (status, location) =
            post_form_location(app, &cookies, "/user/profile", edit_body).await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "editing the profile itself must stay gated while a change is required"
        );
        assert_eq!(location.as_deref(), Some("/user/profile"));

        // Logging out still works: it reaches the logout handler, which
        // sends the browser to the login form, rather than the gate's own
        // redirect to the change form.
        // The logout form carries no `_form_build_id` (it saves no state), so
        // `form_fields` (which requires one) does not fit it: just its token.
        let logout_form = common::form_in(&profile_html, "site_logout_form")
            .expect("the page carries a logout form");
        let logout_token = common::input_value_in(logout_form, "_token")
            .expect("the logout form carries a CSRF token");
        let logout_body = format!("_token={}", urlencoding::encode(&logout_token));
        let (status, location) =
            post_form_location(app, &cookies, "/user/logout", logout_body).await;
        assert!(status.is_redirection(), "{status}");
        assert_eq!(
            location.as_deref(),
            Some("/user/login"),
            "logging out must still work while a change is required"
        );
        let (status, _, location) = get_full(app, &cookies, "/", BROWSER).await;
        assert_ne!(
            location.as_deref(),
            Some("/user/profile"),
            "a signed out session is not gated: {status}"
        );

        // Signed back in, changing the password frees the session.
        let (_, _, cookies) = browser_login(app, &name, OLD_PASSWORD, "/").await;
        let (_, profile_html) = get(app, &cookies, "/user/profile", BROWSER).await;
        let mut body = common::form_fields(&profile_html, "user_password_change");
        body.push_str(&format!(
            "&current_password={OLD_PASSWORD}&new_password=a-brand-new-password-99\
             &confirm_password=a-brand-new-password-99&op=Change+password"
        ));
        let (status, html) = post_form(app, &cookies, "/user/password", BROWSER, body).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Password changed successfully."), "{html}");

        let (status, _) = get(app, &cookies, "/", BROWSER).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "changing the password must free the session"
        );
    });
}

/// Submitting the expired password as the new one is refused: the same
/// credential would stay valid, so its age, and the gate, must not reset.
#[test]
fn the_expired_password_cannot_be_chosen_again() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
        const OLD_PASSWORD: &str = "the-original-password-16";
        let name = expired_account(app, "b351reuse", OLD_PASSWORD).await;
        let before = pass_changed_of(app, &name).await;

        let (_, location, cookies) = browser_login(app, &name, OLD_PASSWORD, "/").await;
        assert_eq!(location.as_deref(), Some("/user/profile"));
        let (_, profile_html) = get(app, &cookies, "/user/profile", BROWSER).await;
        let mut body = common::form_fields(&profile_html, "user_password_change");
        body.push_str(&format!(
            "&current_password={OLD_PASSWORD}&new_password={OLD_PASSWORD}\
             &confirm_password={OLD_PASSWORD}&op=Change+password"
        ));
        let (status, html) = post_form(app, &cookies, "/user/password", BROWSER, body).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("The new password must be different from the current one."),
            "{html}"
        );
        assert_eq!(
            pass_changed_of(app, &name).await,
            before,
            "a refused change leaves the password's age alone"
        );
        let (status, _, location) = get_full(app, &cookies, "/", BROWSER).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "the gate stays shut");
        assert_eq!(location.as_deref(), Some("/user/profile"));
    });
}

/// A stored policy that cannot be read refuses what it was asked to check,
/// a new password or a password sign in, rather than letting it through
/// under a weaker rule.
#[test]
fn a_policy_that_cannot_be_read_refuses_rather_than_weakens() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
        RegistrationMode::Open
            .save(&app.db)
            .await
            .expect("open registration");
        const PASSWORD: &str = "a-perfectly-fine-password";
        let existing = common::username("b351unread");
        app.create_test_user(&existing, PASSWORD, &format!("{existing}@test.local"))
            .await;
        forget_user(app, &existing);

        SiteConfig::set(
            &app.db,
            password_policy::POLICY_KEY,
            serde_json::json!("not a policy"),
        )
        .await
        .expect("store an unreadable policy");

        let name = common::username("b351unreadreg");
        forget_user(app, &name);
        let (status, body) =
            register_json(app, &name, &format!("{name}@test.local"), PASSWORD).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("password policy"), "{body}");

        let (status, location, _) = browser_login(app, &existing, PASSWORD, "/").await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "the browser sign in fails as a server error, not a redirect: {location:?}"
        );
        let response = app
            .request(
                Request::post("/user/login/json")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", test_ip_for(&existing))
                    .body(Body::from(
                        serde_json::json!({ "username": existing, "password": PASSWORD })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    });
}

/// How many `<input>` elements in `html` are of `type="password"` named
/// one of `names`, and how many of those carry `minlength="{min}"`.
fn password_inputs_with_minimum(html: &str, names: &[&str], min: usize) -> (usize, usize) {
    let wanted = format!(r#"minlength="{min}""#);
    let mut found = 0;
    let mut carrying = 0;
    for tag in html.split("<input").skip(1) {
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        let named = names.iter().any(|name| {
            tag.contains(&format!(r#"name="{name}""#)) || tag.contains(&format!(r#"id="{name}""#))
        });
        if named && tag.contains(r#"type="password""#) {
            found += 1;
            if tag.contains(&wanted) {
                carrying += 1;
            }
        }
    }
    (found, carrying)
}

/// Every field that sets a new password tells the browser the site's own
/// minimum, each one, so a site that allows 8 characters is not held to 12
/// by the browser, and one that asks for 16 says so before the round trip.
#[test]
fn password_fields_carry_the_sites_minimum() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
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

        let (_, admin_cookies) = admin_cookies(app, "b351minlen").await;
        let member = common::username("b351minmember");
        app.create_test_user(
            &member,
            "a-member-password-1",
            &format!("{member}@test.local"),
        )
        .await;
        forget_user(app, &member);
        let member_id = common::user_id_of(app, &member).await;
        let (_, token) =
            trovato_kernel::models::password_reset::PasswordResetToken::create(&app.db, member_id)
                .await
                .expect("mint a reset token");

        let pages: [(&str, String, &str, &[&str], usize); 6] = [
            (
                "registration",
                "/user/register".into(),
                "",
                &["password", "confirm_password"],
                2,
            ),
            (
                "password change",
                "/user/profile".into(),
                &admin_cookies,
                &["new_password", "confirm_password"],
                2,
            ),
            (
                "admin add user",
                "/admin/people/add".into(),
                &admin_cookies,
                &["password"],
                1,
            ),
            (
                "admin edit user",
                format!("/admin/people/{member_id}/edit"),
                &admin_cookies,
                &["password"],
                1,
            ),
            (
                "password reset",
                format!("/user/password-reset/{token}"),
                "",
                &["password", "confirm_password"],
                2,
            ),
            (
                "account recovery",
                "/user/recover".into(),
                "",
                &["new-password"],
                1,
            ),
        ];
        for (page, path, cookies, names, fields) in pages {
            let (status, html) = get(app, cookies, &path, BROWSER).await;
            assert_eq!(status, StatusCode::OK, "{page}: {html}");
            let (found, carrying) = password_inputs_with_minimum(&html, names, 16);
            assert_eq!(
                found, fields,
                "the {page} page's new password fields: {html}"
            );
            assert_eq!(
                carrying, fields,
                "every new password field on the {page} page carries the site's minimum: {html}"
            );
        }

        // The reset page's own advice names the site's minimum, not a fixed one.
        let (_, html) = get(app, "", &format!("/user/password-reset/{token}"), BROWSER).await;
        assert!(html.contains("At least 16 characters."), "{html}");
        assert!(!html.contains("At least 12 characters."), "{html}");
    });
}

/// A site whose minimum is 8 accepts an 8 character password.
#[test]
fn a_minimum_of_eight_accepts_eight_characters() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
        RegistrationMode::Open
            .save(&app.db)
            .await
            .expect("open registration");
        PasswordPolicy::save(
            &app.db,
            PasswordPolicyInput {
                min_length: 8,
                ..default_policy()
            },
        )
        .await
        .expect("save policy");
        let name = common::username("b351eight");
        forget_user(app, &name);
        let (status, body) =
            register_json(app, &name, &format!("{name}@test.local"), "eightchr").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    });
}

/// A reset (or any other path that sets a password) to the same password
/// the account already has stores nothing new for its age: the expired
/// password stays expired, and the next password sign in is still sent to
/// change it.
#[test]
fn resetting_to_the_same_password_does_not_renew_it() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
        const OLD_PASSWORD: &str = "the-original-password-16";
        let name = expired_account(app, "b351resetsame", OLD_PASSWORD).await;
        let before = pass_changed_of(app, &name).await;
        let id = common::user_id_of(app, &name).await;
        let (_, token) =
            trovato_kernel::models::password_reset::PasswordResetToken::create(&app.db, id)
                .await
                .expect("mint a reset token");

        let response = app
            .request(
                Request::post(format!("/user/password-reset/{token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-forwarded-for", test_ip_for(&name))
                    .body(Body::from(
                        serde_json::json!({ "password": OLD_PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            pass_changed_of(app, &name).await,
            before,
            "the same password keeps its age"
        );

        let (_, location, _) = browser_login(app, &name, OLD_PASSWORD, "/").await;
        assert_eq!(
            location.as_deref(),
            Some("/user/profile"),
            "the next password sign in is still sent to change it"
        );
    });
}

/// The pages that clear the flag, and logging out, work under a language
/// prefix too: the gate judges the path the language layer resolves.
#[test]
fn a_language_prefixed_change_and_logout_reach_their_handlers() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;
        const OLD_PASSWORD: &str = "the-original-password-16";
        let name = expired_account(app, "b351lang", OLD_PASSWORD).await;

        let (_, _, cookies) = browser_login(app, &name, OLD_PASSWORD, "/").await;
        let (status, profile_html) = get(app, &cookies, "/it/user/profile", BROWSER).await;
        assert_eq!(status, StatusCode::OK, "{profile_html}");
        let logout_form = common::form_in(&profile_html, "site_logout_form")
            .expect("the page carries a logout form");
        let logout_token = common::input_value_in(logout_form, "_token")
            .expect("the logout form carries a CSRF token");
        let (status, location) = post_form_location(
            app,
            &cookies,
            "/it/user/logout",
            format!("_token={}", urlencoding::encode(&logout_token)),
        )
        .await;
        assert!(status.is_redirection(), "{status}");
        assert_ne!(
            location.as_deref(),
            Some("/user/profile"),
            "a prefixed logout reaches the logout handler"
        );

        let (_, _, cookies) = browser_login(app, &name, OLD_PASSWORD, "/").await;
        let (_, profile_html) = get(app, &cookies, "/it/user/profile", BROWSER).await;
        let mut body = common::form_fields(&profile_html, "user_password_change");
        body.push_str(&format!(
            "&current_password={OLD_PASSWORD}&new_password=a-brand-new-password-99\
             &confirm_password=a-brand-new-password-99&op=Change+password"
        ));
        let (status, html) = post_form(app, &cookies, "/it/user/password", BROWSER, body).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "a prefixed change reaches its handler"
        );
        assert!(html.contains("Password changed"), "{html}");
        let (status, _) = get(app, &cookies, "/", BROWSER).await;
        assert_eq!(status, StatusCode::OK, "the change frees the session");
    });
}

/// A new account's `pass_changed` comes from the database's clock, as every
/// later change does, not the application server's.
#[test]
fn a_new_accounts_pass_changed_is_the_databases_now() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b351dbnow");
        forget_user(app, &name);
        let mut tx = app.db.begin().await.expect("begin");
        // `NOW()` is the transaction's start, the same for every statement in it.
        let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT NOW()")
            .fetch_one(&mut *tx)
            .await
            .expect("read now");
        let user = trovato_kernel::models::User::create(
            &mut *tx,
            trovato_kernel::models::CreateUser {
                name: name.clone(),
                password: "a-password-long-enough".to_string(),
                mail: format!("{name}@test.local"),
                display_name: String::new(),
            },
        )
        .await
        .expect("create user");
        tx.commit().await.expect("commit");
        assert_eq!(user.pass_changed, Some(now));
    });
}

/// The settings page needs `administer site`: an administrator may open and
/// save it, another signed-in account without the permission may not.
#[test]
fn the_settings_page_needs_administer_site() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;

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
    });
}

/// Saving the settings page: a value under the floor is refused with the
/// page re-shown, and a valid save persists (a later load reflects it) and
/// is recorded as `password.policy_changed`.
#[test]
fn saving_the_settings_page_validates_persists_and_is_audited() {
    run_test(async {
        let app = shared_app().await;
        begin(app).await;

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
            SiteConfig::get(&app.db, password_policy::POLICY_KEY)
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

        let saved = PasswordPolicy::load(&app.db).await.expect("load policy");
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
