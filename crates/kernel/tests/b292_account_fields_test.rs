#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Fields on accounts and profile types (B292).
//!
//! Account field and profile-type storage are process-wide singletons
//! (`content::account_field`, `content::profile_type`), so every test here
//! holds `LOCK` for its whole body (including cleanup) through
//! `common::hold_until_cleanup`, the way `appearance_test.rs` serializes
//! tests that touch the shared theme registry: two of these tests writing
//! the field list at once would race each other's read-modify-write.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for, user_holding};
use serde_json::json;
use trovato_kernel::content::{account_field, profile_type};
use trovato_kernel::models::role::well_known::ANONYMOUS_ROLE_ID;
use trovato_kernel::models::{RegistrationMode, SiteConfig, UserProfile};
use uuid::Uuid;

static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

async fn get(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header(header::ACCEPT, BROWSER)
        .body(Body::empty())
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn post_form(app: &TestApp, path: &str, cookies: &str, body: String) -> (StatusCode, String) {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::ACCEPT, BROWSER)
        .body(Body::from(body))
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

/// Delete an account field when the test ends, through the same registry
/// write (and cache bump) the admin screen uses.
fn delete_account_field_on_exit(app: &TestApp, field_name: &str) {
    let db = app.db.clone();
    let field_name = field_name.to_string();
    common::defer_cleanup(move || async move {
        let _ = account_field::delete_field(&db, &field_name).await;
    });
}

/// Delete a profile type (and every profile of it, by cascade) when the
/// test ends.
fn delete_profile_type_on_exit(app: &TestApp, type_name: &str) {
    let db = app.db.clone();
    let type_name = type_name.to_string();
    common::defer_cleanup(move || async move {
        let _ = profile_type::delete(&db, &type_name).await;
    });
}

fn delete_user_on_exit(app: &TestApp, id: Uuid) {
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
}

/// Grant `permission` to the anonymous role for the test, and take it away
/// again when the test ends: the one way an anonymous visitor in a test can
/// reach a page `may_read_profiles` otherwise refuses them.
async fn grant_anonymous_on_exit(app: &TestApp, permission: &'static str) {
    app.state
        .roles()
        .add_permission(ANONYMOUS_ROLE_ID, permission)
        .await
        .expect("grant the anonymous role a permission");
    let state = app.state.clone();
    common::defer_cleanup(move || async move {
        let _ = state.roles().remove_permission(ANONYMOUS_ROLE_ID, permission).await;
    });
}

// =============================================================================
// Storage: an account field value and a profile-type field value round trip.
// =============================================================================

#[test]
fn account_and_profile_field_values_round_trip() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(LOCK.lock().await);

        account_field::add_field(&app.db, "b292_bio", "Bio", "text_long", None)
            .await
            .expect("add the bio field");
        delete_account_field_on_exit(app, "b292_bio");

        profile_type::create(&app.db, "b292_member", "Member", "", false, false, Vec::new())
            .await
            .expect("create the member profile type");
        delete_profile_type_on_exit(app, "b292_member");
        profile_type::add_field(&app.db, "b292_member", "b292_school", "School", "text", None)
            .await
            .expect("add the school field");

        let (id, _cookies) = user_holding(app, "b292-storage", &[]).await;
        delete_user_on_exit(app, id);

        let updated = trovato_kernel::models::User::set_account_fields(
            &app.db,
            id,
            &json!({"b292_bio": "Climbs mountains."}),
        )
        .await
        .expect("save account fields")
        .expect("the account exists");
        assert_eq!(
            updated.account_field_values().get("b292_bio").and_then(|v| v.as_str()),
            Some("Climbs mountains.")
        );

        let profile = UserProfile::upsert(&app.db, id, "b292_member", &json!({"b292_school": "Alpine U"}))
            .await
            .expect("save a profile");
        assert_eq!(profile.fields.get("b292_school").and_then(|v| v.as_str()), Some("Alpine U"));

        let reloaded = trovato_kernel::models::User::find_by_id(&app.db, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            reloaded.account_field_values().get("b292_bio").and_then(|v| v.as_str()),
            Some("Climbs mountains.")
        );
        let reloaded_profile = UserProfile::find(&app.db, id, "b292_member").await.unwrap().unwrap();
        assert_eq!(
            reloaded_profile.fields.get("b292_school").and_then(|v| v.as_str()),
            Some("Alpine U")
        );
    });
}

// =============================================================================
// Visibility per viewer.
// =============================================================================

#[test]
fn field_visibility_is_enforced_per_viewer() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(LOCK.lock().await);

        account_field::add_field(&app.db, "b292_city", "City", "text", None)
            .await
            .expect("add the public field");
        account_field::set_field_setting(&app.db, "b292_city", "visibility", json!("public"))
            .await
            .expect("set public visibility");
        delete_account_field_on_exit(app, "b292_city");

        account_field::add_field(&app.db, "b292_mood", "Mood", "text", None)
            .await
            .expect("add the members field");
        account_field::set_field_setting(&app.db, "b292_mood", "visibility", json!("members"))
            .await
            .expect("set members visibility");
        delete_account_field_on_exit(app, "b292_mood");

        account_field::add_field(&app.db, "b292_ssn", "Secret", "text", None)
            .await
            .expect("add the private field");
        account_field::set_field_setting(&app.db, "b292_ssn", "visibility", json!("private"))
            .await
            .expect("set private visibility");
        delete_account_field_on_exit(app, "b292_ssn");

        let (owner_id, owner_cookies) = user_holding(app, "b292-owner", &[]).await;
        delete_user_on_exit(app, owner_id);
        trovato_kernel::models::User::set_account_fields(
            &app.db,
            owner_id,
            &json!({"b292_city": "Barga", "b292_mood": "curious", "b292_ssn": "0000"}),
        )
        .await
        .unwrap();

        grant_anonymous_on_exit(app, trovato_kernel::routes::user_profile::ACCESS_USER_PROFILES).await;

        // Anonymous: public only.
        let (status, body) = get(app, &format!("/user/{owner_id}"), "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Barga"), "public field shown to anonymous: {body}");
        assert!(!body.contains("curious"), "members field hidden from anonymous: {body}");
        assert!(!body.contains("0000"), "private field hidden from anonymous: {body}");

        // A member (same permission, not the owner): public and members, not private.
        let (_member_id, member_cookies) = user_holding(
            app,
            "b292-viewer",
            &[trovato_kernel::routes::user_profile::ACCESS_USER_PROFILES],
        )
        .await;
        let (status, body) = get(app, &format!("/user/{owner_id}"), &member_cookies).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Barga"), "{body}");
        assert!(body.contains("curious"), "members field shown to a member: {body}");
        assert!(!body.contains("0000"), "private field hidden from a member: {body}");

        // The owner: everything.
        let (status, body) = get(app, &format!("/user/{owner_id}"), &owner_cookies).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Barga") && body.contains("curious") && body.contains("0000"), "{body}");
    });
}

// =============================================================================
// Registration with a required profile-type field.
// =============================================================================

#[test]
fn registration_enforces_a_required_profile_type_field() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(LOCK.lock().await);

        let mut saved_registration = Vec::new();
        for key in ["user_registration", "allow_user_registration"] {
            saved_registration.push((key, SiteConfig::get(&app.db, key).await.ok().flatten()));
        }
        {
            let db = app.db.clone();
            common::defer_cleanup(move || async move {
                for (key, value) in saved_registration {
                    match value {
                        Some(value) => {
                            let _ = SiteConfig::set(&db, key, value).await;
                        }
                        None => {
                            let _ = SiteConfig::delete(&db, key).await;
                        }
                    }
                }
            });
        }
        RegistrationMode::Open.save(&app.db).await.expect("open registration");

        profile_type::create(
            &app.db,
            "b292_signup",
            "Signup profile",
            "",
            true,
            false,
            Vec::new(),
        )
        .await
        .expect("create the profile type");
        delete_profile_type_on_exit(app, "b292_signup");
        profile_type::add_field(&app.db, "b292_signup", "b292_reason", "Reason", "text", None)
            .await
            .expect("add the field");
        profile_type::update_field(&app.db, "b292_signup", "b292_reason", "Reason", true, 1)
            .await
            .expect("mark the field required");

        let ip = test_ip_for("b292-register");
        app.state.rate_limiter().reset("register", &ip).await.ok();

        let (status, form) = get(app, "/user/register", "").await;
        assert_eq!(status, StatusCode::OK, "{form}");
        assert!(
            form.contains("b292_reason"),
            "the required profile field is on the registration form: {form}"
        );
        let fields = common::form_fields(&form, "user_register");

        let name = common::username("b292-applicant");
        common::defer_cleanup({
            let db = app.db.clone();
            let name = name.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE name = $1").bind(&name).execute(&db).await;
            }
        });

        // Without the required field: refused.
        let body_without = format!(
            "username={}&mail={}&password=long-enough-pass-1&confirm_password=long-enough-pass-1&{fields}",
            enc(&name),
            enc(&format!("{name}@example.com"))
        );
        let (status, body) = post_form(app, "/user/register", "", body_without).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM users WHERE name = $1)")
                .bind(&name)
                .fetch_one(&app.db)
                .await
                .unwrap(),
            "no account was created without the required field"
        );

        // With it: created, and the profile saved.
        app.state.rate_limiter().reset("register", &ip).await.ok();
        let (status, form) = get(app, "/user/register", "").await;
        assert_eq!(status, StatusCode::OK, "{form}");
        let fields = common::form_fields(&form, "user_register");
        let body_with = format!(
            "username={}&mail={}&password=long-enough-pass-1&confirm_password=long-enough-pass-1&b292_reason=curiosity&{fields}",
            enc(&name),
            enc(&format!("{name}@example.com"))
        );
        let (status, body) = post_form(app, "/user/register", "", body_with).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Registration successful") || body.contains("verification"), "{body}");

        let id = common::user_id_of(app, &name).await;
        let profile = UserProfile::find(&app.db, id, "b292_signup")
            .await
            .unwrap()
            .expect("the required profile was created at registration");
        assert_eq!(
            profile.fields.get("b292_reason").and_then(|v| v.as_str()),
            Some("curiosity")
        );
    });
}

// =============================================================================
// Import round trip.
// =============================================================================

#[test]
fn import_writes_account_and_profile_fields() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(LOCK.lock().await);

        account_field::add_field(&app.db, "b292_handle", "Handle", "text", None)
            .await
            .expect("add the field");
        delete_account_field_on_exit(app, "b292_handle");

        profile_type::create(&app.db, "b292_author", "Author", "", false, false, Vec::new())
            .await
            .expect("create the profile type");
        delete_profile_type_on_exit(app, "b292_author");
        profile_type::add_field(&app.db, "b292_author", "b292_byline", "Byline", "text", None)
            .await
            .expect("add the field");

        let id = Uuid::now_v7();
        let name = common::username("b292-import");
        delete_user_on_exit(app, id);
        let line = json!({
            "type": "user",
            "id": id,
            "name": name,
            "status": 1,
            "created": 1_700_000_000,
            "fields": {"b292_handle": "@traveler"},
            "profiles": {"b292_author": {"b292_byline": "Staff writer"}},
        });
        let text = format!("{line}\n");

        let report = trovato_kernel::import::import(&app.state, text.as_bytes(), false)
            .await
            .expect("the import succeeds");
        assert_eq!(report.of("user").created, 1, "{report:?}");

        let user = trovato_kernel::models::User::find_by_id(&app.db, id).await.unwrap().unwrap();
        assert_eq!(
            user.account_field_values().get("b292_handle").and_then(|v| v.as_str()),
            Some("@traveler")
        );
        let profile = UserProfile::find(&app.db, id, "b292_author").await.unwrap().expect("profile imported");
        assert_eq!(profile.fields.get("b292_byline").and_then(|v| v.as_str()), Some("Staff writer"));

        // An unknown profile type is refused, and refuses the whole record.
        let bad_id = Uuid::now_v7();
        let bad_line = json!({
            "type": "user",
            "id": bad_id,
            "name": common::username("b292-import-bad"),
            "status": 1,
            "created": 1_700_000_000,
            "profiles": {"b292_does_not_exist": {"x": "y"}},
        });
        let err = trovato_kernel::import::import(&app.state, format!("{bad_line}\n").as_bytes(), false)
            .await
            .expect_err("an unknown profile type refuses the import");
        assert!(format!("{err}").contains("does not exist"), "{err}");
    });
}

// =============================================================================
// Data export.
// =============================================================================

#[test]
fn data_export_includes_account_and_profile_fields() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(LOCK.lock().await);

        account_field::add_field(&app.db, "b292_pronouns", "Pronouns", "text", None)
            .await
            .expect("add the field");
        delete_account_field_on_exit(app, "b292_pronouns");
        profile_type::create(&app.db, "b292_speaker", "Speaker", "", false, false, Vec::new())
            .await
            .expect("create the profile type");
        delete_profile_type_on_exit(app, "b292_speaker");
        profile_type::add_field(&app.db, "b292_speaker", "b292_topic", "Topic", "text", None)
            .await
            .expect("add the field");

        let (id, cookies) = user_holding(app, "b292-export", &[]).await;
        delete_user_on_exit(app, id);
        trovato_kernel::models::User::set_account_fields(&app.db, id, &json!({"b292_pronouns": "they/them"}))
            .await
            .unwrap();
        UserProfile::upsert(&app.db, id, "b292_speaker", &json!({"b292_topic": "Distributed systems"}))
            .await
            .unwrap();

        app.state.rate_limiter().reset("data_export", &id.to_string()).await.ok();
        let (status, body) = get(app, "/user/data-export", &cookies).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let data: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
        assert_eq!(
            data["account"]["fields"]["b292_pronouns"].as_str(),
            Some("they/them"),
            "{data}"
        );
        let profiles = data["profiles"].as_array().expect("profiles array");
        let speaker = profiles
            .iter()
            .find(|p| p["profile_type"] == "b292_speaker")
            .expect("the speaker profile is in the export");
        assert_eq!(speaker["fields"]["b292_topic"].as_str(), Some("Distributed systems"));
    });
}

// =============================================================================
// People directory: filter and sort by an account field.
// =============================================================================

#[test]
fn the_people_directory_filters_and_sorts_by_an_account_field() {
    run_test(async {
        let app = shared_app().await;
        common::hold_until_cleanup(LOCK.lock().await);

        account_field::add_field(&app.db, "b292_team", "Team", "text", None)
            .await
            .expect("add the field");
        account_field::set_field_setting(&app.db, "b292_team", "visibility", json!("public"))
            .await
            .unwrap();
        delete_account_field_on_exit(app, "b292_team");

        let (red_id, _) = user_holding(app, "b292-red", &[]).await;
        delete_user_on_exit(app, red_id);
        trovato_kernel::models::User::set_account_fields(&app.db, red_id, &json!({"b292_team": "red"}))
            .await
            .unwrap();
        let (blue_id, _) = user_holding(app, "b292-blue", &[]).await;
        delete_user_on_exit(app, blue_id);
        trovato_kernel::models::User::set_account_fields(&app.db, blue_id, &json!({"b292_team": "blue"}))
            .await
            .unwrap();

        grant_anonymous_on_exit(app, trovato_kernel::routes::user_profile::ACCESS_USER_PROFILES).await;

        let (status, body) = get(app, "/people?b292_team=red", "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("red"), "{body}");
        assert!(!body.contains(">blue<"), "{body}");

        let (status, body) = get(app, "/people?sort=b292_team&order=asc", "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let blue_at = body.find("blue").expect("blue listed");
        let red_at = body.find("red").expect("red listed");
        assert!(blue_at < red_at, "ascending order puts blue before red: {body}");
    });
}
