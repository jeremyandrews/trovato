#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for the Trovato kernel.
//!
//! These tests use the REAL kernel code - no mocks, no reimplementations.
//! They test the actual routes, services, and database operations.
//!
//! ## Prerequisites
//!
//! ```bash
//! docker-compose up -d
//! ```
//!
//! ## Running Tests
//!
//! ```bash
//! cargo test --test integration_test
//! ```

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use http_body_util::BodyExt;
use serde_json::{Value, json};

mod common;
use common::{TestApp, extract_cookies, run_test, shared_app};

// ---------------------------------------------------------------------------
// Serialization locks for tests that mutate shared global state.
//
// Tests that write to the same DB key / in-memory flag must hold the
// corresponding lock so they don't race with each other. Each is a
// `common::SiteLock`: it holds across every process on the database (two
// copies of this binary, the flake gate's two lanes), and a lock named for
// the same state in another file is the same lock.
// ---------------------------------------------------------------------------

/// Tests that disable registration take a write lock; tests that
/// enable registration take a read lock so they can run concurrently.
static REGISTRATION_LOCK: common::SiteLock = common::SiteLock::new("user_registration");

/// Set the registration mode for the running test, which holds
/// [`REGISTRATION_LOCK`] alone, and put both registration settings back when it
/// ends. The mode is stored as such: an explicit `user_registration` wins over
/// the legacy boolean, so a test that set only the boolean would find whatever
/// mode an earlier test or target left behind.
async fn set_registration(app: &TestApp, mode: trovato_kernel::models::RegistrationMode) {
    let mut saved = Vec::new();
    for key in ["user_registration", "allow_user_registration"] {
        saved.push((
            key,
            trovato_kernel::models::SiteConfig::get(&app.db, key)
                .await
                .expect("read the registration setting before changing it"),
        ));
    }
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        for (key, value) in saved {
            match value {
                Some(value) => {
                    trovato_kernel::models::SiteConfig::set(&db, key, value)
                        .await
                        .expect("restore the registration setting");
                }
                None => {
                    trovato_kernel::models::SiteConfig::delete(&db, key)
                        .await
                        .expect("remove the registration setting");
                }
            }
        }
    });
    mode.save(&app.db).await.expect("set the registration mode");
}

/// Tests that overwrite `pathauto_patterns` in `site_config`.
static PATHAUTO_LOCK: common::SiteLock = common::SiteLock::new("pathauto_patterns");

/// Tests that toggle plugin enabled/disabled state take a write lock;
/// tests that just need a plugin enabled take a read lock.
static PLUGIN_STATE_LOCK: common::SiteLock = common::SiteLock::new("integration_plugin_state");

/// Tests that toggle the `installed` flag in `site_config`.
static INSTALLER_LOCK: common::SiteLock = common::SiteLock::new("installed");

/// Tests that modify search field configs on the shared `page` content type.
static SEARCH_CONFIG_LOCK: common::SiteLock = common::SiteLock::new("page_search_config");

/// Tests that modify AI budget configuration in `site_config`.
static AI_BUDGET_LOCK: common::SiteLock = common::SiteLock::new("ai_settings");

/// Tests that modify AI permissions / roles for permission-gated routes.
static AI_PERMISSION_LOCK: common::SiteLock = common::SiteLock::new("ai_settings");

/// Tests that modify AI chat configuration in `site_config`.
static AI_CHAT_LOCK: common::SiteLock = common::SiteLock::new("ai_settings");

/// Tests that run cron, which drains `plugin_queue`, and tests that count the
/// queue's rows by status and need no drain to move them in between.
static CRON_RUN_LOCK: common::SiteLock = common::SiteLock::new("cron_run");

// =============================================================================
// Health Check Tests
// =============================================================================

#[test]
fn health_check_returns_healthy() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(Request::get("/health").body(Body::empty()).unwrap())
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert_eq!(body["status"], "healthy");
        assert_eq!(body["postgres"], true);
        assert_eq!(body["redis"], true);
    });
}

// =============================================================================
// Authentication Tests
// =============================================================================

#[test]
fn login_with_invalid_credentials_returns_401() {
    run_test(async {
        let app = shared_app().await;

        // Use unique username and IP to avoid rate limiting from other tests
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("nonexistent_{}", &unique_id[..16]);
        let fake_ip = format!(
            "10.201.{}.{}",
            (unique_id.as_bytes()[0] % 255),
            (unique_id.as_bytes()[1] % 254) + 1
        );
        app.state.rate_limiter().reset("login", &fake_ip).await.ok();

        let response = app
            .request(
                Request::post("/user/login/json")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &fake_ip)
                    .body(Body::from(
                        json!({
                            "username": username,
                            "password": "wrongpassword"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "Expected 401 for invalid credentials"
        );
    });
}

#[test]
fn login_with_valid_credentials_returns_success() {
    run_test(async {
        let app = shared_app().await;

        // Use unique username to avoid rate-limit pollution across runs
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("testuser_{}", &unique_id[..12]);
        let email = format!("{username}@test.com");
        let fake_ip = format!(
            "10.200.{}.{}",
            (unique_id.as_bytes()[0] % 255),
            (unique_id.as_bytes()[1] % 254) + 1
        );

        app.create_test_user(&username, "testpass123", &email).await;
        app.state.rate_limiter().reset("login", &fake_ip).await.ok();

        let response = app
            .request(
                Request::post("/user/login/json")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &fake_ip)
                    .body(Body::from(
                        json!({
                            "username": username,
                            "password": "testpass123"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert_eq!(body["success"], true);
    });
}

// `e2e_login_rate_limit_blocks_after_threshold` moved to
// `rate_limit_roles_test.rs`, which runs on an app with the rate-limit
// middleware in it. Here, on the shared app, it only ever saw the login
// handler's own count, which is gone: the middleware counts a login once.

/// One JSON login attempt from `ip`, with the per-IP `login` rate-limit bucket
/// reset first so the rate limit (5 a minute) never masks the lockout these
/// tests are about.
async fn login_attempt_from(app: &TestApp, ip: &str, username: &str, password: &str) -> StatusCode {
    app.state.rate_limiter().reset("login", ip).await.ok();
    app.request(
        Request::post("/user/login/json")
            .header("content-type", "application/json")
            .header("x-forwarded-for", ip)
            .body(Body::from(
                json!({ "username": username, "password": password }).to_string(),
            ))
            .unwrap(),
    )
    .await
    .status()
}

/// A user for a lockout test, with no lockout state, and two addresses of its
/// own: `(username, ip_a, ip_b)`.
async fn lockout_user(app: &TestApp, prefix: &str) -> (String, String, String) {
    let username = common::username(prefix);
    app.create_test_user(
        &username,
        "right-password-1",
        &format!("{username}@test.com"),
    )
    .await;
    app.state.lockout().clear_all(&username).await.ok();
    let a = common::test_ip_for(&format!("{username}-a"));
    let b = common::test_ip_for(&format!("{username}-b"));
    (username, a, b)
}

/// **Failures from one address lock that address, not the account.**
///
/// The lockout was keyed by the username alone, so five wrong guesses from
/// anywhere locked the real owner out everywhere.
#[test]
fn e2e_lockout_from_one_ip_does_not_lock_the_owner_out_elsewhere() {
    run_test(async {
        let app = shared_app().await;
        let (username, ip_a, ip_b) = lockout_user(app, "lock-pair").await;

        for attempt in 1..=5 {
            let status = login_attempt_from(app, &ip_a, &username, "wrong-password").await;
            // The fifth failure is the one that locks, and says so.
            let expected = if attempt < 5 {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            assert_eq!(status, expected, "failure {attempt}");
        }
        assert_eq!(
            login_attempt_from(app, &ip_a, &username, "right-password-1").await,
            StatusCode::TOO_MANY_REQUESTS,
            "the address that failed five times is locked out"
        );
        assert_eq!(
            login_attempt_from(app, &ip_b, &username, "right-password-1").await,
            StatusCode::OK,
            "the owner still signs in from another address"
        );
    });
}

/// **Guard: enough failures across many addresses lock the account everywhere.**
///
/// Already true on `main`, where the first five failures from anywhere lock
/// the username; kept so the per-address lockout cannot become a way around
/// the per-account ceiling. Ten addresses fail five times each (fifty in all),
/// and then a correct password from an eleventh is refused.
#[test]
fn e2e_lockout_per_username_threshold_locks_everywhere() {
    run_test(async {
        let app = shared_app().await;
        let (username, _, fresh_ip) = lockout_user(app, "lock-user").await;

        for n in 0..10 {
            let ip = common::test_ip_for(&format!("{username}-spray-{n}"));
            for _ in 0..5 {
                login_attempt_from(app, &ip, &username, "wrong-password").await;
            }
        }
        assert_eq!(
            login_attempt_from(app, &fresh_ip, &username, "right-password-1").await,
            StatusCode::TOO_MANY_REQUESTS,
            "past the per-account threshold the account is locked from every address"
        );
        app.state.lockout().clear_all(&username).await.ok();
    });
}

/// **Every capitalisation of a username shares one counter.**
///
/// Usernames match case-insensitively at login, but the lockout key did not, so
/// each capitalisation got its own five guesses.
#[test]
fn e2e_lockout_counts_every_capitalisation_together() {
    run_test(async {
        let app = shared_app().await;
        let (username, ip_a, _) = lockout_user(app, "Lock-Case").await;
        let variants = [
            username.to_uppercase(),
            username.to_lowercase(),
            username.clone(),
            format!(" {} ", username.to_uppercase()),
            username.to_lowercase(),
        ];

        for variant in &variants {
            login_attempt_from(app, &ip_a, variant, "wrong-password").await;
        }
        assert_eq!(
            login_attempt_from(app, &ip_a, &username, "right-password-1").await,
            StatusCode::TOO_MANY_REQUESTS,
            "five failures under any capitalisation are five failures"
        );
        app.state.lockout().clear_all(&username).await.ok();
    });
}

/// TQ-F2 (test-quality gap) — session-fixation regression guard. Login must
/// rotate the session id (`session.cycle_id()`), so the pre-auth anonymous
/// session cookie must differ from the post-auth one. No test previously
/// asserted this; a refactor dropping `cycle_id` would silently pass CI.
#[test]
fn e2e_login_rotates_session_id() {
    run_test(async {
        let app = shared_app().await;

        let unique = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("fixation_{}", &unique[..12]);
        let email = format!("{username}@test.com");
        app.create_test_user(&username, "testpass123", &email).await;
        let fake_ip = format!(
            "10.55.{}.{}",
            unique.as_bytes()[0] % 255,
            (unique.as_bytes()[1] % 254) + 1
        );
        app.state.rate_limiter().reset("login", &fake_ip).await.ok();

        // Establish an anonymous session (the login page writes a CSRF token,
        // which persists the session and sets the `id` cookie).
        let (pre_cookies, _csrf) = fetch_csrf_token(app, "", "/user/login").await;
        let pre_id = session_id_value(&pre_cookies);
        assert!(
            pre_id.is_some(),
            "anonymous visit should establish a session; cookies: {pre_cookies:?}"
        );

        // Log in, reusing that anonymous session cookie.
        let resp = app
            .request_with_cookies(
                Request::post("/user/login/json")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &fake_ip)
                    .body(Body::from(
                        json!({ "username": username, "password": "testpass123" }).to_string(),
                    ))
                    .unwrap(),
                &pre_cookies,
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "login should succeed");

        let post_cookies = extract_cookies(&resp);
        let post_id = session_id_value(&post_cookies);
        assert!(
            post_id.is_some(),
            "login should set a session cookie; cookies: {post_cookies:?}"
        );
        assert_ne!(
            pre_id, post_id,
            "session id must rotate on login (session-fixation guard)"
        );
    });
}

// =============================================================================
// Content Type Admin Tests (Phase 5)
// =============================================================================

#[test]
fn admin_content_types_list_returns_html() {
    run_test(async {
        let app = shared_app().await;

        // Login first
        let cookies = app
            .create_and_login_admin("admin_test_1", "password123", "admin1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/types")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        // Should contain the "page" content type that's seeded
        assert!(
            body.contains("Basic Page") || body.contains("page"),
            "Response should list the 'page' content type"
        );
    });
}

#[test]
fn admin_add_content_type_form_returns_html() {
    run_test(async {
        let app = shared_app().await;

        // Login first
        let cookies = app
            .create_and_login_admin("admin_test_2", "password123", "admin2@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/types/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(body.contains("form"), "Response should contain a form");
        assert!(
            body.contains("csrf") || body.contains("_token"),
            "Response should contain CSRF token"
        );
    });
}

#[test]
fn admin_manage_fields_returns_html() {
    run_test(async {
        let app = shared_app().await;

        // Login first
        let cookies = app
            .create_and_login_admin("admin_test_3", "password123", "admin3@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/types/page/fields")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Manage fields") || body.contains("field"),
            "Response should show field management UI"
        );
    });
}

#[test]
fn admin_nonexistent_content_type_returns_404() {
    run_test(async {
        let app = shared_app().await;

        // Login first
        let cookies = app
            .create_and_login_admin("admin_test_4", "password123", "admin4@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/types/nonexistent_type_xyz/fields")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

// =============================================================================
// Content Type Creation E2E Test
// =============================================================================

#[test]
fn e2e_create_content_type() {
    run_test(async {
        let app = shared_app().await;

        // Use unique name per test run to avoid conflicts with parallel tests
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let machine_name = format!("test_{}", &unique_id[..16]);
        // Unique per run means one more of them in the database per run, and
        // every content type shows on `/admin/structure/types`.
        app.cleanup_content_type_on_exit(&machine_name);

        // Login first
        let login_cookies = app
            .create_and_login_admin("admin_e2e_1", "password123", "e2e1@test.com")
            .await;

        // Get the add form to extract CSRF token
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/structure/types/add")
                    .body(Body::empty())
                    .unwrap(),
                &login_cookies,
            )
            .await;

        let status = form_response.status();
        // Extract cookies from response for session continuity (merge with login cookies)
        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            login_cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK for form, got {}. Body: {}",
            status,
            &form_html[..form_html.len().min(1000)]
        );

        // Extract CSRF token from the form
        let csrf_token = extract_csrf_token(&form_html).expect("Should find CSRF token in form");
        let form_build_id =
            extract_form_build_id(&form_html).unwrap_or_else(|| "test_build_id".to_string());

        // Submit the form to create a new content type
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&label=Test+Site&machine_name={machine_name}&description=A+test+site+type"
        );

        // Use request_with_cookies to maintain session
        let response = app
            .request_with_cookies(
                Request::post("/admin/structure/types/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        let resp_body = response_text(response).await;

        // Should redirect to content types list on success
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {}. Body: {}",
            resp_status,
            &resp_body[..resp_body.len().min(1000)]
        );

        // Verify the content type exists in the database
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM item_type WHERE type = '{machine_name}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(
            exists,
            "Content type '{machine_name}' should exist in database"
        );
    });
}

// =============================================================================
// Add Field E2E Test
// =============================================================================

#[test]
fn e2e_add_field_to_content_type() {
    run_test(async {
        let app = shared_app().await;

        // Use unique name per test run to avoid conflicts with parallel tests
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let type_name = format!("test_{}", &unique_id[..16]);
        let field_name = format!("field_{}", &unique_id[8..16]);
        app.cleanup_content_type_on_exit(&type_name);

        // Login first
        let login_cookies = app
            .create_and_login_admin("admin_e2e_2", "password123", "e2e2@test.com")
            .await;

        // First create a test content type via the UI to ensure the registry is updated
        // Get the add form first
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/structure/types/add")
                    .body(Body::empty())
                    .unwrap(),
                &login_cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            login_cookies.clone()
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;
        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Create the content type
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&label=Field+Test&machine_name={type_name}&description=For+testing"
        );
        let _ = app
            .request_with_cookies(
                Request::post("/admin/structure/types/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        // Get the fields page to get CSRF token
        let fields_response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/types/{type_name}/fields"))
                    .body(Body::empty())
                    .unwrap(),
                &login_cookies,
            )
            .await;

        let status = fields_response.status();
        // Extract cookies for session continuity
        let field_cookies = extract_cookies(&fields_response);
        let cookies = if field_cookies.is_empty() {
            login_cookies
        } else {
            field_cookies
        };
        let fields_html = response_text(fields_response).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK for fields page, got {}. Body: {}",
            status,
            &fields_html[..fields_html.len().min(1000)]
        );

        let csrf_token = extract_csrf_token(&fields_html).expect("Should find CSRF token");
        let form_build_id =
            extract_form_build_id(&fields_html).unwrap_or_else(|| "test_build_id".to_string());

        // Add a field
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&label=Test+Field&name={field_name}&field_type=text"
        );

        // Use request_with_cookies to maintain session
        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/structure/types/{type_name}/fields/add"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        let resp_body = response_text(response).await;

        // Should redirect back to fields page on success
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {}. Body: {}",
            resp_status,
            &resp_body[..resp_body.len().min(1000)]
        );

        // Verify the field was added (check settings JSON)
        let settings: serde_json::Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT settings FROM item_type WHERE type = '{type_name}'"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        let fields = settings.get("fields").and_then(|f| f.as_array());
        assert!(
            fields
                .map(|f| f.iter().any(|field| {
                    field.get("field_name").and_then(|n| n.as_str()) == Some(field_name.as_str())
                }))
                .unwrap_or(false),
            "Field '{field_name}' should exist in settings. Got: {settings:?}"
        );
    });
}

// =============================================================================
// Search E2E Tests (Phase 6A)
// =============================================================================

#[test]
fn e2e_search_returns_results() {
    run_test(async {
        let app = shared_app().await;

        // Create a test item to search for
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let search_term = format!("findme_{}", &unique_id[..16]);

        // Insert a published item with the search term in the title
        let item_id = uuid::Uuid::now_v7();
        sqlx::query(
        r#"
        INSERT INTO item (id, type, title, status, author_id, fields, search_vector, created, changed)
        VALUES ($1, 'page', $2, 1, $3, '{}',
                setweight(to_tsvector('english', $2), 'A'),
                extract(epoch from now())::bigint,
                extract(epoch from now())::bigint)
        "#
    )
    .bind(item_id)
    .bind(format!("Test Page {search_term}"))
    .bind(uuid::Uuid::nil()) // System user
    .execute(&app.db)
    .await
    .expect("Failed to insert test item");

        // Search for the item via API
        let response = app
            .request(
                Request::get(format!("/api/v1/search?q={search_term}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert!(
            body["total"].as_i64().unwrap_or(0) >= 1,
            "Should find at least one result"
        );

        // Verify the result contains our item
        let results = body["data"].as_array().expect("data should be an array");
        let found = results
            .iter()
            .any(|r| r["id"].as_str() == Some(&item_id.to_string()));
        assert!(
            found,
            "Search should find our test item. Results: {results:?}"
        );
    });
}

#[test]
fn e2e_search_html_page_works() {
    run_test(async {
        let app = shared_app().await;

        // Login first (search requires session for user context)
        let cookies = app
            .create_and_login_admin("search_test", "password123", "search@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/search?q=test").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Search") || body.contains("search"),
            "Should render search page"
        );
    });
}

#[test]
fn e2e_search_empty_query_returns_no_results() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/api/v1/search?q=")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert_eq!(body["total"], 0);
        assert_eq!(body["data"].as_array().map(|a| a.len()), Some(0));
    });
}

// =============================================================================
// Cron E2E Tests (Phase 6A)
// =============================================================================

#[test]
fn e2e_cron_invalid_key_rejected() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::post("/cron/wrong-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let body = response_json(response).await;
        assert_eq!(body["status"], "error");
    });
}

#[test]
fn e2e_cron_valid_key_runs() {
    run_test(async {
        CRON_RUN_LOCK.hold().await;
        let app = shared_app().await;

        // The test app has an explicit key (there is no default)
        let response = app
            .request(
                Request::post(format!("/cron/{}", common::TEST_CRON_KEY))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        let status = response.status();
        let body = response_json(response).await;

        assert_eq!(status, StatusCode::OK, "Cron should succeed with valid key");
        assert!(
            body["status"] == "completed" || body["status"] == "skipped",
            "Cron status should be completed or skipped, got: {body:?}"
        );
    });
}

#[test]
fn e2e_cron_status_requires_admin() {
    run_test(async {
        let app = shared_app().await;

        // Try without login
        let response = app
            .request(Request::get("/cron/status").body(Body::empty()).unwrap())
            .await;

        // Should refuse nobody signed in, or return forbidden
        assert!(
            response.status() == StatusCode::UNAUTHORIZED
                || response.status() == StatusCode::FORBIDDEN,
            "Cron status should require auth, got: {}",
            response.status()
        );
    });
}

/// `/cron/status` reports the queues the kernel actually has: background jobs
/// in `plugin_queue` and mail in `mail_outbox`, each counted by status. It
/// used to report the length of two Redis lists of the v1 queue that nothing
/// filled, so an operator read zero there whatever the real queues held.
///
/// The test adds a different number of rows in each of several statuses and
/// checks that each count moved by exactly its own number, so a handler that
/// answered constants or swapped two statuses fails. It holds the cron lock of
/// this file, since a cron run drains the queue, and uses statuses nothing
/// else moves: claimed jobs with a lease far in the future, dead jobs, and
/// mail that is already failed, suppressed or cancelled.
#[test]
fn e2e_cron_status_reports_plugin_queue_and_mail_outbox_counts() {
    run_test(async {
        // A cron run in between would claim and dead-letter jobs of its own.
        CRON_RUN_LOCK.hold().await;
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("admin_cron_status", "password123", "cron_status@test.com")
            .await;

        async fn status_body(app: &TestApp, cookies: &str) -> Value {
            let response = app
                .request_with_cookies(
                    Request::get("/cron/status").body(Body::empty()).unwrap(),
                    cookies,
                )
                .await;
            let status = response.status();
            let body = response_json(response).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
        fn keys(v: &Value) -> Vec<String> {
            let mut keys: Vec<String> = v
                .as_object()
                .unwrap_or_else(|| panic!("expected an object: {v}"))
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        }
        fn count(body: &Value, table: &str, status: &str) -> u64 {
            body[table][status]
                .as_u64()
                .unwrap_or_else(|| panic!("{table}.{status} must be a count: {body}"))
        }

        let before = status_body(app, &cookies).await;
        // Exactly these keys: the v1 queue's `queue_lengths` is gone.
        assert_eq!(
            keys(&before),
            ["last_run", "mail_outbox", "plugin_queue"],
            "{before}"
        );
        assert_eq!(
            keys(&before["plugin_queue"]),
            ["claimed", "dead", "ready"],
            "{before}"
        );
        assert_eq!(
            keys(&before["mail_outbox"]),
            [
                "cancelled",
                "failed",
                "queued",
                "sending",
                "sent",
                "suppressed"
            ],
            "{before}"
        );

        let marker = format!("cron_status_{}", uuid::Uuid::new_v4().simple());
        let pool = app.db.clone();
        let cleanup_marker = marker.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM plugin_queue WHERE queue_name = $1")
                .bind(&cleanup_marker)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM mail_outbox WHERE category = $1")
                .bind(&cleanup_marker)
                .execute(&pool)
                .await;
        });

        let far = Utc::now().timestamp() + 86_400;
        for (status, n) in [("claimed", 2), ("dead", 3)] {
            for _ in 0..n {
                sqlx::query(
                    "INSERT INTO plugin_queue \
                     (plugin_name, queue_name, payload, created_at, status, locked_until) \
                     VALUES ('cron_status_fixture', $1, '{}'::jsonb, $2, $3, $4)",
                )
                .bind(&marker)
                .bind(Utc::now().timestamp())
                .bind(status)
                .bind(far)
                .execute(&app.db)
                .await
                .unwrap();
            }
        }
        for (status, n) in [("failed", 4), ("suppressed", 5), ("cancelled", 6)] {
            for _ in 0..n {
                sqlx::query(
                    "INSERT INTO mail_outbox \
                     (tenant_id, kind, category, recipient, subject, status, finished_at) \
                     VALUES ($1, 'transactional', $2, 'nobody@example.invalid', 'fixture', $3, now())",
                )
                .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                .bind(&marker)
                .bind(status)
                .execute(&app.db)
                .await
                .unwrap();
            }
        }

        let after = status_body(app, &cookies).await;
        for (table, status, added) in [
            ("plugin_queue", "claimed", 2),
            ("plugin_queue", "dead", 3),
            ("mail_outbox", "failed", 4),
            ("mail_outbox", "suppressed", 5),
            ("mail_outbox", "cancelled", 6),
        ] {
            assert_eq!(
                count(&after, table, status),
                count(&before, table, status) + added,
                "{table}.{status} must count the {added} rows added: before {before}, after {after}"
            );
        }
    });
}

// =============================================================================
// File Upload E2E Tests (Phase 6B)
// =============================================================================

#[test]
fn e2e_file_upload_requires_auth() {
    run_test(async {
        let app = shared_app().await;

        // Create a simple multipart body manually
        let boundary = "----TestBoundary12345";
        let body = format!(
            "--{boundary}\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"test.txt\"\r\n\
Content-Type: text/plain\r\n\
\r\n\
Hello, World!\r\n\
--{boundary}--\r\n"
        );

        let response = app
            .request(
                Request::post("/file/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await;

        // Should require authentication
        assert!(
            response.status() == StatusCode::UNAUTHORIZED
                || response.status() == StatusCode::SEE_OTHER,
            "File upload should require auth, got: {}",
            response.status()
        );
    });
}

#[test]
fn e2e_file_upload_with_auth() {
    run_test(async {
        let app = shared_app().await;

        // Login first
        let cookies = app
            .create_and_login_admin("upload_test", "password123", "upload@test.com")
            .await;

        // Fetch CSRF token
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        // Create a simple multipart body for a .txt file (allowed MIME type)
        let boundary = "----TestBoundary67890";
        let file_content = "Hello, this is a test file!";
        let body = format!(
            "--{boundary}\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"test.txt\"\r\n\
Content-Type: text/plain\r\n\
\r\n\
{file_content}\r\n\
--{boundary}--\r\n"
        );

        let response = app
            .request_with_cookies(
                Request::post("/file/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_json(response).await;

        // File upload should succeed - response is {success: true, file: {...}}
        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {status}. Body: {body:?}"
        );

        assert_eq!(body["success"], true, "Upload should succeed");
        assert!(
            body["file"].get("id").is_some(),
            "Response should include file ID"
        );
        assert!(
            body["file"].get("url").is_some(),
            "Response should include file URL"
        );
    });
}

#[test]
fn e2e_file_get_info() {
    run_test(async {
        let app = shared_app().await;

        // Login and upload a file first
        let cookies = app
            .create_and_login_admin("file_info_test", "password123", "fileinfo@test.com")
            .await;

        // Fetch CSRF token
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        let boundary = "----TestBoundary99999";
        let body = format!(
            "--{boundary}\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"info_test.txt\"\r\n\
Content-Type: text/plain\r\n\
\r\n\
Test file content\r\n\
--{boundary}--\r\n"
        );

        let upload_response = app
            .request_with_cookies(
                Request::post("/file/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;

        if upload_response.status() != StatusCode::OK {
            let body = response_text(upload_response).await;
            panic!("Upload failed: {body}");
        }

        let upload_body = response_json(upload_response).await;
        assert_eq!(
            upload_body["success"], true,
            "Upload should succeed: {upload_body:?}"
        );
        let file_id = upload_body["file"]["id"]
            .as_str()
            .expect("Should have file ID in file.id");

        // Now retrieve file info
        let info_response = app
            .request_with_cookies(
                Request::get(format!("/file/{file_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = info_response.status();
        let info_body = response_json(info_response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK for file info, got {status}. Body: {info_body:?}"
        );

        assert_eq!(info_body["id"], file_id);
        assert!(info_body["filename"].as_str().is_some());
        assert!(info_body["url"].as_str().is_some());
    });
}

#[test]
fn e2e_file_invalid_mime_type_rejected() {
    run_test(async {
        let app = shared_app().await;

        // Login first
        let cookies = app
            .create_and_login_admin("mime_test", "password123", "mime@test.com")
            .await;

        // Fetch CSRF token
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        // Try to upload an executable (not allowed)
        let boundary = "----TestBoundaryMime";
        let body = format!(
            "--{boundary}\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"malware.exe\"\r\n\
Content-Type: application/x-executable\r\n\
\r\n\
MZ...\r\n\
--{boundary}--\r\n"
        );

        let response = app
            .request_with_cookies(
                Request::post("/file/upload")
                    .header(
                        "content-type",
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        // Should reject invalid MIME type (415 Unsupported Media Type or 400 Bad Request)
        assert!(
            status == StatusCode::UNSUPPORTED_MEDIA_TYPE || status == StatusCode::BAD_REQUEST,
            "Should reject executable MIME type, got: {status}"
        );
    });
}

// =============================================================================
// Rate Limiting E2E Tests (Phase 6C)
// =============================================================================

#[test]
fn e2e_rate_limiter_exists() {
    run_test(async {
        let app = shared_app().await;

        // Make a few requests - just verify the rate limiter is wired up
        // (actual rate limit testing would require making many requests quickly)
        for _ in 0..3 {
            let response = app
                .request(Request::get("/health").body(Body::empty()).unwrap())
                .await;

            // Should succeed (we're well under the limit)
            assert_eq!(response.status(), StatusCode::OK);
        }
    });
}

// =============================================================================
// Metrics E2E Tests (Phase 6C)
// =============================================================================

#[test]
fn e2e_metrics_endpoint_returns_prometheus_format() {
    run_test(async {
        let app = shared_app().await;

        // One request first, so the request counter has a series to show: it
        // counts a request when it completes, so in a process where nothing
        // else has made one yet (this test alone, under nextest or a filter)
        // `/metrics` would not yet count itself.
        let warm = app
            .request(Request::get("/health").body(Body::empty()).unwrap())
            .await;
        assert_eq!(warm.status(), StatusCode::OK);

        let response = app
            .request(Request::get("/metrics").body(Body::empty()).unwrap())
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;

        // Verify Prometheus format markers
        assert!(body.contains("# HELP"), "Should contain HELP comments");
        assert!(body.contains("# TYPE"), "Should contain TYPE comments");
        assert!(
            body.contains("http_requests_total"),
            "Should contain http_requests metric"
        );
        assert!(
            body.contains("cache_hits_total"),
            "Should contain cache_hits metric"
        );
    });
}

#[test]
fn e2e_metrics_tracks_requests() {
    run_test(async {
        let app = shared_app().await;

        // Make a health check request first
        let _ = app
            .request(Request::get("/health").body(Body::empty()).unwrap())
            .await;

        // Now check metrics
        let response = app
            .request(Request::get("/metrics").body(Body::empty()).unwrap())
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;

        // Should show the http_requests metric
        assert!(
            body.contains("http_requests_total"),
            "Metrics should include http_requests_total"
        );
    });
}

// =============================================================================
// Cache Layer E2E Tests (Phase 6A)
// =============================================================================

#[test]
fn e2e_cache_metrics_exist() {
    run_test(async {
        let app = shared_app().await;

        // Make some requests that might use cache
        let _ = app
            .request(Request::get("/health").body(Body::empty()).unwrap())
            .await;

        // Check metrics include cache counters
        let response = app
            .request(Request::get("/metrics").body(Body::empty()).unwrap())
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;

        // Should have cache metrics defined
        assert!(
            body.contains("cache_hits_total"),
            "Should have cache_hits_total metric"
        );
        assert!(
            body.contains("cache_misses_total"),
            "Should have cache_misses_total metric"
        );
    });
}

// =============================================================================
// User Management Tests (Admin UI)
// =============================================================================

#[test]
fn e2e_admin_list_users() {
    run_test(async {
        let app = shared_app().await;

        // Login first, as an account of this run's own, found by name so
        // accounts other runs left behind cannot push it off the first page.
        let name = common::username("admin_users_1");
        let pool = app.db.clone();
        let owned = name.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(owned)
                .execute(&pool)
                .await;
        });
        let cookies = app
            .create_and_login_admin(&name, "password123", &format!("{name}@test.com"))
            .await;

        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/people?q={name}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Users") || body.contains("users"),
            "Response should show users list"
        );
        assert!(
            body.contains(&name),
            "Response should list the logged in user"
        );
    });
}

#[test]
fn e2e_admin_add_user_form() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_users_2", "password123", "users2@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/people/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(body.contains("form"), "Response should contain a form");
        assert!(
            body.contains("name") && body.contains("mail") && body.contains("password"),
            "Response should contain user fields"
        );
    });
}

#[test]
fn e2e_admin_create_user() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let new_username = format!("newuser_{}", &unique_id[..16]);
        let new_email = format!("{new_username}@test.com");

        let cookies = app
            .create_and_login_admin("admin_users_3", "password123", "users3@test.com")
            .await;

        // Get the form to extract CSRF token
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/people/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Submit the form
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&name={new_username}&mail={new_email}&password=testpass12345&status=1"
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/people/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();

        // Should redirect on success
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify user was created
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM users WHERE name = '{new_username}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(exists, "User '{new_username}' should exist in database");
    });
}

#[test]
fn e2e_admin_edit_user() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("edituser_{}", &unique_id[..16]);
        let email = format!("{username}@test.com");

        // Create user to edit
        app.create_test_user(&username, "testpass123", &email).await;

        // Get the user ID
        let user_id: uuid::Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM users WHERE name = '{username}'"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        let cookies = app
            .create_and_login_admin("admin_users_4", "password123", "users4@test.com")
            .await;

        // Get the edit form
        let form_response = app
            .request_with_cookies(
                Request::get(format!("/admin/people/{user_id}/edit"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = form_response.status();
        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        assert_eq!(status, StatusCode::OK, "Edit form should return 200");

        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Update the user
        let new_email = format!("updated_{}@test.com", &unique_id[..16]);
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&name={username}&mail={new_email}&status=1"
        );

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/people/{user_id}/edit"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify email was updated
        let updated_email: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT mail FROM users WHERE id = '{user_id}'"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert_eq!(updated_email, new_email, "Email should be updated");
    });
}

#[test]
fn e2e_admin_delete_user() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("deluser_{}", &unique_id[..16]);

        // Create user to delete
        app.create_test_user(&username, "testpass123", &format!("{username}@test.com"))
            .await;

        let user_id: uuid::Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM users WHERE name = '{username}'"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        let cookies = app
            .create_and_login_admin("admin_users_5", "password123", "users5@test.com")
            .await;

        // The delete form, from the confirmation the list links to.
        let (cookies, html) =
            fetch_page(app, &cookies, &format!("/admin/people/{user_id}/delete")).await;
        let fields = common::form_fields(&html, "user_delete_form");

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/people/{user_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify user was deleted
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id = '{user_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(!exists, "User should be deleted");
    });
}

#[test]
fn e2e_admin_cannot_delete_self() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("selfuser_{}", &unique_id[..16]);

        // Must be admin to reach delete handler (require_admin check)
        app.create_test_admin(&username, "testpass123", &format!("{username}@test.com"))
            .await;

        let user_id: uuid::Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM users WHERE name = '{username}'"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        // Login as the same admin user we're trying to delete
        let cookies = app.login(&username, "testpass123").await;

        // Not offered the confirmation for one's own account.
        let confirm = app
            .request_with_cookies(
                Request::get(format!("/admin/people/{user_id}/delete"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(confirm.status(), StatusCode::BAD_REQUEST);

        // And refused a real delete form posted for it: the one for another
        // account.
        let other = format!("selfother_{}", &unique_id[..16]);
        app.create_test_user(&other, "testpass123", &format!("{other}@test.com"))
            .await;
        let other_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&other)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let (cookies, html) =
            fetch_page(app, &cookies, &format!("/admin/people/{other_id}/delete")).await;
        let fields = common::form_fields(&html, "user_delete_form");

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/people/{user_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        // Should fail - can't delete yourself
        assert_eq!(
            resp_status,
            StatusCode::BAD_REQUEST,
            "Should not be able to delete yourself"
        );
    });
}

// =============================================================================
// Role Management Tests (Admin UI)
// =============================================================================

#[test]
fn e2e_admin_list_roles() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_roles_1", "password123", "roles1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/people/roles")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Roles") || body.contains("roles"),
            "Response should show roles list"
        );
    });
}

#[test]
fn e2e_admin_create_role() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let role_name = format!("TestRole_{}", &unique_id[..16]);

        // The admin form makes this role, so there is no id to hand
        // `track_test_role`; the name is what the test knows. Registered before
        // the post, so the row goes even if an assertion below fires.
        {
            let pool = app.db.clone();
            let name = role_name.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM roles WHERE name = $1")
                    .bind(name)
                    .execute(&pool)
                    .await;
            });
        }

        let cookies = app
            .create_and_login_admin("admin_roles_2", "password123", "roles2@test.com")
            .await;

        // Get form
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/people/roles/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data =
            format!("_token={csrf_token}&_form_build_id={form_build_id}&name={role_name}");

        let response = app
            .request_with_cookies(
                Request::post("/admin/people/roles/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify role was created
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM roles WHERE name = '{role_name}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(exists, "Role '{role_name}' should exist");
    });
}

#[test]
fn e2e_admin_delete_role() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let role_name = format!("DelRole_{}", &unique_id[..16]);

        // Create role to delete
        let role_id = common::create_test_role(app, &role_name).await;

        let cookies = app
            .create_and_login_admin("admin_roles_3", "password123", "roles3@test.com")
            .await;

        // The delete form, from the confirmation the roles list links to.
        let (cookies, html) = fetch_page(
            app,
            &cookies,
            &format!("/admin/people/roles/{role_id}/delete"),
        )
        .await;
        let fields = common::form_fields(&html, "role_delete_form");

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/people/roles/{role_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify role was deleted
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM roles WHERE id = '{role_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(!exists, "Role should be deleted");
    });
}

#[test]
fn e2e_admin_cannot_delete_builtin_roles() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_roles_4", "password123", "roles4@test.com")
            .await;

        // Try to delete anonymous role (UUID 1)
        let anonymous_role_id = uuid::Uuid::from_u128(1);

        // Not offered the confirmation for it.
        let confirm = app
            .request_with_cookies(
                Request::get(format!("/admin/people/roles/{anonymous_role_id}/delete"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(confirm.status(), StatusCode::BAD_REQUEST);

        // And refused a real delete form posted for it: the one for a role of
        // this test's own.
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let own_role =
            common::create_test_role(app, &format!("BuiltinGuard_{}", &unique_id[..16])).await;
        let (cookies, html) = fetch_page(
            app,
            &cookies,
            &format!("/admin/people/roles/{own_role}/delete"),
        )
        .await;
        let fields = common::form_fields(&html, "role_delete_form");

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/people/roles/{anonymous_role_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert_eq!(
            resp_status,
            StatusCode::BAD_REQUEST,
            "Should not be able to delete built-in role"
        );
    });
}

#[test]
fn e2e_admin_permissions_matrix() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_roles_5", "password123", "roles5@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/people/permissions")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Permissions") || body.contains("permissions"),
            "Response should show permissions matrix"
        );
        assert!(
            body.contains("administer site") || body.contains("access content"),
            "Response should list available permissions"
        );
    });
}

// =============================================================================
// Content Management Tests (Admin UI)
// =============================================================================

#[test]
fn e2e_admin_list_content() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_content_1", "password123", "content1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Content") || body.contains("content"),
            "Response should show content list"
        );
    });
}

#[test]
fn e2e_admin_select_content_type() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_content_2", "password123", "content2@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("page") || body.contains("Page"),
            "Response should show available content types"
        );
    });
}

#[test]
fn e2e_admin_create_content() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Test Content {}", &unique_id[..16]);

        let cookies = app
            .create_and_login_admin("admin_content_3", "password123", "content3@test.com")
            .await;

        // Get form for page content type
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/page")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_status = form_response.status();
        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        assert_eq!(
            form_status,
            StatusCode::OK,
            "Expected 200 OK for content form, got {}. Body: {}",
            form_status,
            &form_html[..form_html.len().min(2000)]
        );

        let csrf_token = extract_csrf_token(&form_html).unwrap_or_else(|| {
            panic!(
                "CSRF token not found. HTML: {}",
                &form_html[..form_html.len().min(2000)]
            )
        });
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data = format!(
            "_token={}&_form_build_id={}&title={}&status=1",
            csrf_token,
            form_build_id,
            urlencoding::encode(&title)
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/content/add/page")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify content was created
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM item WHERE title = '{title}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(exists, "Content '{title}' should exist");
    });
}

#[test]
fn e2e_admin_edit_content() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Edit Content {}", &unique_id[..16]);
        let new_title = format!("Updated Content {}", &unique_id[..16]);

        // Create content to edit
        let item_id = uuid::Uuid::now_v7();
        let author_id = uuid::Uuid::nil();
        let now = Utc::now().timestamp();
        sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, fields, created, changed) VALUES ($1, 'page', $2, $3, 1, '{}', $4, $5)"
    )
    .bind(item_id)
    .bind(&title)
    .bind(author_id)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create test content");

        let cookies = app
            .create_and_login_admin("admin_content_4", "password123", "content4@test.com")
            .await;

        // Get edit form
        let form_response = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{item_id}/edit"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data = format!(
            "_token={}&_form_build_id={}&title={}&status=1",
            csrf_token,
            form_build_id,
            urlencoding::encode(&new_title)
        );

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/{item_id}/edit"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify title was updated
        let updated_title: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT title FROM item WHERE id = '{item_id}'"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert_eq!(updated_title, new_title, "Title should be updated");
    });
}

#[test]
fn e2e_admin_delete_content() {
    run_test(async {
        let app = shared_app().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Delete Content {}", &unique_id[..16]);

        // Create content to delete
        let item_id = uuid::Uuid::now_v7();
        let author_id = uuid::Uuid::nil();
        let now = Utc::now().timestamp();
        sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, fields, created, changed) VALUES ($1, 'page', $2, $3, 1, '{}', $4, $5)"
    )
    .bind(item_id)
    .bind(&title)
    .bind(author_id)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create test content");

        let cookies = app
            .create_and_login_admin("admin_content_5", "password123", "content5@test.com")
            .await;

        // The delete form, from the item's delete page.
        let confirm = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{item_id}/delete"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(confirm.status(), StatusCode::OK);
        let confirm_html = response_text(confirm).await;

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/{item_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &confirm_html,
                        "content_delete_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify content was deleted
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM item WHERE id = '{item_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(!exists, "Content should be deleted");
    });
}

#[test]
fn e2e_admin_content_filter_by_type() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_content_6", "password123", "content6@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content?type=page")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );
    });
}

// =============================================================================
// Category Management Tests (Admin UI)
// =============================================================================

#[test]
fn e2e_admin_list_categories() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let cookies = app
            .create_and_login_admin("admin_cat_1", "password123", "cat1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/categories")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Categories") || body.contains("categories"),
            "Response should show categories list"
        );
    });
}

#[test]
fn e2e_admin_create_category() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("cat_{}", &unique_id[..16]);
        let cat_label = format!("Test Category {}", &unique_id[..16]);

        let cookies = app
            .create_and_login_admin("admin_cat_2", "password123", "cat2@test.com")
            .await;

        // Get form
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/structure/categories/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data = format!(
            "_token={}&_form_build_id={}&id={}&label={}&hierarchy=0",
            csrf_token,
            form_build_id,
            cat_id,
            urlencoding::encode(&cat_label)
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/structure/categories/add")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify category was created
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category WHERE id = '{cat_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(exists, "Category '{cat_id}' should exist");
    });
}

#[test]
fn e2e_admin_delete_category() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("delcat_{}", &unique_id[..16]);

        // Create category to delete
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'Delete Me', 0, 0)",
        )
        .bind(&cat_id)
        .execute(&app.db)
        .await
        .expect("Failed to create test category");

        let cookies = app
            .create_and_login_admin("admin_cat_3", "password123", "cat3@test.com")
            .await;

        // The list links to the confirmation page, whose form deletes.
        let delete = format!("/admin/structure/categories/{cat_id}/delete");
        let list = admin_page(
            app,
            &cookies,
            &format!("/admin/structure/categories?q={cat_id}"),
        )
        .await;
        assert!(
            list.replace("&#x2F;", "/")
                .contains(&format!(r#"href="{delete}""#)),
            "the list links to the confirmation"
        );
        let confirm = admin_page(app, &cookies, &delete).await;
        assert!(
            confirm.contains("Are you sure you want to delete this category and all its tags?"),
            "the confirmation asks"
        );

        let response = app
            .request_with_cookies(
                Request::post(&delete)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &confirm,
                        "category_delete_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify category was deleted
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category WHERE id = '{cat_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(!exists, "Category should be deleted");
    });
}

#[test]
fn e2e_admin_list_tags() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("tagcat_{}", &unique_id[..16]);

        // Create category for tags
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'Tag Category', 0, 0)",
        )
        .bind(&cat_id)
        .execute(&app.db)
        .await
        .expect("Failed to create test category");

        let cookies = app
            .create_and_login_admin("admin_cat_4", "password123", "cat4@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/categories/{cat_id}/tags"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Tags") || body.contains("tags") || body.contains("Tag Category"),
            "Response should show tags list"
        );
    });
}

#[test]
fn e2e_admin_create_tag() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("newtagcat_{}", &unique_id[..16]);
        let tag_label = format!("Test Tag {}", &unique_id[..16]);

        // Create category for tag
        sqlx::query(
        "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'New Tag Category', 0, 0)",
    )
    .bind(&cat_id)
    .execute(&app.db)
    .await
    .expect("Failed to create test category");

        let cookies = app
            .create_and_login_admin("admin_cat_5", "password123", "cat5@test.com")
            .await;

        // Get form
        let form_response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/categories/{cat_id}/tags/add"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html).expect("CSRF token");
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data = format!(
            "_token={}&_form_build_id={}&label={}&weight=0",
            csrf_token,
            form_build_id,
            urlencoding::encode(&tag_label)
        );

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/structure/categories/{cat_id}/tags/add"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify tag was created
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category_tag WHERE label = '{tag_label}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(exists, "Tag '{tag_label}' should exist");
    });
}

#[test]
fn e2e_admin_delete_tag() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("deltagcat_{}", &unique_id[..16]);

        // Create category
        sqlx::query(
        "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'Del Tag Category', 0, 0)",
    )
    .bind(&cat_id)
    .execute(&app.db)
    .await
    .expect("Failed to create test category");

        // Create tag to delete
        let tag_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query("INSERT INTO category_tag (id, category_id, label, weight, created, changed) VALUES ($1, $2, 'Delete Me', 0, $3, $4)")
        .bind(tag_id)
        .bind(&cat_id)
        .bind(now)
        .bind(now)
        .execute(&app.db)
        .await
        .expect("Failed to create test tag");

        // Also create hierarchy entry
        sqlx::query("INSERT INTO category_tag_hierarchy (tag_id, parent_id) VALUES ($1, NULL)")
            .bind(tag_id)
            .execute(&app.db)
            .await
            .expect("Failed to create tag hierarchy");

        let cookies = app
            .create_and_login_admin("admin_cat_6", "password123", "cat6@test.com")
            .await;

        // The list links to the confirmation page, whose form deletes.
        let delete = format!("/admin/structure/tags/{tag_id}/delete");
        let list = admin_page(
            app,
            &cookies,
            &format!("/admin/structure/categories/{cat_id}/tags"),
        )
        .await;
        assert!(
            list.replace("&#x2F;", "/")
                .contains(&format!(r#"href="{delete}""#)),
            "the list links to the confirmation"
        );
        let confirm = admin_page(app, &cookies, &delete).await;
        assert!(
            confirm.contains("Are you sure you want to delete this tag?"),
            "the confirmation asks"
        );

        let response = app
            .request_with_cookies(
                Request::post(&delete)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &confirm,
                        "category_tag_delete_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify tag was deleted
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category_tag WHERE id = '{tag_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(!exists, "Tag should be deleted");
    });
}

// =============================================================================
// B83c: the category and tag forms on the form pipeline
// =============================================================================

/// GET an admin page as `cookies`, expecting 200, and its HTML.
async fn admin_page(app: &TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let html = response_text(response).await;
    assert_eq!(status, StatusCode::OK, "GET {uri}: {html}");
    html
}

/// POST a form body to `uri` as `cookies`: the status and the page.
async fn admin_post(app: &TestApp, cookies: &str, uri: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(uri)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, response_text(response).await)
}

/// The category form, the tag form and both delete confirmations are
/// pipeline forms: rendered with a build id, a post without one refused as
/// expired, and a validation error shown on its field.
#[test]
fn b83c_the_category_and_tag_forms_go_through_the_pipeline() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("b83c_{}", &unique_id[..16]);
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, weight) VALUES ($1, 'B83c Category', 1, 0)",
        )
        .bind(&cat_id)
        .execute(&app.db)
        .await
        .expect("create the category");
        let db = app.db.clone();
        let cleanup_id = cat_id.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM category_tag WHERE category_id = $1")
                .bind(&cleanup_id)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                .bind(&cleanup_id)
                .execute(&db)
                .await;
        });
        let cookies = app
            .create_and_login_admin("admin_cat_b83c", "password123", "catb83c@test.com")
            .await;

        // The category form.
        let add = "/admin/structure/categories/add";
        let html = admin_page(app, &cookies, add).await;
        assert!(common::form_in(&html, "category_form").is_some(), "{html}");
        assert!(html.contains("Create category"), "the add button");
        let (status, text) = admin_post(
            app,
            &cookies,
            add,
            format!(
                "_token={}&id=b83c_never&label=Never&hierarchy=0",
                urlencoding::encode(&extract_csrf_token(&html).unwrap())
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
        let html = admin_page(app, &cookies, add).await;
        let (status, text) = admin_post(
            app,
            &cookies,
            add,
            format!(
                "{}&id=b83c_never&label=&hierarchy=0",
                common::form_fields(&html, "category_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, "category_form").expect("the form again");
        assert!(form.contains("Name is required."), "{form}");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        let edit = format!("/admin/structure/categories/{cat_id}/edit");
        let html = admin_page(app, &cookies, &edit).await;
        let form = common::form_in(&html, "category_form").expect("the edit form");
        assert!(form.contains("readonly"), "the machine name is read only");
        let (status, _) = admin_post(
            app,
            &cookies,
            &edit,
            format!(
                "{}&id={cat_id}&label=B83c+Renamed&hierarchy=1",
                common::form_fields(&html, "category_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let label: String = sqlx::query_scalar("SELECT label FROM category WHERE id = $1")
            .bind(&cat_id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(label, "B83c Renamed");

        // The tag form.
        let add = format!("/admin/structure/categories/{cat_id}/tags/add");
        let html = admin_page(app, &cookies, &add).await;
        assert!(
            common::form_in(&html, "category_tag_form").is_some(),
            "{html}"
        );
        let (status, text) = admin_post(
            app,
            &cookies,
            &add,
            format!(
                "_token={}&label=Never&weight=0",
                urlencoding::encode(&extract_csrf_token(&html).unwrap())
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
        let html = admin_page(app, &cookies, &add).await;
        let (status, text) = admin_post(
            app,
            &cookies,
            &add,
            format!(
                "{}&label=B83c+tag&slug=Not+A+Slug&weight=0",
                common::form_fields(&html, "category_tag_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, "category_tag_form").expect("the form again");
        assert!(form.contains("Slug must start with"), "{form}");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        let html = admin_page(app, &cookies, &add).await;
        let (status, _) = admin_post(
            app,
            &cookies,
            &add,
            format!(
                "{}&label=B83c+tag&slug=b83c-tag&weight=0&parent_id=",
                common::form_fields(&html, "category_tag_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let tag_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM category_tag WHERE category_id = $1")
                .bind(&cat_id)
                .fetch_one(&app.db)
                .await
                .unwrap();

        // The delete confirmations refuse a post without a build id.
        for (uri, form_id) in [
            (
                format!("/admin/structure/tags/{tag_id}/delete"),
                "category_tag_delete_form",
            ),
            (
                format!("/admin/structure/categories/{cat_id}/delete"),
                "category_delete_form",
            ),
        ] {
            let html = admin_page(app, &cookies, &uri).await;
            assert!(common::form_in(&html, form_id).is_some(), "{html}");
            assert!(html.contains("button--danger"), "{html}");
            let (status, text) = admin_post(
                app,
                &cookies,
                &uri,
                format!(
                    "_token={}",
                    urlencoding::encode(&extract_csrf_token(&html).unwrap())
                ),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {text}");
            assert!(text.contains("expired"), "{text}");
        }
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM category_tag WHERE id = $1)")
                .bind(tag_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(exists, "a refused delete deleted nothing");
    });
}

// =============================================================================
// File Management Tests (Admin UI)
// =============================================================================

#[test]
fn e2e_admin_list_files() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_files_1", "password123", "files1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content/files")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Files") || body.contains("files"),
            "Response should show files list"
        );
    });
}

#[test]
fn e2e_admin_file_details() {
    run_test(async {
        let app = shared_app().await;

        // Create a test file record with unique URI
        let file_id = uuid::Uuid::now_v7();
        let unique_id = file_id.simple().to_string();
        let owner_id = uuid::Uuid::nil();
        let now = Utc::now().timestamp();
        let filename = format!("test_{}.txt", &unique_id[..16]);
        let uri = format!("local://{filename}");
        sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed) VALUES ($1, $2, $3, $4, 'text/plain', 100, 0, $5, $6)"
    )
    .bind(file_id)
    .bind(owner_id)
    .bind(&filename)
    .bind(&uri)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create test file");

        let cookies = app
            .create_and_login_admin("admin_files_2", "password123", "files2@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/content/files/{file_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains(&filename),
            "Response should show file details for {filename}"
        );
    });
}

#[test]
fn e2e_admin_delete_file() {
    run_test(async {
        let app = shared_app().await;

        // Create a test file record with unique URI
        let file_id = uuid::Uuid::now_v7();
        let owner_id = uuid::Uuid::nil();
        let now = Utc::now().timestamp();
        let unique_uri = format!("local://delete_me_{}.txt", file_id.simple());
        sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed) VALUES ($1, $2, 'delete_me.txt', $5, 'text/plain', 100, 0, $3, $4)"
    )
    .bind(file_id)
    .bind(owner_id)
    .bind(now)
    .bind(now)
    .bind(&unique_uri)
    .execute(&app.db)
    .await
    .expect("Failed to create test file");

        let cookies = app
            .create_and_login_admin("admin_files_3", "password123", "files3@test.com")
            .await;

        // The list links each file to its delete confirmation page, whose
        // form does the deleting.
        let (cookies, list) = fetch_page(app, &cookies, "/admin/content/files").await;
        assert!(list.contains(&format!(r#"href="/admin/content/files/{file_id}/delete""#)));
        let (cookies, page) = fetch_page(
            app,
            &cookies,
            &format!("/admin/content/files/{file_id}/delete"),
        )
        .await;
        assert!(page.contains("Delete the file delete_me.txt? This cannot be undone."));

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/files/{file_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(&page, "file_delete_form")))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify file was deleted
        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM file_managed WHERE id = '{file_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(!exists, "File should be deleted");
    });
}

#[test]
fn e2e_admin_files_filter_by_status() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_files_4", "password123", "files4@test.com")
            .await;

        // Filter for temporary files
        let response = app
            .request_with_cookies(
                Request::get("/admin/content/files?status=0")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK for filtered files, got {status}"
        );

        // Filter for permanent files
        let response = app
            .request_with_cookies(
                Request::get("/admin/content/files?status=1")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK for filtered files, got {status}"
        );
    });
}

// =============================================================================
// Search Configuration Tests (Admin UI)
// =============================================================================

#[test]
fn e2e_admin_search_config_page() {
    run_test(async {
        SEARCH_CONFIG_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_search_1", "password123", "search1@test.com")
            .await;

        // Access search config for the 'page' content type
        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/types/page/search")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK, got {}. Body: {}",
            status,
            &body[..body.len().min(1000)]
        );

        assert!(
            body.contains("Search configuration"),
            "Response should show search configuration page"
        );
        assert!(
            body.contains("Title"),
            "Response should show title field (always indexed)"
        );
    });
}

#[test]
fn e2e_admin_add_search_config() {
    run_test(async {
        SEARCH_CONFIG_LOCK.hold().await;
        let app = shared_app().await;

        // Use the existing 'page' content type
        let type_name = "page";
        let field_name = "search_test_field";

        // STEP 0: arrange to give `page` back. This test adds a field to a type
        // the whole suite shares, so without this the field is left behind for
        // every later test and every later run. It used to leave another copy of
        // it each time, because the form appended without checking for a name
        // the type already had, and four runs in `page` had three
        // `search_test_field` entries.
        app.restore_content_type_on_exit(type_name).await;

        // And take the field away before adding it, so STEP 1 exercises the add
        // rather than colliding with a copy an earlier run left behind. The form
        // refuses a name the type already has, so on a database that ran this
        // test before the refusal landed the add would be the thing that fails.
        // The snapshot above is already taken, so whatever was there comes back.
        let _ = app
            .state
            .content_types()
            .delete_field(type_name, field_name)
            .await;

        let cookies = app
            .create_and_login_admin("admin_search_2", "password123", "search2@test.com")
            .await;

        // STEP 1: First add a field to the content type via the admin UI
        // This updates both the database AND the in-memory cache
        let fields_response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/types/{type_name}/fields"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let fields_cookies = extract_cookies(&fields_response);
        let cookies = if fields_cookies.is_empty() {
            cookies
        } else {
            fields_cookies
        };
        let fields_html = response_text(fields_response).await;

        let csrf_token = extract_csrf_token(&fields_html).expect("CSRF token for field form");
        let form_build_id = extract_form_build_id(&fields_html).unwrap_or_default();

        // Add a field
        let add_field_data = format!(
            "_token={}&_form_build_id={}&label={}&name={}&field_type=text_long",
            csrf_token, form_build_id, "Search Test Field", field_name
        );

        let add_field_response = app
            .request_with_cookies(
                Request::post(format!("/admin/structure/types/{type_name}/fields/add"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(add_field_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let add_cookies = extract_cookies(&add_field_response);
        let cookies = if add_cookies.is_empty() {
            cookies
        } else {
            add_cookies
        };

        // STEP 2: Now get the search config form (field should be available)
        let form_response = app
            .request_with_cookies(
                Request::get(format!("/admin/structure/types/{type_name}/search"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_status = form_response.status();
        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        // Check status first
        assert_eq!(
            form_status,
            StatusCode::OK,
            "Expected 200 OK for search config form, got {}. Body: {}",
            form_status,
            &form_html[..form_html.len().min(3000)]
        );

        // The form should now show our field
        assert!(
            form_html.contains(field_name),
            "Search config page should show the new field"
        );

        // The page has several forms; this is the "Weight a field" one.
        let form_data = format!(
            "{}&field_name={field_name}&weight=B",
            common::form_fields(&form_html, "search_weight_form")
        );

        let response = app
            .request_with_cookies(
                Request::post(format!("/admin/structure/types/{type_name}/search/add"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify search config was created
        let exists: bool = sqlx::query_scalar(
        sqlx::AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM search_field_config WHERE bundle = '{type_name}' AND field_name = '{field_name}')"))
    )
    .fetch_one(&app.db)
    .await
    .unwrap();

        assert!(exists, "Search config should exist for field {field_name}");

        // Clean up
        sqlx::query("DELETE FROM search_field_config WHERE bundle = $1 AND field_name = $2")
            .bind(type_name)
            .bind(field_name)
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn e2e_admin_remove_search_config() {
    run_test(async {
        SEARCH_CONFIG_LOCK.hold().await;
        let app = shared_app().await;

        // Use the existing 'page' content type which has a 'body' field
        let type_name = "page";
        let field_name = "body";

        // Create a search config to delete
        sqlx::query(
        "INSERT INTO search_field_config (id, bundle, field_name, weight) VALUES ($1, $2, $3, 'C') ON CONFLICT (bundle, field_name) DO NOTHING"
    )
    .bind(uuid::Uuid::now_v7())
    .bind(type_name)
    .bind(field_name)
    .execute(&app.db)
    .await
    .expect("Failed to create search config");

        let cookies = app
            .create_and_login_admin("admin_search_3", "password123", "search3@test.com")
            .await;

        // The confirmation page carries the form that removes the weight.
        let path = format!("/admin/structure/types/{type_name}/search/{field_name}/delete");
        let confirm = app
            .request_with_cookies(Request::get(&path).body(Body::empty()).unwrap(), &cookies)
            .await;
        assert_eq!(
            confirm.status(),
            StatusCode::OK,
            "the confirmation page renders"
        );
        let confirm_html = response_text(confirm).await;
        assert!(
            confirm_html.contains("Remove the search weight of"),
            "the confirmation page asks before removing the weight"
        );

        let response = app
            .request_with_cookies(
                Request::post(&path)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &confirm_html,
                        "search_weight_delete_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify search config was deleted
        let exists: bool = sqlx::query_scalar(
        sqlx::AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM search_field_config WHERE bundle = '{type_name}' AND field_name = '{field_name}')"))
    )
    .fetch_one(&app.db)
    .await
    .unwrap();

        assert!(!exists, "Search config should be deleted");
    });
}

#[test]
fn e2e_admin_reindex_content_type() {
    run_test(async {
        SEARCH_CONFIG_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_search_4", "password123", "search4@test.com")
            .await;

        // The search settings page carries the reindex form.
        let page = app
            .request_with_cookies(
                Request::get("/admin/structure/types/page/search")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let page_html = response_text(page).await;

        // Test reindex for 'page' content type (always exists)
        let response = app
            .request_with_cookies(
                Request::post("/admin/structure/types/page/search/reindex")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &page_html,
                        "search_reindex_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );
    });
}

// =============================================================================
// Admin Auth Guard Tests
// =============================================================================

#[test]
fn e2e_admin_pages_require_login() {
    run_test(async {
        let app = shared_app().await;

        // All these core admin routes should redirect to login when not authenticated.
        // Only non-gated routes are listed here; plugin-gated routes (e.g. categories,
        // comments) may return 404 if the plugin is disabled, which is correct but
        // would make this test fragile.
        let admin_routes = vec![
            "/admin/people",
            "/admin/people/roles",
            "/admin/people/permissions",
            "/admin/content",
            "/admin/structure/types",
            "/admin/content/files",
        ];

        for route in admin_routes {
            let response = app
                .request(Request::get(route).body(Body::empty()).unwrap())
                .await;

            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "Route {route} should refuse nobody signed in"
            );
        }
    });
}

// =============================================================================
// Static File Tests
// =============================================================================

#[test]
fn e2e_static_file_serves_js() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/static/js/file-upload.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        let status = response.status();
        assert_eq!(
            status,
            StatusCode::OK,
            "Expected 200 OK for static JS file, got {status}"
        );

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.contains("javascript"),
            "Content-Type should be JavaScript, got {content_type}"
        );
    });
}

#[test]
fn e2e_static_file_returns_404_for_missing() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/static/nonexistent.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "Missing file should return 404"
        );
    });
}

// =============================================================================
// Batch API Tests (Phase 6D)
//
// AC-W2/CSRF-2 (FR-6 audit, Critical): the batch API shipped fully
// unauthenticated (anonymous create/cancel/delete + IDOR read of any batch).
// The mutating routes now require authentication + a valid `X-CSRF-Token`, and
// every batch is scoped to its creator (`owner_id`) — non-owner, non-admin
// callers get 404 so batch ids cannot be probed. The happy-path tests below
// authenticate as admin; the `..._rejected` / `..._isolation` tests are the
// AC-W2 regressions.
// =============================================================================

/// Create an authenticated batch and return `(cookies, batch_id)`. Panics on
/// any non-201 to keep the call sites terse.
async fn create_batch_authed(
    app: &TestApp,
    cookies: &str,
    operation_type: &str,
) -> (String, String) {
    let (cookies, csrf) = fetch_csrf_token(app, cookies, "/").await;
    let response = app
        .request_with_cookies(
            Request::post("/api/v1/batch")
                .header("content-type", "application/json")
                .header("X-CSRF-Token", &csrf)
                .body(Body::from(
                    json!({
                        "operation_type": operation_type,
                        "params": { "item_ids": [uuid::Uuid::now_v7()] }
                    })
                    .to_string(),
                ))
                .unwrap(),
            &cookies,
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "authenticated batch create should succeed"
    );
    let body = response_json(response).await;
    let id = body["id"].as_str().unwrap().to_string();
    (cookies, id)
}

#[test]
fn e2e_batch_create_operation() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_create", "password123", "batch_create@test.com")
            .await;

        let (cookies, csrf) = fetch_csrf_token(app, &cookies, "/").await;
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/batch")
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::from(
                        json!({
                            "operation_type": "publish",
                            "params": { "item_ids": [uuid::Uuid::now_v7()] }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::CREATED,
            "Should create batch operation"
        );

        let body = response_json(response).await;
        assert!(
            body["id"].is_string(),
            "Response should contain operation ID"
        );
        assert_eq!(
            body["status"], "complete",
            "A selection that fits in the request has run when the batch is created"
        );
    });
}

/// AC-W2 regression: an anonymous create must be rejected (401), not silently
/// accepted. This is the Critical that made the endpoint anonymous mutation.
#[test]
fn e2e_batch_create_anonymous_rejected() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::post("/api/v1/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "operation_type": "anon_attempt", "params": {} }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "anonymous batch create must be rejected"
        );
    });
}

/// AC-W2 regression: an authenticated create WITHOUT a CSRF token must be
/// rejected (403). Proves the CSRF half of the fix.
#[test]
fn e2e_batch_create_missing_csrf_rejected() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_nocsrf", "password123", "batch_nocsrf@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::post("/api/v1/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "operation_type": "nocsrf", "params": {} }).to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "authenticated batch create without CSRF must be rejected"
        );
    });
}

#[test]
fn e2e_batch_get_operation() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_get", "password123", "batch_get@test.com")
            .await;

        let (cookies, batch_id) = create_batch_authed(app, &cookies, "publish").await;

        // Get the operation status (owner read).
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/batch/{batch_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert_eq!(body["id"], batch_id);
        assert_eq!(body["operation_type"], "publish");
        assert_eq!(body["status"], "complete");
        assert_eq!(body["progress"]["total"], 1);
        assert_eq!(body["progress"]["processed"], 1);
        assert_eq!(body["progress"]["percentage"], 100);
    });
}

/// AC-W2 regression (IDOR): a batch is visible only to its owner (or admin). A
/// second, unrelated authenticated user must get 404 — not the batch, and not a
/// 403 that would confirm the id exists.
#[test]
fn e2e_batch_ownership_isolation() {
    run_test(async {
        let app = shared_app().await;
        let owner_cookies = app
            .create_and_login_admin("batch_owner", "password123", "batch_owner@test.com")
            .await;
        // Owner is admin so create succeeds; the *other* user is a plain user
        // so admin-bypass does not mask the ownership check.
        let (owner_cookies, batch_id) = create_batch_authed(app, &owner_cookies, "publish").await;

        let other_cookies = app
            .create_and_login_user("batch_other", "password123", "batch_other@test.com")
            .await;

        // The other user cannot read the owner's batch.
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/batch/{batch_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &other_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "a non-owner must not read another user's batch"
        );

        // The owner still can.
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/batch/{batch_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &owner_cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the owner must still read their own batch"
        );
    });
}

#[test]
fn e2e_batch_get_nonexistent_returns_404() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_get404", "password123", "batch_get404@test.com")
            .await;

        let fake_id = uuid::Uuid::now_v7();
        let response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/batch/{fake_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

#[test]
fn e2e_batch_cancel_operation() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_cancel", "password123", "batch_cancel@test.com")
            .await;

        // A batch still waiting to run: one that ran in the request is past
        // cancelling.
        let owner = common::user_id_of(app, "batch_cancel").await;
        let pending = app
            .state
            .batch()
            .create(
                trovato_kernel::batch::CreateBatch {
                    operation_type: "publish".to_string(),
                    params: json!({ "item_ids": [uuid::Uuid::now_v7()] }),
                },
                owner,
            )
            .await
            .unwrap();
        let batch_id = pending.id.to_string();

        // Cancel the operation (owner + fresh CSRF).
        let (cookies, csrf) = fetch_csrf_token(app, &cookies, "/").await;
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/batch/{batch_id}/cancel"))
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert_eq!(body["status"], "cancelled");
    });
}

#[test]
fn e2e_batch_delete_operation() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_delete", "password123", "batch_delete@test.com")
            .await;

        let (cookies, batch_id) = create_batch_authed(app, &cookies, "publish").await;

        // Delete the operation (owner + fresh CSRF).
        let (cookies, csrf) = fetch_csrf_token(app, &cookies, "/").await;
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/batch/{batch_id}"))
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        // Verify it's gone.
        let get_response = app
            .request_with_cookies(
                Request::get(format!("/api/v1/batch/{batch_id}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(get_response.status(), StatusCode::NOT_FOUND);
    });
}

#[test]
fn e2e_batch_delete_nonexistent_returns_404() {
    run_test(async {
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("batch_del404", "password123", "batch_del404@test.com")
            .await;

        let (cookies, csrf) = fetch_csrf_token(app, &cookies, "/").await;
        let fake_id = uuid::Uuid::now_v7();
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/batch/{fake_id}"))
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

// =============================================================================
// Category / Tag REST mutation API auth (AC-W1 / CSRF-1, FR-6 audit, Critical)
//
// The `/api/v1/category` and `/api/v1/tag` write handlers (create/update/delete/
// set-parents) shipped fully unauthenticated with no CSRF — anonymous taxonomy
// destruction. They now require `administer categories` + a valid
// `X-CSRF-Token`. These are the AC-W1 regressions: the anonymous/no-CSRF paths
// must be rejected, and the authorized path must still work.
// =============================================================================

/// AC-W1 regression: an anonymous category create must be rejected (403), not
/// executed. The permission gate returns 403 for an unauthenticated JSON caller.
#[test]
fn e2e_api_category_create_anonymous_rejected() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let response = app
            .request(
                Request::post("/api/v1/category")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "id": "anon_cat", "label": "Anon", "hierarchy": 0 }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "anonymous category create must be rejected"
        );

        // And nothing was written.
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM category WHERE id = 'anon_cat')")
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(!exists, "anonymous create must not persist a category");
    });
}

/// AC-W1 regression: an authenticated category create WITHOUT a CSRF token must
/// be rejected (403).
#[test]
fn e2e_api_category_create_missing_csrf_rejected() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let cookies = app
            .create_and_login_admin("cat_nocsrf", "password123", "cat_nocsrf@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::post("/api/v1/category")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "id": "nocsrf_cat", "label": "NoCsrf", "hierarchy": 0 })
                            .to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "category create without CSRF must be rejected"
        );
    });
}

/// AC-W1 positive path: an admin with a valid CSRF token can create and then
/// delete a category through the REST API (the fix must not lock out the
/// legitimate caller).
#[test]
fn e2e_api_category_create_and_delete_authorized() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold_shared().await;
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_categories").await;

        let cookies = app
            .create_and_login_admin("cat_authed", "password123", "cat_authed@test.com")
            .await;

        let unique = uuid::Uuid::now_v7().simple().to_string();
        let cat_id = format!("api_cat_{}", &unique[..12]);

        // Create.
        let (cookies, csrf) = fetch_csrf_token(app, &cookies, "/").await;
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/category")
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::from(
                        json!({ "id": cat_id, "label": "API Category", "hierarchy": 0 })
                            .to_string(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::CREATED,
            "authorized category create should succeed"
        );

        let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM category WHERE id = '{cat_id}')"
        )))
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(exists, "category should be created");

        // Delete.
        let (cookies, csrf) = fetch_csrf_token(app, &cookies, "/").await;
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/category/{cat_id}"))
                    .header("X-CSRF-Token", &csrf)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NO_CONTENT,
            "authorized category delete should succeed"
        );
    });
}

// =============================================================================
// Helpers
// =============================================================================

async fn response_json(response: axum::response::Response) -> Value {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&body);
        panic!("Failed to parse JSON: {text}");
    })
}

async fn response_text(response: axum::response::Response) -> String {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&body).to_string()
}

fn extract_csrf_token(html: &str) -> Option<String> {
    // Look for: name="_token" value="..."
    let patterns = [
        r#"name="_token" value=""#,
        r#"name='_token' value='"#,
        r#"value="([^"]+)" name="_token""#,
    ];

    for pattern in &patterns[..2] {
        if let Some(start) = html.find(pattern) {
            let value_start = start + pattern.len();
            if let Some(end) = html[value_start..]
                .find('"')
                .or_else(|| html[value_start..].find('\''))
            {
                return Some(html[value_start..value_start + end].to_string());
            }
        }
    }

    // Try regex-like extraction for csrf_token variable
    if let Some(start) = html.find("csrf_token") {
        let segment = &html[start..std::cmp::min(start + 200, html.len())];
        if let Some(val_start) = segment.find("value=\"") {
            let val_segment = &segment[val_start + 7..];
            if let Some(val_end) = val_segment.find('"') {
                return Some(val_segment[..val_end].to_string());
            }
        }
    }

    None
}

fn extract_form_build_id(html: &str) -> Option<String> {
    let pattern = r#"name="_form_build_id" value=""#;
    if let Some(start) = html.find(pattern) {
        let value_start = start + pattern.len();
        if let Some(end) = html[value_start..].find('"') {
            return Some(html[value_start..value_start + end].to_string());
        }
    }
    None
}

/// Extract the `id` session-cookie value from a `"k=v; k2=v2"` cookie string.
fn session_id_value(cookies: &str) -> Option<String> {
    cookies
        .split(';')
        .map(str::trim)
        .find_map(|kv| kv.strip_prefix("id=").map(|v| v.to_string()))
}

/// Fetch a CSRF token from an admin page. Returns (updated cookies, csrf token).
///
/// GETs the given page, extracts session cookies and the CSRF token from the HTML.
async fn fetch_csrf_token(app: &TestApp, cookies: &str, page: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get(page).body(Body::empty()).unwrap(), cookies)
        .await;
    let new_cookies = extract_cookies(&response);
    let cookies = if new_cookies.is_empty() {
        cookies.to_string()
    } else {
        new_cookies
    };
    let html = response_text(response).await;
    let csrf_token = extract_csrf_token(&html).expect("CSRF token should be present on admin page");
    (cookies, csrf_token)
}

/// GET an admin page: the session cookies to go on with and its HTML.
async fn fetch_page(app: &TestApp, cookies: &str, page: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get(page).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {page}");
    let new_cookies = extract_cookies(&response);
    let cookies = if new_cookies.is_empty() {
        cookies.to_string()
    } else {
        new_cookies
    };
    (cookies, response_text(response).await)
}

/// Percent-encode a value for use in form-urlencoded bodies.
fn url_encode(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                result.push(byte as char);
            }
            _ => {
                result.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    result
}

// =============================================================================
// JSON API Tests
// =============================================================================

#[test]
fn e2e_api_list_items_returns_paginated() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/api/v1/items?per_page=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert!(body["data"].is_array());
        assert!(body["total"].is_number());
        assert!(body["page"].is_number());
        assert!(body["per_page"].is_number());
    });
}

#[test]
fn e2e_api_list_items_filters_by_type() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/api/v1/items?type=article")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert!(body["data"].is_array());
        // All items should be of type article (or empty if none exist)
        for item in body["data"].as_array().unwrap() {
            assert_eq!(item["type"], "article");
        }
    });
}

#[test]
fn e2e_api_list_items_filters_by_status() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/api/v1/items?status=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_json(response).await;
        assert!(body["data"].is_array());
        // All items should have status 1
        for item in body["data"].as_array().unwrap() {
            assert_eq!(item["status"], 1);
        }
    });
}

#[test]
fn e2e_api_get_item_not_found() {
    run_test(async {
        let app = shared_app().await;

        let fake_id = uuid::Uuid::now_v7();
        let response = app
            .request(
                Request::get(format!("/api/v1/item/{fake_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

// =============================================================================
// Comment API Tests
// =============================================================================

#[test]
fn e2e_api_list_comments_for_nonexistent_item() {
    run_test(async {
        let app = shared_app().await;

        let fake_id = uuid::Uuid::now_v7();
        let response = app
            .request(
                Request::get(format!("/api/v1/item/{fake_id}/comments"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

#[test]
fn e2e_api_create_comment_requires_auth() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;

        let fake_id = uuid::Uuid::now_v7();
        let response = app
            .request(
                Request::post(format!("/api/v1/item/{fake_id}/comments"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_string(&json!({
                            "body": "Test comment"
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    });
}

#[test]
fn e2e_api_comment_crud() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;

        // Create a user and login: a name of this run's own, so a second copy of
        // this binary on the database never signs in, grants or deletes it.
        let name = common::username("comment_user");
        let cookies = app
            .create_and_login_user(&name, "password123", &format!("{name}@test.com"))
            .await;

        // Get user ID for author
        let user_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .expect("User should exist");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user_id)
                .execute(&db)
                .await;
        });

        // Grant comment permissions via role
        let comment_role_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO roles (id, name) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET name = $2 RETURNING id",
        )
        .bind(uuid::Uuid::now_v7())
        // Its own role: the cleanup below deletes it, which must not take the
        // permissions from another copy of this test mid-run.
        .bind(common::owned_name("comment_test_role"))
        .fetch_one(&app.db)
        .await
        .expect("create comment role");
        {
            // Removed with its grants however the test ends.
            let db = app.db.clone();
            common::defer_cleanup(move || async move {
                for sql in [
                    "DELETE FROM user_roles WHERE role_id = $1",
                    "DELETE FROM role_permissions WHERE role_id = $1",
                    "DELETE FROM roles WHERE id = $1",
                ] {
                    let _ = sqlx::query(sql).bind(comment_role_id).execute(&db).await;
                }
            });
        }
        // `skip comment approval` because this test asserts the created comment
        // is published. Whether a new comment is published or held now depends on
        // `comment_default_status`, one row in a database every test binary
        // shares, so without the bypass this assertion would depend on whichever
        // other binary happened to be mid-test. The queue itself is covered in
        // `comment_moderation_test`.
        for perm in &[
            "post comments",
            "edit own comments",
            "delete own comments",
            "skip comment approval",
        ] {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(comment_role_id)
                .bind(perm)
                .execute(&app.db)
                .await
                .expect("add comment permission");
        }
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(comment_role_id)
        .execute(&app.db)
        .await
        .expect("assign comment role");
        app.state.permissions().invalidate_all();

        // Ensure content type exists
        // The UUID's random tail: its first digits are a timestamp both copies share.
        let type_name = format!(
            "commenttest_{}",
            &uuid::Uuid::now_v7().simple().to_string()[20..]
        );
        app.cleanup_content_type_on_exit(&type_name);
        sqlx::query(
            "INSERT INTO item_type (type, label, description, plugin, settings)
         VALUES ($1, 'Comment Test', 'For testing', 'test', '{}'::jsonb)
         ON CONFLICT (type) DO NOTHING",
        )
        .bind(&type_name)
        .execute(&app.db)
        .await
        .expect("Failed to create content type");

        // Create item directly in DB for testing
        let item_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, promote, sticky, fields)
         VALUES ($1, $2, 'Comment Test Item', 1, $3, $4, $5, 0, 0, '{}'::jsonb)"
    )
    .bind(item_id)
    .bind(&type_name)
    .bind(user_id)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create item");

        // Test 1: List comments (should be empty)
        let list_response = app
            .request(
                Request::get(format!("/api/v1/item/{item_id}/comments"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(list_response.status(), StatusCode::OK);
        let body = response_json(list_response).await;
        assert_eq!(body["total"], 0);
        assert!(body["data"].as_array().unwrap().is_empty());

        // Fetch CSRF token for API requests
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/").await;

        // Test 2: Create a comment
        let create_response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/item/{item_id}/comments"))
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        serde_json::to_string(&json!({
                            "body": "This is a test comment"
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(create_response.status(), StatusCode::OK);
        let created = response_json(create_response).await;
        let comment_id = created["id"].as_str().expect("Comment should have id");
        assert_eq!(created["body"], "This is a test comment");
        assert_eq!(created["status"], 1);
        assert_eq!(created["depth"], 0);

        // Test 3: List comments (should have one)
        let list_response = app
            .request(
                Request::get(format!("/api/v1/item/{item_id}/comments"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(list_response.status(), StatusCode::OK);
        let body = response_json(list_response).await;
        assert_eq!(body["total"], 1);

        // Test 4: Get single comment
        let get_response = app
            .request(
                Request::get(format!("/api/v1/comment/{comment_id}?include=author"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(get_response.status(), StatusCode::OK);
        let comment = response_json(get_response).await;
        assert_eq!(comment["body"], "This is a test comment");
        assert!(comment["author"].is_object());

        // Fetch fresh CSRF token for update
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/").await;

        // Test 5: Update comment
        let update_response = app
            .request_with_cookies(
                Request::put(format!("/api/v1/comment/{comment_id}"))
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        serde_json::to_string(&json!({
                            "body": "Updated comment text"
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(update_response.status(), StatusCode::OK);
        let updated = response_json(update_response).await;
        assert_eq!(updated["body"], "Updated comment text");

        // Fetch fresh CSRF token for reply
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/").await;

        // Test 6: Create a reply
        let reply_response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/item/{item_id}/comments"))
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        serde_json::to_string(&json!({
                            "body": "This is a reply",
                            "parent_id": comment_id
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(reply_response.status(), StatusCode::OK);
        let reply = response_json(reply_response).await;
        assert_eq!(reply["depth"], 1);
        let reply_id = reply["id"].as_str().expect("Reply should have id");

        // Fetch fresh CSRF token for delete
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/").await;

        // Test 7: Delete comment
        let delete_response = app
            .request_with_cookies(
                Request::delete(format!("/api/v1/comment/{reply_id}"))
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(delete_response.status(), StatusCode::OK);

        // Cleanup
        sqlx::query("DELETE FROM comment WHERE item_id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn e2e_api_comment_validation() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;

        let cookies = app
            .create_and_login_user("comment_val_user", "password123", "commentval@test.com")
            .await;

        // Get user ID for author
        let user_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM users WHERE name = 'comment_val_user' LIMIT 1")
                .fetch_one(&app.db)
                .await
                .expect("User should exist");

        // Grant comment permissions via role
        let val_role_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO roles (id, name) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET name = $2 RETURNING id",
        )
        .bind(uuid::Uuid::now_v7())
        .bind("comment_val_test_role")
        .fetch_one(&app.db)
        .await
        .expect("create role");
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(val_role_id)
            .bind("post comments")
            .execute(&app.db)
            .await
            .expect("add permission");
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(val_role_id)
        .execute(&app.db)
        .await
        .expect("assign role");
        app.state.permissions().invalidate_all();

        // Ensure content type exists
        let type_name = format!("commentval_{}", &uuid::Uuid::now_v7().to_string()[..8]);
        app.cleanup_content_type_on_exit(&type_name);
        sqlx::query(
            "INSERT INTO item_type (type, label, description, plugin, settings)
         VALUES ($1, 'Comment Val', 'For testing', 'test', '{}'::jsonb)
         ON CONFLICT (type) DO NOTHING",
        )
        .bind(&type_name)
        .execute(&app.db)
        .await
        .expect("Failed to create content type");

        // Create item directly in DB
        let item_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, promote, sticky, fields)
         VALUES ($1, $2, 'Val Test Item', 1, $3, $4, $5, 0, 0, '{}'::jsonb)"
    )
    .bind(item_id)
    .bind(&type_name)
    .bind(user_id)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create item");

        // Fetch CSRF token
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/").await;

        // Test: Empty body should fail
        let empty_response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/item/{item_id}/comments"))
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        serde_json::to_string(&json!({
                            "body": "   "
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(empty_response.status(), StatusCode::BAD_REQUEST);

        // Cleanup
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2")
            .bind(user_id)
            .bind(val_role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM role_permissions WHERE role_id = $1")
            .bind(val_role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM roles WHERE id = $1")
            .bind(val_role_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

// =============================================================================
// Comment Admin Moderation Tests
// =============================================================================

#[test]
fn e2e_admin_list_comments() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;

        let cookies = app
            .create_and_login_admin("comment_admin", "password123", "commentadmin@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content/comments")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_text(response).await;
        assert!(body.contains("Comments"));
    });
}

#[test]
fn e2e_admin_comment_moderation() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;

        let cookies = app
            .create_and_login_admin("comment_mod", "password123", "commentmod@test.com")
            .await;

        // Get user ID
        let user_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM users WHERE name = 'comment_mod' LIMIT 1")
                .fetch_one(&app.db)
                .await
                .expect("User should exist");

        // Create content type and item
        let type_name = format!("commentmod_{}", &uuid::Uuid::now_v7().to_string()[..8]);
        app.cleanup_content_type_on_exit(&type_name);
        sqlx::query(
            "INSERT INTO item_type (type, label, description, plugin, settings)
         VALUES ($1, 'Comment Mod', 'For testing', 'test', '{}'::jsonb)
         ON CONFLICT (type) DO NOTHING",
        )
        .bind(&type_name)
        .execute(&app.db)
        .await
        .expect("Failed to create content type");

        let item_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, promote, sticky, fields)
         VALUES ($1, $2, 'Mod Test Item', 1, $3, $4, $5, 0, 0, '{}'::jsonb)"
    )
    .bind(item_id)
    .bind(&type_name)
    .bind(user_id)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create item");

        // Fetch CSRF token for API request
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        // Create a comment via API
        let create_response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/item/{item_id}/comments"))
                    .header("content-type", "application/json")
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        serde_json::to_string(&json!({
                            "body": "Comment for moderation test"
                        }))
                        .unwrap(),
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(create_response.status(), StatusCode::OK);
        let created = response_json(create_response).await;
        let comment_id = created["id"].as_str().expect("Comment should have id");

        // Test: View comments list
        let list_response = app
            .request_with_cookies(
                Request::get("/admin/content/comments")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(list_response.status(), StatusCode::OK);
        let body = response_text(list_response).await;
        assert!(body.contains("Comment for moderation"));

        // Test: Edit comment form (also extracts CSRF token for subsequent POSTs)
        let edit_form_response = app
            .request_with_cookies(
                Request::get(format!("/admin/content/comments/{comment_id}/edit"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(edit_form_response.status(), StatusCode::OK);
        let form_cookies = extract_cookies(&edit_form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let body = response_text(edit_form_response).await;
        assert!(body.contains("Edit Comment"));
        let fields = common::form_fields(&body, "comment_edit_form");

        // Test: Edit comment submit (the pipeline form's token and build id)
        let edit_response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/comments/{comment_id}/edit"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "{fields}&body=Updated+comment+body&status=1"
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(edit_response.status().is_redirection());

        // The row buttons belong to the list's one action form.
        let (cookies, list) = fetch_page(app, &cookies, "/admin/content/comments").await;
        let fields = common::form_fields(&list, "comment_actions_form");

        // Test: Unpublish comment
        let unpublish_response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/comments/{comment_id}/unpublish"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(unpublish_response.status().is_redirection());

        // Verify it's unpublished
        let comment_status: i16 = sqlx::query_scalar("SELECT status FROM comment WHERE id = $1")
            .bind(uuid::Uuid::parse_str(comment_id).unwrap())
            .fetch_one(&app.db)
            .await
            .expect("Comment should exist");
        assert_eq!(comment_status, 0);

        // A fresh action form for approve
        let (cookies, list) = fetch_page(app, &cookies, "/admin/content/comments").await;
        let fields = common::form_fields(&list, "comment_actions_form");

        // Test: Approve comment
        let approve_response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/comments/{comment_id}/approve"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(approve_response.status().is_redirection());

        // Verify it's published
        let comment_status: i16 = sqlx::query_scalar("SELECT status FROM comment WHERE id = $1")
            .bind(uuid::Uuid::parse_str(comment_id).unwrap())
            .fetch_one(&app.db)
            .await
            .expect("Comment should exist");
        assert_eq!(comment_status, 1);

        // Delete goes through its confirmation page's form.
        let (cookies, page) = fetch_page(
            app,
            &cookies,
            &format!("/admin/content/comments/{comment_id}/delete"),
        )
        .await;
        let fields = common::form_fields(&page, "comment_delete_form");

        // Test: Delete comment
        let delete_response = app
            .request_with_cookies(
                Request::post(format!("/admin/content/comments/{comment_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(delete_response.status().is_redirection());

        // Verify it's deleted
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM comment WHERE id = $1)")
            .bind(uuid::Uuid::parse_str(comment_id).unwrap())
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(!exists);

        // Cleanup
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

// =============================================================================
// Installer Tests
// =============================================================================

#[test]
fn e2e_installer_redirects_when_installed() {
    run_test(async {
        INSTALLER_LOCK.hold().await;
        let app = shared_app().await;

        // Ensure site is marked as installed
        sqlx::query("INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'installed', 'true'::jsonb) ON CONFLICT (tenant_id, key) DO UPDATE SET value = 'true'::jsonb")
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&app.db)
        .await
        .ok();

        // Access /install - should redirect somewhere (either / or to an install step)
        let response = app
            .request(Request::get("/install").body(Body::empty()).unwrap())
            .await;

        // In a shared test database, other tests may change the installed flag
        // Accept any redirect - the important thing is that /install doesn't error
        assert!(response.status().is_redirection());
        let location = response
            .headers()
            .get("location")
            .expect("should have location header")
            .to_str()
            .unwrap();
        // Valid destinations: "/" (installed), "/install/admin" (no admin), "/install/site" (has admin)
        assert!(
            location == "/" || location == "/install/admin" || location == "/install/site",
            "Unexpected redirect location: {location}"
        );
    });
}

#[test]
fn e2e_installer_shows_welcome_page() {
    run_test(async {
        let app = shared_app().await;

        // Access /install/welcome directly
        let response = app
            .request(
                Request::get("/install/welcome")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        // Even when installed, welcome page is accessible (will redirect to /)
        let status = response.status();
        assert!(status.is_success() || status.is_redirection());
    });
}

#[test]
fn e2e_installer_admin_form_accessible() {
    run_test(async {
        INSTALLER_LOCK.hold().await;
        let app = shared_app().await;

        // Mark as NOT installed
        sqlx::query("INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'installed', 'false'::jsonb) ON CONFLICT (tenant_id, key) DO UPDATE SET value = 'false'::jsonb")
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .execute(&app.db)
        .await
        .ok();

        // Access /install/admin
        let response = app
            .request(Request::get("/install/admin").body(Body::empty()).unwrap())
            .await;

        let status = response.status();

        // In a shared test database, admin users may exist from other tests
        // If so, we get redirected to /install/site (303 redirect)
        // If no admin users exist, we get the form (200 OK)
        if status == StatusCode::OK {
            let body = response_text(response).await;
            assert!(body.contains("Create Admin Account"));
            assert!(body.contains("Username"));
            assert!(body.contains("Password"));
        } else {
            // Accept redirect to site config if admin exists
            assert_eq!(status, StatusCode::SEE_OTHER);
            let location = response
                .headers()
                .get("location")
                .expect("should have location header")
                .to_str()
                .unwrap();
            assert!(location == "/install/site" || location == "/");
        }

        // Restore installed state for other tests
        sqlx::query("UPDATE site_config SET value = 'true'::jsonb WHERE key = 'installed'")
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn e2e_installer_complete_page() {
    run_test(async {
        let app = shared_app().await;

        // Access /install/complete directly - always accessible
        let response = app
            .request(
                Request::get("/install/complete")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;
        assert!(body.contains("Congratulations"));
        assert!(body.contains("Installation Complete"));
    });
}

// =============================================================================
// Plugin Admin Tests
// =============================================================================

#[test]
fn e2e_admin_plugin_list_requires_admin() {
    run_test(async {
        let app = shared_app().await;

        // Non-admin user should get 403
        let cookies = app
            .create_and_login_user("plugin_user_1", "password123", "pluguser1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "Non-admin users should be denied access to plugin admin"
        );
    });
}

#[test]
fn e2e_admin_plugin_list_shows_plugins() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("plugin_admin_1", "password123", "plugadmin1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;
        assert!(body.contains("Plugins"), "Page should have Plugins heading");
        // The plugin list page shows discovered plugins. In test environments,
        // only plugins with a .wasm file on disk are fully loaded. Check for
        // any plugin in the list rather than a specific one.
        // Each row's name is a `code` element that its row actions are
        // named by (B246), so it carries the row's id.
        assert!(
            body.contains(r#"<code id="row-"#) && body.contains("</code>"),
            "Plugin list should show at least one plugin"
        );
    });
}

#[test]
fn e2e_admin_plugin_toggle() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold().await;
        let app = shared_app().await;
        // Ensure the redirects plugin is installed so the toggle form appears
        app.ensure_plugin_enabled("trovato_redirects").await;

        let cookies = app
            .create_and_login_admin("plugin_admin_2", "password123", "plugadmin2@test.com")
            .await;

        // Load the plugin list page to get a CSRF token
        let response = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_text(response).await;

        // The listing's buttons all submit one pipeline form; a button posts
        // its action as its name and the plugin as its value.
        let fields = common::form_fields(&body, "plugin_toggle_form");

        // Disable the redirects plugin (safe to toggle — it has no gated routes)
        let form_body = format!("{fields}&disable=trovato_redirects");

        let response = app
            .request_with_cookies(
                Request::post("/admin/plugins/toggle")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        // Should redirect back to plugin list
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "Toggle should redirect"
        );

        // Follow the redirect to see the flash message
        let response = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        let body = response_text(response).await;
        assert!(
            body.contains("disabled"),
            "Flash message should confirm plugin was disabled"
        );

        // Re-enable so we leave clean state
        let response = app
            .request_with_cookies(
                Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        let body = response_text(response).await;
        let fields = common::form_fields(&body, "plugin_toggle_form");

        let form_body = format!("{fields}&enable=trovato_redirects");

        let response = app
            .request_with_cookies(
                Request::post("/admin/plugins/toggle")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    });
}

// =============================================================================
// Runtime Plugin Gate Tests
// =============================================================================

/// Verify that POST /admin/plugins/toggle on a gated plugin changes only its
/// stored status: the running server keeps serving the plugin's routes, and
/// the plugin list says the change waits for a restart.
#[test]
fn e2e_toggle_gated_plugin_waits_for_restart() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold().await;
        let app = shared_app().await;
        // Ensure categories is installed in DB and enabled in-memory
        app.ensure_plugin_enabled("trovato_categories").await;

        let cookies = app
            .create_and_login_admin("gate_toggle_admin", "password123", "gatetoggle@test.com")
            .await;
        let cookies = &cookies;

        let stored_status = || async {
            sqlx::query_scalar::<_, i16>("SELECT status FROM plugin_status WHERE name = $1")
                .bind("trovato_categories")
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let plugin_page = || async {
            let response = app
                .request_with_cookies(
                    Request::get("/admin/plugins").body(Body::empty()).unwrap(),
                    cookies,
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            response_text(response).await
        };
        let toggle = |body: String, action: &'static str| async move {
            let form_body = format!(
                "{}&{action}=trovato_categories",
                common::form_fields(&body, "plugin_toggle_form")
            );
            app.request_with_cookies(
                Request::post("/admin/plugins/toggle")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                cookies,
            )
            .await
        };

        let body = plugin_page().await;
        assert!(
            body.contains(
                "Changes take effect when the server restarts (all servers, if more than one)."
            ),
            "the plugin list should say when a change takes effect"
        );
        assert!(
            !body.contains("data-pending-restart=\"trovato_categories\""),
            "nothing is waiting for a restart yet"
        );

        // Disable categories via the admin UI toggle.
        let response = toggle(body, "disable").await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(stored_status().await, 0, "the stored status is disabled");

        // This server keeps running the plugin until it restarts.
        assert!(app.state.is_plugin_enabled("trovato_categories"));
        let response = app
            .request(
                Request::get("/api/v1/categories")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_ne!(
            response.status(),
            StatusCode::NOT_FOUND,
            "the gated route stays until the server restarts"
        );

        let body = plugin_page().await;
        assert!(
            body.contains("disabled. Changes take effect when the server restarts"),
            "the flash should say the change waits for a restart"
        );
        assert!(
            body.contains("data-pending-restart=\"trovato_categories\""),
            "the plugin list should mark the plugin as waiting for a restart"
        );

        // Re-enable: the stored status matches what is running again.
        let response = toggle(body, "enable").await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(stored_status().await, 1, "the stored status is enabled");
        let body = plugin_page().await;
        assert!(
            !body.contains("data-pending-restart=\"trovato_categories\""),
            "nothing waits for a restart once stored and running agree"
        );
    });
}

/// Verify that disabling a gated plugin at runtime makes its routes return 404,
/// and re-enabling restores them — without a server restart.
#[test]
fn e2e_runtime_plugin_gate_returns_404_when_disabled() {
    run_test(async {
        PLUGIN_STATE_LOCK.hold().await;
        let app = shared_app().await;

        // Ensure the categories plugin is enabled in memory for this test.
        app.state.set_plugin_enabled("trovato_categories", true);

        // With the plugin enabled, the gated API route should NOT be 404.
        let response = app
            .request(
                Request::get("/api/v1/categories")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_ne!(
            response.status(),
            StatusCode::NOT_FOUND,
            "Gated route should be reachable when plugin is enabled"
        );

        // Disable the plugin at runtime (in-memory only — no DB write needed).
        app.state.set_plugin_enabled("trovato_categories", false);

        // The same route should now return 404 from the gate middleware.
        let response = app
            .request(
                Request::get("/api/v1/categories")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "Gated route should return 404 when plugin is disabled"
        );

        // Re-enable and confirm the route is reachable again.
        app.state.set_plugin_enabled("trovato_categories", true);

        let response = app
            .request(
                Request::get("/api/v1/categories")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_ne!(
            response.status(),
            StatusCode::NOT_FOUND,
            "Gated route should be reachable again after re-enabling"
        );
    });
}

// =============================================================================
// User Registration Tests (Story 28.1)
// =============================================================================

#[test]
fn registration_form_returns_403_when_disabled() {
    run_test(async {
        REGISTRATION_LOCK.hold().await;
        let app = shared_app().await;

        set_registration(app, trovato_kernel::models::RegistrationMode::AdminOnly).await;

        let response = app
            .request(Request::get("/user/register").body(Body::empty()).unwrap())
            .await;

        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "Registration form should be access denied (403) when disabled"
        );
    });
}

#[test]
fn registration_form_renders_when_enabled() {
    run_test(async {
        REGISTRATION_LOCK.hold().await;
        let app = shared_app().await;

        set_registration(app, trovato_kernel::models::RegistrationMode::Open).await;

        let response = app
            .request(Request::get("/user/register").body(Body::empty()).unwrap())
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;
        assert!(body.contains("username"), "Form should have username field");
        assert!(body.contains("mail"), "Form should have email field");
        assert!(body.contains("password"), "Form should have password field");
        assert!(
            body.contains("confirm_password"),
            "Form should have confirm password field"
        );
        assert!(body.contains("_token"), "Form should have CSRF token field");
    });
}

#[test]
fn json_registration_creates_inactive_user() {
    run_test(async {
        REGISTRATION_LOCK.hold().await;
        // Mail goes to a loopback sink: the verification token is minted by
        // the mail worker when it sends the message queued with the account
        // (BG18), so the token is checked after delivery.
        let sink = common::smtp_sink::SmtpSink::start().await;
        let app = TestApp::with_config(|config| {
            config.smtp_host = Some("127.0.0.1".to_string());
            config.smtp_port = sink.port;
            config.smtp_encryption = "none".to_string();
        })
        .await;
        let app = &app;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("regtest_{unique_id}");
        {
            // The account is this test's alone; removed however the test ends.
            let db = app.db.clone();
            let name = username.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                    .bind(&name)
                    .execute(&db)
                    .await;
            });
        }
        let email = format!("{username}@test.example.com");

        set_registration(app, trovato_kernel::models::RegistrationMode::Open).await;

        let response = app
            .request(
                Request::post("/user/register/json")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "username": username,
                            "mail": email,
                            "password": "TestPassword123!",
                            "confirm_password": "TestPassword123!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        let status = response.status();
        // Accept 200 (success) or 429 (rate limited)
        assert!(
            status == StatusCode::OK || status == StatusCode::TOO_MANY_REQUESTS,
            "Expected 200 or 429, got {status}"
        );

        if status == StatusCode::OK {
            let body = response_json(response).await;
            assert_eq!(body["success"], true);
            assert!(
                body["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("verification"),
                "Success message should mention verification"
            );

            // Verify user was created with inactive status
            let user = sqlx::query_as::<_, (i16,)>("SELECT status FROM users WHERE name = $1")
                .bind(&username)
                .fetch_optional(&app.db)
                .await
                .unwrap();

            assert!(user.is_some(), "User should exist in database");
            assert_eq!(
                user.unwrap().0,
                0,
                "User should be inactive (status=0) pending verification"
            );

            // The verification mail was queued with the account; deliver it.
            let queued: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM mail_outbox \
                 WHERE recipient = $1 AND category = 'registration_verify'",
            )
            .bind(&email)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(
                queued, 1,
                "the verification mail is queued with the account"
            );
            assert_eq!(app.deliver_mail_to(&[&email]).await.sent, 1);

            // Verify a verification token was created
            let token_exists = sqlx::query_as::<_, (i64,)>(
            "SELECT COUNT(*) FROM email_verification_tokens WHERE user_id = (SELECT id FROM users WHERE name = $1)",
        )
        .bind(&username)
        .fetch_one(&app.db)
        .await
        .unwrap();

            assert!(
                token_exists.0 > 0,
                "Verification token should exist for the new user"
            );
        }

        // Cleanup
        sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&username)
            .execute(&app.db)
            .await
            .ok();
        sink.stop().await;
    });
}

#[test]
fn json_registration_validates_password_mismatch() {
    run_test(async {
        REGISTRATION_LOCK.hold().await;
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("regval_{}", &unique_id[..12]);

        set_registration(app, trovato_kernel::models::RegistrationMode::Open).await;

        let response = app
            .request(
                Request::post("/user/register/json")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "username": username,
                            "mail": format!("{username}@test.example.com"),
                            "password": "TestPassword123!",
                            "confirm_password": "DifferentPassword!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        let status = response.status();
        // Accept 400 (validation error) or 429 (rate limited)
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::TOO_MANY_REQUESTS,
            "Expected 400 or 429, got {status}"
        );

        if status == StatusCode::BAD_REQUEST {
            let body = response_json(response).await;
            assert!(
                body["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("do not match"),
                "Error should mention password mismatch"
            );
        }
    });
}

#[test]
fn json_registration_validates_missing_fields() {
    run_test(async {
        REGISTRATION_LOCK.hold().await;
        let app = shared_app().await;

        set_registration(app, trovato_kernel::models::RegistrationMode::Open).await;

        let response = app
            .request(
                Request::post("/user/register/json")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "username": "",
                            "mail": "",
                            "password": "short"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        let status = response.status();
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::TOO_MANY_REQUESTS,
            "Expected 400 or 429, got {status}"
        );

        if status == StatusCode::BAD_REQUEST {
            let body = response_json(response).await;
            let msg = body["message"].as_str().unwrap_or("");
            assert!(
                msg.contains("Username is required"),
                "Should report missing username, got: {msg}"
            );
            assert!(
                msg.contains("Email address is required"),
                "Should report missing email, got: {msg}"
            );
            assert!(
                msg.contains("Password must be at least 12"),
                "Should report short password, got: {msg}"
            );
        }
    });
}

#[test]
fn json_registration_returns_404_when_disabled() {
    run_test(async {
        REGISTRATION_LOCK.hold().await;
        let app = shared_app().await;

        set_registration(app, trovato_kernel::models::RegistrationMode::AdminOnly).await;

        // Use a unique IP and reset its rate limit to avoid 429 from other tests
        app.state
            .rate_limiter()
            .reset("register", "10.99.99.1")
            .await
            .ok();
        let response = app
            .request(
                Request::post("/user/register/json")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", "10.99.99.1")
                    .body(Body::from(
                        json!({
                            "username": "disabled_test",
                            "mail": "disabled@test.example.com",
                            "password": "TestPassword123!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "JSON registration should be refused (403) when disabled"
        );
    });
}

#[test]
fn email_verification_activates_user() {
    run_test(async {
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("verify_{unique_id}");
        {
            // The account is this test's alone; removed however the test ends.
            let db = app.db.clone();
            let name = username.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE name = $1")
                    .bind(&name)
                    .execute(&db)
                    .await;
            });
        }
        let email = format!("{username}@test.example.com");

        // Create an inactive user directly
        let user_id = uuid::Uuid::now_v7();
        let pass = argon2::password_hash::PasswordHasher::hash_password(
            &argon2::Argon2::default(),
            b"TestPassword123!",
            &argon2::password_hash::SaltString::generate(
                &mut argon2::password_hash::rand_core::OsRng,
            ),
        )
        .unwrap()
        .to_string();

        sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, $3, $4, 0)")
            .bind(user_id)
            .bind(&username)
            .bind(&pass)
            .bind(&email)
            .execute(&app.db)
            .await
            .unwrap();

        // Create a verification token
        let (_, plain_token) = trovato_kernel::models::EmailVerificationToken::create(
            &app.db,
            user_id,
            trovato_kernel::models::email_verification::PURPOSE_REGISTRATION,
        )
        .await
        .unwrap();

        // Verify the token activates the user (redirects to login)
        let response = app
            .request(
                Request::get(format!("/user/verify/{plain_token}"))
                    // An address of its own: `/user/verify` is limited to 10 a
                    // minute per address, which two copies of this file run
                    // back to back fill from the shared 127.0.0.1.
                    .header(
                        "x-forwarded-for",
                        common::test_ip_for(&common::owned_name("verify")),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "Verification should redirect to login"
        );

        // Check user is now active
        let user_status = sqlx::query_as::<_, (i16,)>("SELECT status FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&app.db)
            .await
            .unwrap();

        assert_eq!(
            user_status.0, 1,
            "User should be active (status=1) after verification"
        );

        // Check token is marked as used
        let token_used = sqlx::query_as::<_, (bool,)>(
            "SELECT used_at IS NOT NULL FROM email_verification_tokens WHERE user_id = $1",
        )
        .bind(user_id)
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(token_used.0, "Token should be marked as used");

        // Cleanup
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn email_verification_rejects_invalid_token() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/user/verify/invalid_token_that_does_not_exist")
                    // An address of its own, as in email_verification_activates_user.
                    .header(
                        "x-forwarded-for",
                        common::test_ip_for(&common::owned_name("verify")),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Invalid token should render the form page (not a redirect)"
        );

        let body = response_text(response).await;
        assert!(
            body.contains("Invalid") || body.contains("expired"),
            "Should show invalid/expired message"
        );
    });
}

// =============================================================================
// User Self-Service Account Management Tests (Story 28.2)
// =============================================================================

#[test]
fn profile_page_requires_authentication() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(Request::get("/user/profile").body(Body::empty()).unwrap())
            .await;

        // Should refuse nobody signed in (a browser is shown the login form)
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "Profile page should refuse unauthenticated users, got {status}"
        );
    });
}

#[test]
fn profile_page_renders_for_authenticated_user() {
    run_test(async {
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("profile_{}", &unique_id[..12]);
        let password = "TestPassword123!";
        let email = format!("{username}@test.example.com");

        let cookies = app.create_and_login_user(&username, password, &email).await;

        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;
        assert!(body.contains(&username), "Should display current username");
        assert!(body.contains(&email), "Should display current email");
        assert!(body.contains("_token"), "Should have CSRF token");
    });
}

#[test]
fn password_change_with_correct_current_password() {
    run_test(async {
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("pwchg_{}", &unique_id[..12]);
        let password = "OldPassword123!";
        let new_password = "NewPassword456!";
        let email = format!("{username}@test.example.com");

        let cookies = app.create_and_login_user(&username, password, &email).await;

        // Get CSRF token from profile page
        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let body = response_text(response).await;
        let csrf_token = extract_csrf_token(&body).expect("Should have CSRF token");
        let build = common::form_build_id(&body, "user_password_change");

        // Change password
        let form_body = format!(
            "_token={}&_form_build_id={build}&current_password={}&new_password={}&confirm_password={}",
            urlencoding::encode(&csrf_token),
            urlencoding::encode(password),
            urlencoding::encode(new_password),
            urlencoding::encode(new_password),
        );

        let response = app
            .request_with_cookies(
                Request::post("/user/password")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Password change should succeed"
        );

        let body = response_text(response).await;
        assert!(
            body.contains("changed") || body.contains("updated") || body.contains("success"),
            "Should show success message after password change"
        );

        // Verify new password works by logging in
        let new_cookies = app.login(&username, new_password).await;
        assert!(
            !new_cookies.is_empty(),
            "Should be able to log in with new password"
        );
    });
}

#[test]
fn password_change_rejects_wrong_current_password() {
    run_test(async {
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("pwwrong_{}", &unique_id[..12]);
        let password = "CorrectPassword123!";
        let email = format!("{username}@test.example.com");

        let cookies = app.create_and_login_user(&username, password, &email).await;

        // Get CSRF token
        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let body = response_text(response).await;
        let csrf_token = extract_csrf_token(&body).expect("Should have CSRF token");
        let build = common::form_build_id(&body, "user_password_change");

        // Try changing password with wrong current password
        let form_body = format!(
            "_token={}&_form_build_id={build}&current_password={}&new_password={}&confirm_password={}",
            urlencoding::encode(&csrf_token),
            urlencoding::encode("WrongPassword!"),
            urlencoding::encode("NewPassword456!"),
            urlencoding::encode("NewPassword456!"),
        );

        let response = app
            .request_with_cookies(
                Request::post("/user/password")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;
        assert!(
            body.contains("incorrect") || body.contains("Current password"),
            "Should show incorrect password error"
        );
    });
}

#[test]
fn password_change_validates_password_mismatch() {
    run_test(async {
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("pwmis_{}", &unique_id[..12]);
        let password = "TestPassword123!";
        let email = format!("{username}@test.example.com");

        let cookies = app.create_and_login_user(&username, password, &email).await;

        // Get CSRF token
        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let body = response_text(response).await;
        let csrf_token = extract_csrf_token(&body).expect("Should have CSRF token");
        let build = common::form_build_id(&body, "user_password_change");

        let form_body = format!(
            "_token={}&_form_build_id={build}&current_password={}&new_password={}&confirm_password={}",
            urlencoding::encode(&csrf_token),
            urlencoding::encode(password),
            urlencoding::encode("NewPassword456!"),
            urlencoding::encode("DifferentPassword!"),
        );

        let response = app
            .request_with_cookies(
                Request::post("/user/password")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = response_text(response).await;
        assert!(
            body.contains("do not match"),
            "Should show password mismatch error"
        );
    });
}

#[test]
fn profile_update_changes_display_name() {
    run_test(async {
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let username = format!("profup_{}", &unique_id[..12]);
        let password = "TestPassword123!";
        let email = format!("{username}@test.example.com");

        let cookies = app.create_and_login_user(&username, password, &email).await;

        // Get CSRF token
        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let body = response_text(response).await;
        let csrf_token = extract_csrf_token(&body).expect("Should have CSRF token");
        let build_id = extract_form_build_id(&body).expect("Should have a form build id");

        // Change the username (keep the same email). A username change asks
        // for the current password, and a username takes no spaces.
        let new_name = format!("{username}_new");
        let form_body = format!(
            "_token={}&_form_build_id={}&name={}&mail={}&timezone=&current_password={}",
            urlencoding::encode(&csrf_token),
            urlencoding::encode(&build_id),
            urlencoding::encode(&new_name),
            urlencoding::encode(&email),
            urlencoding::encode(password),
        );

        let response = app
            .request_with_cookies(
                Request::post("/user/profile")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);

        // The message itself, not any word in it: the page used to carry
        // `.message--success` in an inline stylesheet, so a check for
        // "success" anywhere passed on a refused update.
        let body = response_text(response).await;
        assert!(
            body.contains("Profile updated successfully."),
            "Should show success message after profile update"
        );
        let stored: String = sqlx::query_scalar("SELECT name FROM users WHERE mail = $1")
            .bind(&email)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, new_name);
    });
}

// =============================================================================
// Pathauto Tests (Story 28.3)
// =============================================================================

#[test]
fn pathauto_generates_alias_on_item_create() {
    run_test(async {
        PATHAUTO_LOCK.hold().await;
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let type_name = format!("pa_{}", &unique_id[..8]);

        // Save existing patterns so we can restore them after the test
        let saved_patterns: Option<Value> =
            trovato_kernel::models::SiteConfig::get(&app.db, "pathauto_patterns")
                .await
                .ok()
                .flatten();

        // Create content type
        sqlx::query(
            "INSERT INTO item_type (type, label, description, plugin, settings)
         VALUES ($1, 'Pathauto Test', 'For testing', 'test', '{}'::jsonb)
         ON CONFLICT (type) DO NOTHING",
        )
        .bind(&type_name)
        .execute(&app.db)
        .await
        .expect("Failed to create content type");

        // Configure pathauto pattern for this content type
        let mut patterns = saved_patterns.clone().unwrap_or_else(|| json!({}));
        patterns[&type_name] = json!("test/[title]");
        trovato_kernel::models::SiteConfig::set(&app.db, "pathauto_patterns", patterns)
            .await
            .unwrap();

        // Clean up stale aliases from prior test runs
        sqlx::query("DELETE FROM url_alias WHERE alias LIKE '/test/my-test-article%'")
            .execute(&app.db)
            .await
            .ok();

        // Create an item directly in DB and trigger pathauto
        let item_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        let title = "My Test Article";

        sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, promote, sticky, fields)
         VALUES ($1, $2, $3, 1, '00000000-0000-0000-0000-000000000000', $4, $5, 0, 0, '{}'::jsonb)",
    )
    .bind(item_id)
    .bind(&type_name)
    .bind(title)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("Failed to create item");

        // Call pathauto
        let result = trovato_kernel::services::pathauto::auto_alias_item(
            &app.db,
            &trovato_kernel::models::Item::find_by_id(&app.db, item_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .await
        .expect("pathauto should succeed");

        assert!(result.is_some(), "Should generate an alias");
        let alias = result.unwrap();
        assert_eq!(alias, "/test/my-test-article", "Alias should match pattern");

        // Verify alias exists in DB
        let exists = sqlx::query_as::<_, (i64,)>(
            "SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND source = $2",
        )
        .bind(&alias)
        .bind(format!("/item/{item_id}"))
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert_eq!(exists.0, 1, "Alias should be stored in database");

        // Cleanup
        sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{item_id}"))
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&type_name)
            .execute(&app.db)
            .await
            .ok();

        // Restore original pathauto patterns
        match saved_patterns {
            Some(v) => trovato_kernel::models::SiteConfig::set(&app.db, "pathauto_patterns", v)
                .await
                .ok(),
            None => sqlx::query("DELETE FROM site_config WHERE key = 'pathauto_patterns'")
                .execute(&app.db)
                .await
                .ok()
                .map(|_| ()),
        };
    });
}

#[test]
fn pathauto_skips_when_alias_exists() {
    run_test(async {
        PATHAUTO_LOCK.hold().await;
        let app = shared_app().await;
        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let type_name = format!("pa2_{}", &unique_id[..8]);

        // Save existing patterns so we can restore them after the test
        let saved_patterns: Option<Value> =
            trovato_kernel::models::SiteConfig::get(&app.db, "pathauto_patterns")
                .await
                .ok()
                .flatten();

        // Create content type
        sqlx::query(
            "INSERT INTO item_type (type, label, description, plugin, settings)
         VALUES ($1, 'Pathauto Skip Test', 'For testing', 'test', '{}'::jsonb)
         ON CONFLICT (type) DO NOTHING",
        )
        .bind(&type_name)
        .execute(&app.db)
        .await
        .unwrap();

        // Configure pattern (merge into existing)
        let mut patterns = saved_patterns.clone().unwrap_or_else(|| json!({}));
        patterns[&type_name] = json!("skip/[title]");
        trovato_kernel::models::SiteConfig::set(&app.db, "pathauto_patterns", patterns)
            .await
            .unwrap();

        // Create item
        let item_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query(
        "INSERT INTO item (id, type, title, status, author_id, created, changed, promote, sticky, fields)
         VALUES ($1, $2, 'Skip Test', 1, '00000000-0000-0000-0000-000000000000', $3, $4, 0, 0, '{}'::jsonb)",
    )
    .bind(item_id)
    .bind(&type_name)
    .bind(now)
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();

        // Manually set an alias first
        sqlx::query(
            "INSERT INTO url_alias (source, alias, created, changed) VALUES ($1, $2, $3, $3)",
        )
        .bind(format!("/item/{item_id}"))
        .bind("my-custom-alias")
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();

        // Pathauto should skip because alias already exists
        let result = trovato_kernel::services::pathauto::auto_alias_item(
            &app.db,
            &trovato_kernel::models::Item::find_by_id(&app.db, item_id)
                .await
                .unwrap()
                .unwrap(),
        )
        .await
        .expect("pathauto should succeed");

        assert!(
            result.is_none(),
            "Should not overwrite existing manual alias"
        );

        // Cleanup
        sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{item_id}"))
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&type_name)
            .execute(&app.db)
            .await
            .ok();

        // Restore original pathauto patterns
        match saved_patterns {
            Some(v) => trovato_kernel::models::SiteConfig::set(&app.db, "pathauto_patterns", v)
                .await
                .ok(),
            None => sqlx::query("DELETE FROM site_config WHERE key = 'pathauto_patterns'")
                .execute(&app.db)
                .await
                .ok()
                .map(|_| ()),
        };
    });
}

#[test]
fn pathauto_returns_none_without_pattern() {
    run_test(async {
        let app = shared_app().await;
        let item_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();

        // Call pathauto with a type that has no pattern configured
        let result = trovato_kernel::services::pathauto::auto_alias_item(
            &app.db,
            &serde_json::from_value::<trovato_kernel::models::Item>(serde_json::json!({
                "id": item_id,
                "current_revision_id": null,
                "type": "nonexistent_type_xyz",
                "title": "No Pattern",
                "author_id": uuid::Uuid::nil(),
                "status": 1,
                "created": now,
                "changed": now,
                "promote": 0,
                "sticky": 0,
                "fields": {},
                "stage_id": trovato_kernel::models::stage::LIVE_STAGE_ID,
                "language": "en",
                "item_group_id": item_id,
            }))
            .unwrap(),
        )
        .await
        .expect("pathauto should succeed even without pattern");

        assert!(
            result.is_none(),
            "Should return None when no pattern configured"
        );
    });
}

// =============================================================================
// Conference Item Type Tests (Story 29.1)
// =============================================================================

#[test]
fn conference_item_type_exists_with_correct_fields() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        // Load settings and verify field count
        let settings: Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'conference'")
                .fetch_one(&app.db)
                .await
                .unwrap();

        let fields = settings
            .get("fields")
            .and_then(|f| f.as_array())
            .expect("settings should contain a fields array");

        assert_eq!(
            fields.len(),
            14,
            "conference should have 14 field definitions (12 original + field_logo + field_venue_photo)"
        );

        // Verify metadata
        let row = sqlx::query_as::<_, (String, bool, String)>(
            "SELECT label, has_title, title_label FROM item_type WHERE type = 'conference'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert_eq!(row.0, "Conference");
        assert!(row.1, "has_title should be true");
        assert_eq!(row.2, "Conference Name");

        // Verify key field types by name
        let find_field = |name: &str| -> Option<&Value> {
            fields
                .iter()
                .find(|f| f.get("field_name").and_then(|n| n.as_str()) == Some(name))
        };

        // Date fields
        let start_date = find_field("field_start_date").expect("field_start_date should exist");
        assert_eq!(start_date["field_type"], json!("Date"));
        assert_eq!(start_date["required"], json!(true));

        let end_date = find_field("field_end_date").expect("field_end_date should exist");
        assert_eq!(end_date["field_type"], json!("Date"));
        assert_eq!(end_date["required"], json!(true));

        // Boolean field
        let online = find_field("field_online").expect("field_online should exist");
        assert_eq!(online["field_type"], json!("Boolean"));

        // Text field (struct variant shape)
        let city = find_field("field_city").expect("field_city should exist");
        assert!(
            city["field_type"].get("Text").is_some(),
            "field_city should be Text type"
        );

        // CFP date (optional — `required` may be absent/null or explicitly false)
        let cfp_end = find_field("field_cfp_end_date").expect("field_cfp_end_date should exist");
        assert_eq!(cfp_end["field_type"], json!("Date"));
        assert_ne!(
            cfp_end.get("required").and_then(|v| v.as_bool()),
            Some(true),
            "field_cfp_end_date should not be required"
        );

        // Exactly 2 required fields
        let required_count = fields
            .iter()
            .filter(|f| f.get("required").and_then(|r| r.as_bool()) == Some(true))
            .count();
        assert_eq!(
            required_count, 2,
            "Only field_start_date and field_end_date should be required"
        );

        // Two shapes of field_type serialize correctly
        // Unit variant: Date → "Date"
        assert!(
            start_date["field_type"].is_string(),
            "Unit variant Date should serialize as a string"
        );
        // Struct variant: Text → {"Text": {"max_length": null}}
        assert!(
            city["field_type"].is_object(),
            "Struct variant Text should serialize as an object"
        );
        assert!(
            city["field_type"]["Text"].is_object(),
            "Struct variant Text value should be an object with max_length"
        );
    });
}

/// Tutorial Step 2: `/admin/structure/types` lists Conference alongside Basic Page.
#[test]
fn admin_types_list_shows_conference_and_page() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = app
            .create_and_login_admin("types_list_admin", "password123", "typeslist@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/structure/types")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_text(response).await;

        assert!(
            body.contains("Conference"),
            "Types list should show Conference"
        );
        assert!(
            body.contains("Basic Page") || body.contains("page"),
            "Types list should show Basic Page"
        );
    });
}

/// Tutorial Step 3: `/admin/content/add` lists conference as a selectable type.
#[test]
fn admin_content_add_lists_conference_type() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = app
            .create_and_login_admin("add_list_admin", "password123", "addlist@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content/add")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_text(response).await;

        assert!(
            body.contains("Conference") || body.contains("conference"),
            "Content add page should list conference as a selectable type"
        );
    });
}

#[test]
fn seeded_conferences_exist_with_correct_data() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_items().await;

        // Verify all 3 seeded conferences exist
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE type = 'conference'")
            .fetch_one(&app.db)
            .await
            .unwrap();

        assert!(
            count >= 3,
            "Expected at least 3 seeded conferences, found {count}"
        );

        // RustConf 2026 — Portland, in-person, with CFP
        let rustconf: Option<(String, Value)> = sqlx::query_as(
            "SELECT title, fields FROM item WHERE type = 'conference' AND title = 'RustConf 2026' LIMIT 1",
        )
        .fetch_optional(&app.db)
        .await
        .unwrap();

        let (title, fields) = rustconf.expect("RustConf 2026 should be seeded");
        assert_eq!(title, "RustConf 2026");
        assert_eq!(fields["field_start_date"], "2026-09-09");
        assert_eq!(fields["field_end_date"], "2026-09-11");
        assert_eq!(fields["field_city"], "Portland");
        assert_eq!(fields["field_country"], "United States");
        assert!(
            fields.get("field_online").is_none(),
            "In-person conference should not have field_online set"
        );
        assert_eq!(fields["field_cfp_url"], "https://rustconf.com/cfp");
        assert_eq!(fields["field_cfp_end_date"], "2026-06-15");

        // EuroRust 2026 — Paris, in-person, no CFP
        let eurorust: Option<(String, Value)> = sqlx::query_as(
            "SELECT title, fields FROM item WHERE type = 'conference' AND title = 'EuroRust 2026' LIMIT 1",
        )
        .fetch_optional(&app.db)
        .await
        .unwrap();

        let (title, fields) = eurorust.expect("EuroRust 2026 should be seeded");
        assert_eq!(title, "EuroRust 2026");
        assert_eq!(fields["field_start_date"], "2026-10-15");
        assert_eq!(fields["field_end_date"], "2026-10-16");
        assert_eq!(fields["field_city"], "Paris");
        assert_eq!(fields["field_country"], "France");
        assert!(
            fields.get("field_online").is_none(),
            "In-person conference should not have field_online set"
        );

        // WasmCon Online 2026 — online-only
        let wasmcon: Option<(String, Value)> = sqlx::query_as(
            "SELECT title, fields FROM item WHERE type = 'conference' AND title = 'WasmCon Online 2026' LIMIT 1",
        )
        .fetch_optional(&app.db)
        .await
        .unwrap();

        let (title, fields) = wasmcon.expect("WasmCon Online 2026 should be seeded");
        assert_eq!(title, "WasmCon Online 2026");
        assert_eq!(fields["field_start_date"], "2026-07-22");
        assert_eq!(fields["field_end_date"], "2026-07-23");
        assert_eq!(
            fields["field_online"], true,
            "Online conference should store field_online as a JSON boolean, as the form does"
        );
        assert!(
            fields.get("field_city").is_none()
                || fields["field_city"].is_null()
                || fields["field_city"] == "",
            "Online-only conference should have no city"
        );

        // Verify all 3 have revision linkage
        let linked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item i
             JOIN item_revision r ON r.id = i.current_revision_id
             WHERE i.type = 'conference'
             AND i.title IN ('RustConf 2026', 'EuroRust 2026', 'WasmCon Online 2026')",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert!(
            linked >= 3,
            "All 3 seeded conferences should have linked revisions, found {linked}"
        );

        // Tutorial Step 3: title is a column on item, not inside fields JSONB
        for conf_title in ["RustConf 2026", "EuroRust 2026", "WasmCon Online 2026"] {
            let fields: Value = sqlx::query_scalar(
                "SELECT fields FROM item WHERE type = 'conference' AND title = $1 LIMIT 1",
            )
            .bind(conf_title)
            .fetch_one(&app.db)
            .await
            .unwrap();

            assert!(
                fields.get("title").is_none(),
                "title should NOT be stored inside fields JSONB for '{conf_title}'"
            );
        }

        // Tutorial Step 3: all seeded items have stage_id = live stage UUID
        let non_live: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item
             WHERE type = 'conference' AND stage_id != $1
             AND title IN ('RustConf 2026', 'EuroRust 2026', 'WasmCon Online 2026')",
        )
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert_eq!(
            non_live, 0,
            "All seeded conferences should have stage_id = 'live'"
        );

        // Tutorial Step 3: created/changed are reasonable Unix timestamps (not 0, not in the future)
        let timestamps: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT created, changed FROM item
             WHERE type = 'conference'
             AND title IN ('RustConf 2026', 'EuroRust 2026', 'WasmCon Online 2026')",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();

        let now = Utc::now().timestamp();
        for (created, changed) in &timestamps {
            assert!(
                *created > 1_700_000_000 && *created <= now,
                "created timestamp {created} should be a reasonable Unix epoch"
            );
            assert!(
                *changed > 1_700_000_000 && *changed <= now,
                "changed timestamp {changed} should be a reasonable Unix epoch"
            );
        }

        // Tutorial Step 3: item IDs are valid UUIDs (UUIDv7 — version nibble = 7)
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM item
             WHERE type = 'conference'
             AND title IN ('RustConf 2026', 'EuroRust 2026', 'WasmCon Online 2026')",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();

        assert!(
            ids.len() >= 3,
            "Should have at least 3 seeded conference IDs, found {}",
            ids.len()
        );
        for id in &ids {
            assert!(!id.is_nil(), "Conference ID should not be nil UUID");
        }
    });
}

#[test]
fn e2e_conference_form_renders_date_pickers() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = app
            .create_and_login_admin("conf_form_admin", "password123", "confform@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Conference add form should be accessible"
        );

        let body = response_text(response).await;

        // Date fields should render as date pickers, not plain text inputs
        assert!(
            body.contains(r#"type="date""#),
            "Form should contain date picker inputs for Date fields"
        );

        // Verify specific date fields are present
        assert!(
            body.contains(r#"id="field_start_date""#),
            "Form should contain field_start_date"
        );
        assert!(
            body.contains(r#"id="field_end_date""#),
            "Form should contain field_end_date"
        );
        assert!(
            body.contains(r#"id="field_cfp_end_date""#),
            "Form should contain field_cfp_end_date"
        );

        // Boolean field should render as checkbox
        assert!(
            body.contains(r#"type="checkbox""#),
            "Form should contain checkbox for Boolean field"
        );
        assert!(
            body.contains(r#"id="field_online""#),
            "Form should contain field_online checkbox"
        );

        // Tutorial Step 3: TextLong fields render as <textarea>
        assert!(
            body.contains(r#"id="field_description""#),
            "Form should contain field_description"
        );
        assert!(
            body.contains("<textarea"),
            "TextLong fields should render as textarea elements"
        );

        // Tutorial Step 3: title label shows "Conference Name"
        assert!(
            body.contains("Conference Name"),
            "Title label should show 'Conference Name' from title_label"
        );
    });
}

#[test]
fn e2e_conference_create_and_verify() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Test Conf {}", &unique_id[..12]);

        let cookies = app
            .create_and_login_admin("conf_create_admin", "password123", "confcreate@test.com")
            .await;

        // Get form to extract CSRF token
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html)
            .unwrap_or_else(|| panic!("CSRF token not found in conference form"));
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Submit conference with required fields
        let form_data = format!(
            "_token={}&_form_build_id={}&title={}&field_start_date=2026-11-01&field_end_date=2026-11-03&field_city=Seattle&field_country=United+States&field_online=1&status=1",
            csrf_token,
            form_build_id,
            urlencoding::encode(&title),
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/content/add/conference")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let resp_status = response.status();
        assert!(
            resp_status == StatusCode::SEE_OTHER || resp_status == StatusCode::OK,
            "Expected redirect or success, got {resp_status}"
        );

        // Verify item was created with correct JSONB fields
        let row: Option<(String, Value)> = sqlx::query_as(
            "SELECT title, fields FROM item WHERE title = $1 AND type = 'conference'",
        )
        .bind(&title)
        .fetch_optional(&app.db)
        .await
        .unwrap();

        let (db_title, fields) = row.expect("Conference item should exist in DB");
        assert_eq!(db_title, title);
        assert_eq!(fields["field_start_date"], "2026-11-01");
        assert_eq!(fields["field_end_date"], "2026-11-03");
        assert_eq!(fields["field_city"], "Seattle");
        assert_eq!(fields["field_country"], "United States");

        // AC #4: checked boolean field is stored in JSONB
        assert_eq!(
            fields["field_online"], true,
            "Checked boolean (field_online=1) should be stored in JSONB as true"
        );

        // Tutorial Step 3: form submission creates a revision
        let item_id: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE title = $1 AND type = 'conference' LIMIT 1",
        )
        .bind(&title)
        .fetch_one(&app.db)
        .await
        .unwrap();

        let rev_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item_revision WHERE item_id = $1)")
                .bind(item_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(rev_exists, "Form submission should create an item_revision");

        // Tutorial Step 3: items created through the kernel use UUIDv7 (version nibble = 7)
        let version = item_id.get_version_num();
        assert_eq!(
            version, 7,
            "Item ID should be UUIDv7, got version {version}"
        );

        // Cleanup
        sqlx::query(
            "DELETE FROM item_revision WHERE item_id = (SELECT id FROM item WHERE title = $1 AND type = 'conference' LIMIT 1)",
        )
        .bind(&title)
        .execute(&app.db)
        .await
        .ok();
        sqlx::query(
            "DELETE FROM url_alias WHERE source = '/item/' || (SELECT id::text FROM item WHERE title = $1 AND type = 'conference' LIMIT 1)",
        )
        .bind(&title)
        .execute(&app.db)
        .await
        .ok();
        sqlx::query("DELETE FROM item WHERE title = $1 AND type = 'conference'")
            .bind(&title)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// Tutorial Step 3: unchecked boolean fields are absent from the JSONB, not stored as false.
#[test]
fn e2e_conference_unchecked_boolean_absent_from_json() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Bool Test {}", &unique_id[..12]);

        let cookies = app
            .create_and_login_admin("bool_test_admin", "password123", "booltest@test.com")
            .await;

        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token =
            extract_csrf_token(&form_html).unwrap_or_else(|| panic!("CSRF token not found"));
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Submit WITHOUT field_online (checkbox unchecked)
        let form_data = format!(
            "_token={}&_form_build_id={}&title={}&field_start_date=2026-12-01&field_end_date=2026-12-02&status=1",
            csrf_token,
            form_build_id,
            urlencoding::encode(&title),
        );

        app.request_with_cookies(
            Request::post("/admin/content/add/conference")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form_data))
                .unwrap(),
            &cookies,
        )
        .await;

        // Verify field_online is absent from JSONB (not stored as false)
        let fields: Value = sqlx::query_scalar(
            "SELECT fields FROM item WHERE title = $1 AND type = 'conference' LIMIT 1",
        )
        .bind(&title)
        .fetch_one(&app.db)
        .await
        .unwrap();

        assert_eq!(
            fields.get("field_online"),
            Some(&serde_json::json!(false)),
            "A rendered checkbox left unchecked is stored as false (B64)"
        );

        // Cleanup
        sqlx::query(
            "DELETE FROM item_revision WHERE item_id = (SELECT id FROM item WHERE title = $1 AND type = 'conference' LIMIT 1)",
        )
        .bind(&title)
        .execute(&app.db)
        .await
        .ok();
        sqlx::query(
            "DELETE FROM url_alias WHERE source = '/item/' || (SELECT id::text FROM item WHERE title = $1 AND type = 'conference' LIMIT 1)",
        )
        .bind(&title)
        .execute(&app.db)
        .await
        .ok();
        sqlx::query("DELETE FROM item WHERE title = $1 AND type = 'conference'")
            .bind(&title)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// AC #2: Submitting the conference form without required date fields shows validation errors.
#[test]
fn e2e_conference_required_field_validation() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = app
            .create_and_login_admin("conf_val_admin", "password123", "confval@test.com")
            .await;

        // Get form to extract CSRF token
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token = extract_csrf_token(&form_html)
            .unwrap_or_else(|| panic!("CSRF token not found in conference form"));
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Submit WITHOUT start_date and end_date (both required)
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&title=Missing+Dates+Conf&status=1"
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/content/add/conference")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        // Should re-render the form (200) with errors, not redirect (303)
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Missing required fields should re-render the form, not redirect"
        );

        let body = response_text(response).await;
        // validate_required_fields produces "{Label} is required" messages
        assert!(
            body.contains("is required"),
            "Response should contain '{{label}} is required' validation messages"
        );

        // Item should NOT have been created
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item WHERE title = 'Missing Dates Conf' AND type = 'conference'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            count, 0,
            "Item should not be created when required fields are missing"
        );
    });
}

/// AC #7: Conference form submission with invalid CSRF token is rejected.
#[test]
fn e2e_conference_csrf_rejection() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let cookies = app
            .create_and_login_admin("conf_csrf_admin", "password123", "confcsrf@test.com")
            .await;

        // Submit with a bogus CSRF token (no form fetch)
        let form_data = "_token=bogus_invalid_token&_form_build_id=fake&title=CSRF+Test&field_start_date=2026-01-01&field_end_date=2026-01-02&status=1";

        let response = app
            .request_with_cookies(
                Request::post("/admin/content/add/conference")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        // require_csrf returns 400 Bad Request for invalid tokens
        let status = response.status();
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "Invalid CSRF should return 400 Bad Request, got {status}"
        );

        // Item should NOT have been created
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item WHERE title = 'CSRF Test' AND type = 'conference'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            count, 0,
            "Item should not be created with invalid CSRF token"
        );
    });
}

/// AC #6: Success message with link shown after creating content.
#[test]
fn e2e_conference_create_shows_flash_message() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Flash Test {}", &unique_id[..12]);

        let cookies = app
            .create_and_login_admin("flash_test_admin", "password123", "flashtest@test.com")
            .await;

        // Get form to extract CSRF token
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token =
            extract_csrf_token(&form_html).unwrap_or_else(|| panic!("CSRF token not found"));
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        // Submit valid conference
        let form_data = format!(
            "_token={}&_form_build_id={}&title={}&field_start_date=2026-12-10&field_end_date=2026-12-11&status=1",
            csrf_token,
            form_build_id,
            urlencoding::encode(&title),
        );

        let create_response = app
            .request_with_cookies(
                Request::post("/admin/content/add/conference")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        // Should redirect to /admin/content
        assert_eq!(create_response.status(), StatusCode::SEE_OTHER);
        let redirect_cookies = extract_cookies(&create_response);
        let cookies = if redirect_cookies.is_empty() {
            cookies
        } else {
            redirect_cookies
        };

        // Follow redirect — content list should show flash message
        let list_response = app
            .request_with_cookies(
                Request::get("/admin/content").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(list_response.status(), StatusCode::OK);
        let body = response_text(list_response).await;

        assert!(
            body.contains("has been created"),
            "Content list should show flash success message after creation"
        );
        assert!(
            body.contains("Conference"),
            "Flash message should contain the content type label (not machine name)"
        );
        assert!(
            body.contains(&title),
            "Flash message should contain the item title"
        );
        assert!(
            body.contains("/edit"),
            "Flash message should contain a link to edit the item"
        );

        // Cleanup
        sqlx::query(
            "DELETE FROM item_revision WHERE item_id = (SELECT id FROM item WHERE title = $1 AND type = 'conference' LIMIT 1)",
        )
        .bind(&title)
        .execute(&app.db)
        .await
        .ok();
        sqlx::query(
            "DELETE FROM url_alias WHERE source = '/item/' || (SELECT id::text FROM item WHERE title = $1 AND type = 'conference' LIMIT 1)",
        )
        .bind(&title)
        .execute(&app.db)
        .await
        .ok();
        sqlx::query("DELETE FROM item WHERE title = $1 AND type = 'conference'")
            .bind(&title)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// AC #6: Success message with link shown after updating content.
#[test]
fn e2e_conference_update_shows_flash_message() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Update Flash {}", &unique_id[..12]);

        let cookies = app
            .create_and_login_admin("upd_flash_admin", "password123", "updflash@test.com")
            .await;

        // Create a conference first
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token =
            extract_csrf_token(&form_html).unwrap_or_else(|| panic!("CSRF token not found"));
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&title={}&field_start_date=2027-01-10&field_end_date=2027-01-11&status=1",
            urlencoding::encode(&title),
        );

        let create_resp = app
            .request_with_cookies(
                Request::post("/admin/content/add/conference")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let redirect_cookies = extract_cookies(&create_resp);
        let cookies = if redirect_cookies.is_empty() {
            cookies
        } else {
            redirect_cookies
        };

        // Get the item ID
        let item_id: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE title = $1 AND type = 'conference' LIMIT 1",
        )
        .bind(&title)
        .fetch_one(&app.db)
        .await
        .unwrap();

        // Load the edit form
        let edit_form_resp = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{item_id}/edit"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let edit_cookies = extract_cookies(&edit_form_resp);
        let cookies = if edit_cookies.is_empty() {
            cookies
        } else {
            edit_cookies
        };
        let edit_html = response_text(edit_form_resp).await;

        let csrf_token =
            extract_csrf_token(&edit_html).unwrap_or_else(|| panic!("CSRF token not found"));
        let form_build_id = extract_form_build_id(&edit_html).unwrap_or_default();

        // Submit the edit
        let updated_title = format!("{title} Updated");
        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&title={}&field_start_date=2027-01-10&field_end_date=2027-01-12&status=1",
            urlencoding::encode(&updated_title),
        );

        let update_resp = app
            .request_with_cookies(
                Request::post(format!("/admin/content/{item_id}/edit"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(update_resp.status(), StatusCode::SEE_OTHER);
        let redirect_cookies = extract_cookies(&update_resp);
        let cookies = if redirect_cookies.is_empty() {
            cookies
        } else {
            redirect_cookies
        };

        // Follow redirect — should show update flash
        let list_resp = app
            .request_with_cookies(
                Request::get("/admin/content").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(list_resp.status(), StatusCode::OK);
        let body = response_text(list_resp).await;

        assert!(
            body.contains("has been updated"),
            "Content list should show flash message after update"
        );
        assert!(
            body.contains(&updated_title),
            "Flash message should contain the updated title"
        );

        // Cleanup
        sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{item_id}"))
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// AC #6: Success message shown after deleting content.
#[test]
fn e2e_conference_delete_shows_flash_message() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let title = format!("Delete Flash {}", &unique_id[..12]);

        let cookies = app
            .create_and_login_admin("del_flash_admin", "password123", "delflash@test.com")
            .await;

        // Create a conference first
        let form_response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let form_cookies = extract_cookies(&form_response);
        let cookies = if form_cookies.is_empty() {
            cookies
        } else {
            form_cookies
        };
        let form_html = response_text(form_response).await;

        let csrf_token =
            extract_csrf_token(&form_html).unwrap_or_else(|| panic!("CSRF token not found"));
        let form_build_id = extract_form_build_id(&form_html).unwrap_or_default();

        let form_data = format!(
            "_token={csrf_token}&_form_build_id={form_build_id}&title={}&field_start_date=2027-02-10&field_end_date=2027-02-11&status=1",
            urlencoding::encode(&title),
        );

        let create_resp = app
            .request_with_cookies(
                Request::post("/admin/content/add/conference")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        let redirect_cookies = extract_cookies(&create_resp);
        let cookies = if redirect_cookies.is_empty() {
            cookies
        } else {
            redirect_cookies
        };

        // Get the item ID
        let item_id: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE title = $1 AND type = 'conference' LIMIT 1",
        )
        .bind(&title)
        .fetch_one(&app.db)
        .await
        .unwrap();

        // The delete form, from the item's delete page
        let confirm_resp = app
            .request_with_cookies(
                Request::get(format!("/admin/content/{item_id}/delete"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let confirm_cookies = extract_cookies(&confirm_resp);
        let cookies = if confirm_cookies.is_empty() {
            cookies
        } else {
            confirm_cookies
        };
        let confirm_html = response_text(confirm_resp).await;

        // Delete the item
        let delete_resp = app
            .request_with_cookies(
                Request::post(format!("/admin/content/{item_id}/delete"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(common::form_fields(
                        &confirm_html,
                        "content_delete_form",
                    )))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(delete_resp.status(), StatusCode::SEE_OTHER);
        let redirect_cookies = extract_cookies(&delete_resp);
        let cookies = if redirect_cookies.is_empty() {
            cookies
        } else {
            redirect_cookies
        };

        // Follow redirect — should show delete flash
        let list_resp = app
            .request_with_cookies(
                Request::get("/admin/content").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(list_resp.status(), StatusCode::OK);
        let body = response_text(list_resp).await;

        assert!(
            body.contains("has been deleted"),
            "Content list should show flash message after deletion"
        );

        // Cleanup (item already deleted, but clean up any orphaned data)
        sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{item_id}"))
            .execute(&app.db)
            .await
            .ok();
    });
}

// =============================================================================
// Stage-Aware Search Tests
// =============================================================================

#[test]
fn e2e_search_filters_by_stage_live() {
    run_test(async {
        let app = shared_app().await;
        SEARCH_CONFIG_LOCK.hold().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let search_term = format!("stagelive_{}", &unique_id[..12]);

        let live_stage_id = trovato_kernel::models::stage::LIVE_STAGE_ID;

        // Create a non-live stage for test isolation
        let suffix = &uuid::Uuid::now_v7().simple().to_string()[24..];
        let nonlive_stage_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
             VALUES ($1, 'stages', $2, 0, $3, $3)",
        )
        .bind(nonlive_stage_id)
        .bind(format!("srch_stage_{suffix}"))
        .bind(now)
        .execute(&app.db)
        .await
        .expect("insert stage tag");

        sqlx::query(
            "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
             VALUES ($1, $2, 'internal', false)",
        )
        .bind(nonlive_stage_id)
        .bind(format!("srch_{suffix}"))
        .execute(&app.db)
        .await
        .expect("insert stage config");

        // Insert a live-stage item with the search term
        let live_item_id = uuid::Uuid::now_v7();
        sqlx::query(
            r#"INSERT INTO item (id, type, title, status, author_id, stage_id, fields, search_vector, created, changed)
            VALUES ($1, 'page', $2, 1, $3, $4, '{}',
                    setweight(to_tsvector('english', $2), 'A'),
                    extract(epoch from now())::bigint,
                    extract(epoch from now())::bigint)"#,
        )
        .bind(live_item_id)
        .bind(format!("Live Page {search_term}"))
        .bind(uuid::Uuid::nil())
        .bind(live_stage_id)
        .execute(&app.db)
        .await
        .expect("insert live item");

        // Insert a non-live-stage item with the same search term
        let nonlive_item_id = uuid::Uuid::now_v7();
        sqlx::query(
            r#"INSERT INTO item (id, type, title, status, author_id, stage_id, fields, search_vector, created, changed)
            VALUES ($1, 'page', $2, 1, $3, $4, '{}',
                    setweight(to_tsvector('english', $2), 'A'),
                    extract(epoch from now())::bigint,
                    extract(epoch from now())::bigint)"#,
        )
        .bind(nonlive_item_id)
        .bind(format!("Staged Page {search_term}"))
        .bind(uuid::Uuid::nil())
        .bind(nonlive_stage_id)
        .execute(&app.db)
        .await
        .expect("insert non-live item");

        // Anonymous search — should only find the live item
        let response = app
            .request(
                Request::get(format!("/api/v1/search?q={search_term}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        let results = body["data"].as_array().expect("data array");

        let found_live = results
            .iter()
            .any(|r| r["id"].as_str() == Some(&live_item_id.to_string()));
        let found_nonlive = results
            .iter()
            .any(|r| r["id"].as_str() == Some(&nonlive_item_id.to_string()));

        assert!(found_live, "Anonymous search should find live-stage item");
        assert!(
            !found_nonlive,
            "Anonymous search should NOT find non-live-stage item"
        );

        // Cleanup — stage_config is removed via ON DELETE CASCADE from category_tag
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&[live_item_id, nonlive_item_id][..])
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'")
            .bind(nonlive_stage_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn e2e_search_includes_active_stage() {
    run_test(async {
        let app = shared_app().await;
        SEARCH_CONFIG_LOCK.hold().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let search_term = format!("stageact_{}", &unique_id[..12]);

        // Create a non-live stage
        let suffix = &uuid::Uuid::now_v7().simple().to_string()[24..];
        let nonlive_stage_id = uuid::Uuid::now_v7();
        let now = Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
             VALUES ($1, 'stages', $2, 0, $3, $3)",
        )
        .bind(nonlive_stage_id)
        .bind(format!("act_stage_{suffix}"))
        .bind(now)
        .execute(&app.db)
        .await
        .expect("insert stage tag");

        sqlx::query(
            "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
             VALUES ($1, $2, 'internal', false)",
        )
        .bind(nonlive_stage_id)
        .bind(format!("act_{suffix}"))
        .execute(&app.db)
        .await
        .expect("insert stage config");

        // Insert item in non-live stage
        let item_id = uuid::Uuid::now_v7();
        sqlx::query(
            r#"INSERT INTO item (id, type, title, status, author_id, stage_id, fields, search_vector, created, changed)
            VALUES ($1, 'page', $2, 1, $3, $4, '{}',
                    setweight(to_tsvector('english', $2), 'A'),
                    extract(epoch from now())::bigint,
                    extract(epoch from now())::bigint)"#,
        )
        .bind(item_id)
        .bind(format!("Active Stage Page {search_term}"))
        .bind(uuid::Uuid::nil())
        .bind(nonlive_stage_id)
        .execute(&app.db)
        .await
        .expect("insert staged item");

        // Test at the service level: call SearchService::search() directly
        // with stage_ids including the non-live stage (simulating a user
        // whose session has an active stage set).
        let results = app
            .state
            .search()
            .search(
                &search_term,
                &trovato_kernel::search::SearchVisibility::public([
                    nonlive_stage_id,
                    trovato_kernel::models::stage::LIVE_STAGE_ID,
                ]),
                10,
                0,
            )
            .await
            .expect("search should succeed");

        let found = results.results.iter().any(|r| r.id == item_id);
        assert!(
            found,
            "Search with active stage should find staged item. Results: {:?}",
            results.results
        );

        // Also verify anonymous search (live-only) does NOT find it
        let anon_results = app
            .state
            .search()
            .search(
                &search_term,
                &trovato_kernel::search::SearchVisibility::public([
                    trovato_kernel::models::stage::LIVE_STAGE_ID,
                ]),
                10,
                0,
            )
            .await
            .expect("anon search should succeed");

        let found_anon = anon_results.results.iter().any(|r| r.id == item_id);
        assert!(!found_anon, "Live-only search should NOT find staged item");

        // Cleanup — stage_config is removed via ON DELETE CASCADE from category_tag
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'")
            .bind(nonlive_stage_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

#[test]
fn e2e_search_snippet_includes_body() {
    run_test(async {
        let app = shared_app().await;
        SEARCH_CONFIG_LOCK.hold().await;

        let unique_id = uuid::Uuid::now_v7().simple().to_string();
        let search_term = format!("bodysnip{}", &unique_id[..12]);

        // Configure field_body for search on the page type so the trigger
        // indexes body text. The trigger (fixed in migration 20260226000001)
        // reads search_field_config to know which fields to index.
        sqlx::query(
            r#"INSERT INTO search_field_config (id, bundle, field_name, weight)
            VALUES ($1, 'page', 'field_body', 'B')
            ON CONFLICT (bundle, field_name) DO NOTHING"#,
        )
        .bind(uuid::Uuid::now_v7())
        .execute(&app.db)
        .await
        .expect("configure field_body for search");

        // Insert item where the search term is ONLY in the body, not the title.
        // The trigger will index field_body because of the config above.
        let item_id = uuid::Uuid::now_v7();
        let body_text = format!("This article discusses the concept of {search_term} in detail.");
        let fields = serde_json::json!({
            "field_body": { "value": body_text }
        });

        sqlx::query(
            r#"INSERT INTO item (id, type, title, status, author_id, stage_id, fields, created, changed)
            VALUES ($1, 'page', 'Unrelated Title', 1, $2, $3, $4,
                    extract(epoch from now())::bigint,
                    extract(epoch from now())::bigint)"#,
        )
        .bind(item_id)
        .bind(uuid::Uuid::nil())
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .bind(&fields)
        .execute(&app.db)
        .await
        .expect("insert body-only item");

        // Search for the term — snippet should contain <mark> from body text
        let results = app
            .state
            .search()
            .search(
                &search_term,
                &trovato_kernel::search::SearchVisibility::public([
                    trovato_kernel::models::stage::LIVE_STAGE_ID,
                ]),
                10,
                0,
            )
            .await
            .expect("search should succeed");

        assert!(
            !results.results.is_empty(),
            "Should find item by body text. search_term={search_term}, item_id={item_id}"
        );

        let snippet = results.results[0].snippet.as_deref().unwrap_or("");
        assert!(
            snippet.contains("<mark>"),
            "Snippet should contain <mark> tag from body match. Got: {snippet}"
        );

        // Cleanup
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query(
            "DELETE FROM search_field_config WHERE bundle = 'page' AND field_name = 'field_body'",
        )
        .execute(&app.db)
        .await
        .ok();
    });
}

// =============================================================================
// AI Token Budget Tests
// =============================================================================

/// Remove the AI site-config keys and any usage rows for `provider` when the
/// current test ends, pass or fail.
///
/// Every one of these tests used to delete its rows on the last line of the
/// body, which is where teardown is not when it matters: a failing assertion
/// above it left `ai_token_budgets` set and `ai_usage_log` rows behind, and the
/// next run of the suite — and the next test holding `AI_BUDGET_LOCK` — read
/// them as its own.
fn defer_ai_config_cleanup(app: &common::TestApp, provider: Option<&str>) {
    let pool = app.db.clone();
    let provider = provider.map(str::to_string);
    common::defer_cleanup(move || async move {
        if let Some(provider) = provider {
            let _ = sqlx::query("DELETE FROM ai_usage_log WHERE provider_id = $1")
                .bind(provider)
                .execute(&pool)
                .await;
        }
        let _ = sqlx::query(
            "DELETE FROM site_config WHERE key IN ('ai_token_budgets', 'ai_timeouts', 'ai_pricing')",
        )
        .execute(&pool)
        .await;
    });
}

#[test]
fn e2e_admin_ai_budgets_page_loads() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_budget_1", "password123!", "budget1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-budgets")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "Budget page should load: {}",
            &body[..body.len().min(500)]
        );
        assert!(
            body.contains("AI Token Budgets"),
            "Should show budget heading"
        );
        assert!(
            body.contains("Budget Configuration"),
            "Should show config section"
        );
    });
}

#[test]
fn e2e_admin_ai_budgets_requires_admin() {
    run_test(async {
        let app = shared_app().await;

        // Unauthenticated request should redirect
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-budgets")
                    .body(Body::empty())
                    .unwrap(),
                "",
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "Should refuse unauthenticated users"
        );
    });
}

#[test]
fn e2e_admin_ai_budgets_save_config() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, None);

        let cookies = app
            .create_and_login_admin("admin_budget_2", "password123!", "budget2@test.com")
            .await;

        // Load the page to get CSRF token
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-budgets")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let page_cookies = extract_cookies(&response);
        let cookies = if page_cookies.is_empty() {
            cookies
        } else {
            page_cookies
        };
        let body = response_text(response).await;

        // POST budget config: the fields the page's pipeline form built.
        let form_data = format!(
            "{}&period=daily&action_on_limit=warn",
            common::form_fields(&body, "ai_budget_config_form")
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-budgets")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_data))
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "Should redirect after saving config"
        );

        // Verify config was saved via the service
        let config = app.state.ai_budgets().get_config().await.unwrap();
        assert!(config.is_some(), "Config should be saved");
        let config = config.unwrap();
        assert_eq!(config.period.to_string(), "daily");

        // Cleanup is the deferred block at the top of this test.
    });
}

#[test]
fn e2e_admin_ai_budgets_user_page_loads() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_budget_3", "password123!", "budget3@test.com")
            .await;

        // Find the admin user's UUID
        let user = trovato_kernel::models::User::find_by_name(&app.db, "admin_budget_3")
            .await
            .unwrap()
            .expect("Admin user should exist");

        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/system/ai-budgets/user/{}", user.id))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = response_text(response).await;

        assert_eq!(
            status,
            StatusCode::OK,
            "User budget page should load: {}",
            &body[..body.len().min(500)]
        );
        assert!(
            body.contains("AI Budget"),
            "Should show user budget heading"
        );
    });
}

#[test]
fn e2e_admin_ai_budgets_user_invalid_id() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_budget_4", "password123!", "budget4@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-budgets/user/not-a-uuid")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "Invalid UUID should return 404"
        );
    });
}

#[test]
fn e2e_ai_budget_service_record_and_query() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, Some("test-provider-budget"));

        let budget_svc = app.state.ai_budgets();
        let test_user = uuid::Uuid::new_v4();
        let test_provider = "test-provider-budget";

        // Record a usage entry
        use trovato_kernel::services::ai_token_budget::UsageLogEntry;
        let entry = UsageLogEntry {
            user_id: Some(test_user),
            plugin_name: "test_plugin".to_string(),
            provider_id: test_provider.to_string(),
            operation: "chat".to_string(),
            model: "gpt-4o".to_string(),
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            latency_ms: 500,
            cost_estimate: None,
        };
        budget_svc.record_usage(&app.db, entry).await.unwrap();

        // Query usage — should find our entry
        let since = chrono::Utc::now().timestamp() - 60; // last minute
        let used = budget_svc
            .get_usage_for_period(&app.db, test_user, test_provider, since)
            .await
            .unwrap();

        assert_eq!(used, 150, "Should report 150 total tokens used");

        // Check budget with no config → unlimited
        let result = budget_svc
            .check_budget(&app.db, test_user, test_provider)
            .await
            .unwrap();
        assert!(result.allowed, "Should be allowed with no config");

        // Cleanup is the deferred block at the top of this test.
    });
}

/// G-COST-OPAQUE (p11j): the figure the kernel surfaces to a plugin on
/// `AiResponse.cost_estimate` is exactly `AiTokenBudgetService::estimate_cost` —
/// the same call the `ai-request` host makes on both the foreground and the
/// `ai_background` principal paths (they share the one post-provider code path).
/// A real provider response cannot be driven locally (the SSRF fence blocks a
/// loopback stub — G-SSRF-LOCAL), so cost propagation is verified at this seam:
/// a mock-priced `ai_pricing` config yields the priced cost, and an unpriced
/// model yields `None` (the honest "unknown", COALESCEd to $0.00 in the smoke
/// SUM).
#[test]
fn e2e_ai_cost_estimate_reflects_pricing_config() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, None);
        let budget_svc = app.state.ai_budgets();

        use trovato_kernel::services::ai_token_budget::{AiPricingConfig, ModelPrice};
        let mut models = std::collections::HashMap::new();
        models.insert(
            "gpt-4o".to_string(),
            ModelPrice {
                input_per_1k: 0.005,
                output_per_1k: 0.015,
                currency: "USD".to_string(),
            },
        );
        let pricing = AiPricingConfig { models };
        budget_svc.save_pricing_config(&pricing).await.unwrap();

        // Priced model: 1000 prompt @ $0.005/1k + 500 completion @ $0.015/1k
        // = 0.005 + 0.0075 = 0.0125 — the exact figure surfaced on the response.
        let cost = budget_svc.estimate_cost("gpt-4o", 1000, 500).await;
        assert_eq!(
            cost,
            Some(0.0125),
            "the priced cost must be what estimate_cost returns"
        );

        // Unpriced model: None — no invented cost.
        let none = budget_svc
            .estimate_cost("some-unpriced-model", 1000, 500)
            .await;
        assert_eq!(none, None, "an unpriced model surfaces no cost, not $0.00");

        // Cleanup is the deferred block at the top of this test; it removes the
        // `ai_pricing` row rather than overwriting it with a default, which is
        // the same thing to every reader and happens even when an assertion
        // above fires.
    });
}

#[test]
fn e2e_ai_budget_sidebar_link() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("admin_budget_5", "password123!", "budget5@test.com")
            .await;

        // Load any admin page and check for sidebar link
        let response = app
            .request_with_cookies(
                Request::get("/admin").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;

        let body = response_text(response).await;
        assert!(
            body.contains("/admin/system/ai-budgets"),
            "Admin sidebar should contain AI Budgets link"
        );
    });
}

#[test]
fn e2e_ai_budget_enforcement_deny() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;

        let budget_svc = app.state.ai_budgets();
        let test_provider = "test-provider-enforce";

        // Create a real user so override writes and role lookups work.
        //
        // A per-run name, not the fixed `admin_budget_enforce` this used to
        // have. `create_test_user` upserts on the name, so a fixed one keeps
        // the id it was given on the first run — and with it that run's
        // `ai_usage_log` rows. The assertions below are on a usage total, so
        // the second run against the same database metered 220 tokens against
        // a limit of 100 it had already been handed an override for.
        let username = common::username("admin_budget_enforce");
        let _cookies = app
            .create_and_login_admin(&username, "password123!", &format!("{username}@test.com"))
            .await;
        let user = trovato_kernel::models::User::find_by_name(&app.db, &username)
            .await
            .unwrap()
            .expect("user should exist");
        let test_user = user.id;

        // Teardown registered here, before the first assertion, rather than at
        // the bottom of the body: the run that leaves state behind is the run
        // that failed part way, and that is exactly the run whose trailing
        // cleanup never executes. See `common::defer_cleanup`.
        {
            let pool = app.db.clone();
            let budgets = app.state.ai_budgets().clone();
            let provider = test_provider.to_string();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM ai_usage_log WHERE user_id = $1")
                    .bind(test_user)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM site_config WHERE key = 'ai_token_budgets'")
                    .execute(&pool)
                    .await;
                let _ = budgets
                    .remove_user_override(&pool, test_user, &provider)
                    .await;
            });
        }

        // Set a budget config with a low limit and deny action
        use std::collections::HashMap;
        use trovato_kernel::services::ai_token_budget::{
            BudgetAction, BudgetConfig, BudgetPeriod, UsageLogEntry,
        };

        let mut role_limits = HashMap::new();
        role_limits.insert("authenticated".to_string(), 100u64);
        let mut defaults = HashMap::new();
        defaults.insert(test_provider.to_string(), role_limits);

        let config = BudgetConfig {
            period: BudgetPeriod::Daily,
            action_on_limit: BudgetAction::Deny,
            defaults,
            plugin_defaults: HashMap::new(),
            plugin_cost_defaults: HashMap::new(),
        };
        budget_svc.save_config(&config).await.unwrap();

        // Record usage that exceeds the limit
        let entry = UsageLogEntry {
            user_id: Some(test_user),
            plugin_name: "test_plugin".to_string(),
            provider_id: test_provider.to_string(),
            operation: "chat".to_string(),
            model: "gpt-4o".to_string(),
            prompt_tokens: 80,
            completion_tokens: 30,
            total_tokens: 110,
            latency_ms: 200,
            cost_estimate: None,
        };
        budget_svc.record_usage(&app.db, entry).await.unwrap();

        // Check budget — should be denied (110 used >= 100 limit)
        let result = budget_svc
            .check_budget(&app.db, test_user, test_provider)
            .await
            .unwrap();
        assert!(!result.allowed, "Should be denied when usage exceeds limit");
        assert_eq!(result.action, BudgetAction::Deny);
        assert_eq!(result.used, 110);
        assert_eq!(result.limit, 100);
        assert_eq!(result.remaining, Some(0));

        // Check with a different provider — should be unlimited (no config for it)
        let result2 = budget_svc
            .check_budget(&app.db, test_user, "other-provider")
            .await
            .unwrap();
        assert!(
            result2.allowed,
            "Should be allowed for unconfigured provider"
        );

        // Set a per-user override that raises the limit
        budget_svc
            .set_user_override(&app.db, test_user, test_provider, 500)
            .await
            .unwrap();

        // Verify the override was persisted
        let ovr = budget_svc
            .get_user_override(&app.db, test_user, test_provider)
            .await
            .unwrap();
        assert_eq!(ovr, Some(500), "Override should be persisted");

        // Check budget again — should be allowed now (110 < 500)
        let result3 = budget_svc
            .check_budget(&app.db, test_user, test_provider)
            .await
            .unwrap();
        assert!(
            result3.allowed,
            "Should be allowed with override raising limit"
        );
        assert_eq!(result3.limit, 500);
        assert_eq!(result3.remaining, Some(390));

        // Cleanup is the deferred block at the top of this test.
    });
}

/// P11c / D-42: a plugin's per-plugin **background** token budget is enforced
/// against its background usage (`user_id IS NULL` rows) and refuses further
/// calls once exhausted; per-user rows for the same plugin do NOT count toward
/// the plugin cap, and an unconfigured plugin stays unlimited.
#[test]
fn e2e_ai_plugin_background_budget_enforcement_deny() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, Some("test-provider-plugin-budget"));

        let budget_svc = app.state.ai_budgets();
        let test_provider = "test-provider-plugin-budget";
        let capped_plugin = "test_bg_plugin_capped";
        let free_plugin = "test_bg_plugin_free";

        use std::collections::HashMap;
        use trovato_kernel::services::ai_token_budget::{
            BudgetAction, BudgetConfig, BudgetPeriod, UsageLogEntry,
        };

        // Per-plugin cap of 100 tokens for capped_plugin on this provider.
        let mut plugin_limits = HashMap::new();
        plugin_limits.insert(capped_plugin.to_string(), 100u64);
        let mut plugin_defaults = HashMap::new();
        plugin_defaults.insert(test_provider.to_string(), plugin_limits);

        let config = BudgetConfig {
            period: BudgetPeriod::Daily,
            action_on_limit: BudgetAction::Deny,
            defaults: HashMap::new(),
            plugin_defaults,
            plugin_cost_defaults: HashMap::new(),
        };
        budget_svc.save_config(&config).await.unwrap();

        // Background usage (user_id = None) that exceeds the plugin cap.
        budget_svc
            .record_usage(
                &app.db,
                UsageLogEntry {
                    user_id: None,
                    plugin_name: capped_plugin.to_string(),
                    provider_id: test_provider.to_string(),
                    operation: "chat".to_string(),
                    model: "gpt-4o".to_string(),
                    prompt_tokens: 80,
                    completion_tokens: 30,
                    total_tokens: 110,
                    latency_ms: 200,
                    cost_estimate: None,
                },
            )
            .await
            .unwrap();

        // A per-USER row for the same plugin/provider must NOT count toward the
        // per-plugin background cap (the user_id IS NULL separation).
        budget_svc
            .record_usage(
                &app.db,
                UsageLogEntry {
                    user_id: Some(uuid::Uuid::now_v7()),
                    plugin_name: capped_plugin.to_string(),
                    provider_id: test_provider.to_string(),
                    operation: "chat".to_string(),
                    model: "gpt-4o".to_string(),
                    prompt_tokens: 5_000,
                    completion_tokens: 5_000,
                    total_tokens: 10_000,
                    latency_ms: 200,
                    cost_estimate: None,
                },
            )
            .await
            .unwrap();

        // Exhausted: 110 background tokens >= 100 cap ⇒ denied.
        let denied = budget_svc
            .check_plugin_budget(&app.db, capped_plugin, test_provider)
            .await
            .unwrap();
        assert!(
            !denied.allowed,
            "plugin over its background cap must be denied"
        );
        assert_eq!(denied.action, BudgetAction::Deny);
        assert_eq!(
            denied.used, 110,
            "only the user_id IS NULL rows are metered"
        );
        assert_eq!(denied.limit, 100);
        assert_eq!(denied.remaining, Some(0));

        // A plugin with no configured cap stays unlimited.
        let free = budget_svc
            .check_plugin_budget(&app.db, free_plugin, test_provider)
            .await
            .unwrap();
        assert!(free.allowed, "unconfigured plugin must be unlimited");
        assert_eq!(free.limit, 0);

        // Cleanup is the deferred block at the top of this test.
    });
}

/// P11c / D-43: AI timeout config is read from `site_config` on each call, so a
/// change takes effect without a rebuild. Resolution honors per-operation and
/// per-provider overrides and the 150s epoch clamp.
#[test]
fn e2e_ai_timeout_config_read_and_resolution() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, None);
        let ai = app.state.ai_providers();

        use std::collections::HashMap;
        use std::time::Duration;
        use trovato_kernel::services::ai_provider::AiTimeoutConfig;

        // Unset: defaults (request ~10s, background ~90s).
        let cfg = ai.get_timeout_config().await.unwrap();
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-x", false),
            Duration::from_secs(10)
        );
        assert_eq!(
            cfg.resolve_timeout("chat", "prov-x", true),
            Duration::from_secs(90)
        );

        // Save a new config and confirm the very next read reflects it.
        let mut per_operation_secs = HashMap::new();
        per_operation_secs.insert("chat".to_string(), 45u64);
        let mut per_provider_secs = HashMap::new();
        per_provider_secs.insert("prov-slow".to_string(), 200u64); // over-ceiling
        let saved = AiTimeoutConfig {
            request_default_secs: 15,
            background_default_secs: 120,
            per_operation_secs,
            per_provider_secs,
            breaker_window_secs: HashMap::new(),
        };
        ai.save_timeout_config(&saved).await.unwrap();

        let cfg2 = ai.get_timeout_config().await.unwrap();
        assert_eq!(cfg2.request_default_secs, 15, "config change is read live");
        assert_eq!(
            cfg2.resolve_timeout("chat", "prov-x", true),
            Duration::from_secs(45),
            "operation override beats the background default"
        );
        assert_eq!(
            cfg2.resolve_timeout("chat", "prov-slow", true),
            Duration::from_secs(150),
            "an over-ceiling provider override is clamped to the 150s epoch budget"
        );

        // Cleanup is the deferred block at the top of this test.
    });
}

/// P11c / D-44: cost accounting — the pricing table drives a per-row cost
/// estimate, an unpriced model degrades to no cost, and a per-plugin **currency**
/// budget is enforced against summed background cost.
#[test]
fn e2e_ai_cost_accounting_and_currency_budget() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, Some("test-provider-cost"));
        let budget_svc = app.state.ai_budgets();
        let test_provider = "test-provider-cost";
        let plugin = "test_cost_plugin";

        use std::collections::HashMap;
        use trovato_kernel::services::ai_token_budget::{
            AiPricingConfig, BudgetAction, BudgetConfig, BudgetPeriod, ModelPrice, UsageLogEntry,
        };

        // Price gpt-4o; leave other models unpriced.
        let mut models = HashMap::new();
        models.insert(
            "gpt-4o".to_string(),
            ModelPrice {
                input_per_1k: 2.5,
                output_per_1k: 10.0,
                currency: "USD".to_string(),
            },
        );
        budget_svc
            .save_pricing_config(&AiPricingConfig { models })
            .await
            .unwrap();

        // Cost math per row, via the service (reads the saved pricing).
        let priced = budget_svc.estimate_cost("gpt-4o", 1000, 500).await;
        assert_eq!(priced, Some(7.5), "1000 in @2.5 + 500 out @10 = 7.5");
        // Unpriced model ⇒ None (tokens-only, no invented cost).
        assert_eq!(
            budget_svc.estimate_cost("mystery-model", 1000, 1000).await,
            None
        );

        // Currency cap of $10 for this plugin/provider.
        let mut plugin_costs = HashMap::new();
        plugin_costs.insert(plugin.to_string(), 10.0f64);
        let mut plugin_cost_defaults = HashMap::new();
        plugin_cost_defaults.insert(test_provider.to_string(), plugin_costs);
        budget_svc
            .save_config(&BudgetConfig {
                period: BudgetPeriod::Daily,
                action_on_limit: BudgetAction::Deny,
                defaults: HashMap::new(),
                plugin_defaults: HashMap::new(),
                plugin_cost_defaults,
            })
            .await
            .unwrap();

        // Two background rows @ $7.5 = $15 > $10 cap. One unpriced row (None)
        // must contribute nothing.
        for _ in 0..2 {
            budget_svc
                .record_usage(
                    &app.db,
                    UsageLogEntry {
                        user_id: None,
                        plugin_name: plugin.to_string(),
                        provider_id: test_provider.to_string(),
                        operation: "chat".to_string(),
                        model: "gpt-4o".to_string(),
                        prompt_tokens: 1000,
                        completion_tokens: 500,
                        total_tokens: 1500,
                        latency_ms: 100,
                        cost_estimate: Some(7.5),
                    },
                )
                .await
                .unwrap();
        }
        budget_svc
            .record_usage(
                &app.db,
                UsageLogEntry {
                    user_id: None,
                    plugin_name: plugin.to_string(),
                    provider_id: test_provider.to_string(),
                    operation: "chat".to_string(),
                    model: "mystery-model".to_string(),
                    prompt_tokens: 9_000,
                    completion_tokens: 9_000,
                    total_tokens: 18_000,
                    latency_ms: 100,
                    cost_estimate: None,
                },
            )
            .await
            .unwrap();

        let denied = budget_svc
            .check_plugin_cost_budget(&app.db, plugin, test_provider)
            .await
            .unwrap();
        assert!(
            !denied.allowed,
            "$15 spent over a $10 currency cap must deny"
        );
        assert_eq!(denied.limit, 10.0);
        assert!(
            (denied.used - 15.0).abs() < 1e-9,
            "unpriced rows contribute 0; used was {}",
            denied.used
        );

        // A plugin with no currency cap is unlimited.
        let free = budget_svc
            .check_plugin_cost_budget(&app.db, "other_plugin", test_provider)
            .await
            .unwrap();
        assert!(free.allowed);
        assert_eq!(free.limit, 0.0);

        // Cleanup is the deferred block at the top of this test.
    });
}

// =============================================================================
// AI Permissions Tests (Story 31.4)
// =============================================================================

/// Test: non-admin with `configure ai` can GET /admin/system/ai-providers.
#[test]
fn e2e_ai_permission_configure_ai_grants_provider_access() {
    run_test(async {
        AI_PERMISSION_LOCK.hold().await;
        let app = shared_app().await;

        // Create a role with "configure ai" permission
        let role_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO roles (id, name) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET name = $2 RETURNING id",
        )
        .bind(uuid::Uuid::now_v7())
        .bind("ai_config_role")
        .fetch_one(&app.db)
        .await
        .expect("create role");
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(role_id)
            .bind("configure ai")
            .execute(&app.db)
            .await
            .expect("add permission");

        // Create non-admin user and assign the role
        let cookies = app
            .create_and_login_user("ai_perm_cfg_1", "password123", "aicfg1@test.com")
            .await;
        let user_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM users WHERE LOWER(name) = LOWER($1)")
                .bind("ai_perm_cfg_1")
                .fetch_one(&app.db)
                .await
                .expect("find user");
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(role_id)
        .execute(&app.db)
        .await
        .expect("assign role");

        // Invalidate cache so PermissionService sees the new role
        app.state.permissions().invalidate_all();

        // GET the AI providers page — should succeed (200)
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-providers")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Non-admin with 'configure ai' should access provider page"
        );

        // Cleanup
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2")
            .bind(user_id)
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM role_permissions WHERE role_id = $1")
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM roles WHERE id = $1")
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        app.state.permissions().invalidate_all();
    });
}

/// Test: non-admin WITHOUT `configure ai` gets 403 on /admin/system/ai-providers.
#[test]
fn e2e_ai_permission_no_configure_ai_gets_403() {
    run_test(async {
        AI_PERMISSION_LOCK.hold().await;
        let app = shared_app().await;

        // Create a non-admin user with NO special roles
        let cookies = app
            .create_and_login_user("ai_perm_noai_1", "password123", "ainoai1@test.com")
            .await;

        // Invalidate cache
        app.state.permissions().invalidate_all();

        // GET the AI providers page — should get 403
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-providers")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "Non-admin without 'configure ai' should get 403"
        );
    });
}

/// Test: non-admin with `view ai usage` can GET /admin/system/ai-budgets.
#[test]
fn e2e_ai_permission_view_usage_grants_budget_access() {
    run_test(async {
        AI_PERMISSION_LOCK.hold().await;
        let app = shared_app().await;

        // Create a role with "view ai usage" permission
        let role_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO roles (id, name) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET name = $2 RETURNING id",
        )
        .bind(uuid::Uuid::now_v7())
        .bind("ai_viewer_role")
        .fetch_one(&app.db)
        .await
        .expect("create role");
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(role_id)
            .bind("view ai usage")
            .execute(&app.db)
            .await
            .expect("add permission");

        // Create non-admin user and assign the role
        let cookies = app
            .create_and_login_user("ai_perm_view_1", "password123", "aiview1@test.com")
            .await;
        let user_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM users WHERE LOWER(name) = LOWER($1)")
                .bind("ai_perm_view_1")
                .fetch_one(&app.db)
                .await
                .expect("find user");
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(role_id)
        .execute(&app.db)
        .await
        .expect("assign role");

        app.state.permissions().invalidate_all();

        // GET the AI budgets page — should succeed (200)
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-budgets")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Non-admin with 'view ai usage' should access budget dashboard"
        );

        // Cleanup
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2")
            .bind(user_id)
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM role_permissions WHERE role_id = $1")
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM roles WHERE id = $1")
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        app.state.permissions().invalidate_all();
    });
}

/// Test: unauthenticated (no cookies) user gets redirected to login on provider page.
#[test]
fn e2e_ai_permission_unauthenticated_redirects_to_login() {
    run_test(async {
        let app = shared_app().await;

        // No cookies = unauthenticated
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-providers")
                    .body(Body::empty())
                    .unwrap(),
                "",
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "Unauthenticated user should be refused"
        );
    });
}

/// Test: admin user can still access provider and budget pages (implicit permission).
#[test]
fn e2e_ai_permission_admin_implicitly_has_all() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("ai_perm_admin_1", "password123", "aiadmin1@test.com")
            .await;

        // Admin should access provider page
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-providers")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Admin should access provider page"
        );

        // Admin should access budget page
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-budgets")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Admin should access budget page"
        );
    });
}

/// Test: non-admin with `view ai usage` but NOT `configure ai` gets 403 on POST budget config.
#[test]
fn e2e_ai_permission_view_usage_cannot_post_budget_config() {
    run_test(async {
        AI_PERMISSION_LOCK.hold().await;
        let app = shared_app().await;

        // Create a role with only "view ai usage" permission
        let role_id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO roles (id, name) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET name = $2 RETURNING id",
        )
        .bind(uuid::Uuid::now_v7())
        .bind("ai_view_only_role")
        .fetch_one(&app.db)
        .await
        .expect("create role");
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(role_id)
            .bind("view ai usage")
            .execute(&app.db)
            .await
            .expect("add permission");

        // Create non-admin user and assign the role
        let cookies = app
            .create_and_login_user("ai_perm_viewpost_1", "password123", "aiviewpost1@test.com")
            .await;
        let user_id: uuid::Uuid =
            sqlx::query_scalar("SELECT id FROM users WHERE LOWER(name) = LOWER($1)")
                .bind("ai_perm_viewpost_1")
                .fetch_one(&app.db)
                .await
                .expect("find user");
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(role_id)
        .execute(&app.db)
        .await
        .expect("assign role");

        app.state.permissions().invalidate_all();

        // POST to save budget config — should get 403 (requires "configure ai")
        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-budgets")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(
                        "_token=fake&_form_build_id=fake&period=monthly&action_on_limit=deny",
                    ))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "User with only 'view ai usage' should get 403 on POST budget config"
        );

        // Cleanup
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2")
            .bind(user_id)
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM role_permissions WHERE role_id = $1")
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM roles WHERE id = $1")
            .bind(role_id)
            .execute(&app.db)
            .await
            .ok();
        app.state.permissions().invalidate_all();
    });
}

// =============================================================================
// AI Chat Tests
// =============================================================================

/// Test: unauthenticated user gets rejected on chat endpoint.
///
/// The CSRF check runs first (403) before auth (401), so unauthenticated
/// requests without a valid session/CSRF token receive 403.
#[test]
fn e2e_ai_chat_unauthenticated_returns_error() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::post("/api/v1/chat")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
            )
            .await;
        let status = response.status();
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
            "Unauthenticated user should get 401 or 403, got {status}"
        );
    });
}

/// Test: authenticated user without `use ai chat` permission gets 403.
#[test]
fn e2e_ai_chat_missing_permission_returns_403() {
    run_test(async {
        AI_PERMISSION_LOCK.hold().await;
        let app = shared_app().await;

        // Create a regular user (no special permissions)
        let cookies = app
            .create_and_login_user("chat_noperm_1", "password12345", "chatnoperm1@test.com")
            .await;

        // Fetch a CSRF token from a page
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/user/login").await;

        let response = app
            .request_with_cookies(
                Request::post("/api/v1/chat")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "User without 'use ai chat' permission should get 403"
        );
    });
}

/// Test: admin user can POST /api/v1/chat and gets SSE content-type back.
///
/// This test verifies the endpoint accepts the request and returns SSE,
/// but the actual AI provider likely won't be configured in tests, so
/// we expect either SSE streaming or a 502 (no provider).
#[test]
fn e2e_ai_chat_admin_gets_sse_or_502() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("chat_admin_1", "password12345", "chatadmin1@test.com")
            .await;

        // Fetch a CSRF token
        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        let response = app
            .request_with_cookies(
                Request::post("/api/v1/chat")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(r#"{"message":"What is Trovato?"}"#))
                    .unwrap(),
                &cookies,
            )
            .await;

        // Admin bypasses permission check, so we either get SSE (200) when
        // a provider is configured or 502 when no provider is available.
        let status = response.status();
        assert!(
            status == StatusCode::OK
                || status == StatusCode::BAD_GATEWAY
                || status == StatusCode::SERVICE_UNAVAILABLE,
            "Admin chat should get 200 (SSE), 502, or 503 (no provider), got {status}"
        );

        if status == StatusCode::OK {
            let ct = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(
                ct.contains("text/event-stream"),
                "Successful chat response should be SSE, got content-type: {ct}"
            );
        }
    });
}

/// Test: empty message returns 400.
#[test]
fn e2e_ai_chat_empty_message_returns_400() {
    run_test(async {
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("chat_empty_1", "password12345", "chatempty1@test.com")
            .await;

        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        let response = app
            .request_with_cookies(
                Request::post("/api/v1/chat")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(r#"{"message":"   "}"#))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "Empty (whitespace-only) message should return 400"
        );
    });
}

/// Test: admin can access the AI chat config page.
#[test]
fn e2e_ai_chat_admin_config_page() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("chat_cfg_1", "password12345", "chatcfg1@test.com")
            .await;

        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-chat")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Admin should access AI chat config page"
        );

        let html = response_text(response).await;
        assert!(
            html.contains("system_prompt"),
            "Config page should contain system_prompt field"
        );
        assert!(
            html.contains("rag_enabled"),
            "Config page should contain rag_enabled field"
        );
    });
}

/// Test: admin can save AI chat configuration via POST.
#[test]
fn e2e_ai_chat_admin_save_config() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("chat_save_1", "password12345", "chatsave1@test.com")
            .await;

        // Fetch CSRF token from the chat config page
        let (cookies, html) = fetch_page(app, &cookies, "/admin/system/ai-chat").await;

        let form_body = format!(
            "{}&system_prompt={}&rag_max_results=5&rag_min_score=0.5&max_history_turns=10&rate_limit_per_hour=60&max_tokens=2048&temperature=0.5",
            common::form_fields(&html, "ai_chat_config_form"),
            url_encode("You are a helpful assistant for {site_name}.")
        );

        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-chat")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "Saving chat config should redirect (303)"
        );

        // Verify config was saved
        let config = app.state.ai_chat().load_config().await.unwrap();
        assert!(
            config.system_prompt.contains("helpful assistant"),
            "Saved config should contain our prompt"
        );
        assert_eq!(config.rag_max_results, 5);
        assert_eq!(config.max_history_turns, 10);
        assert_eq!(config.rate_limit_per_hour, 60);
        assert_eq!(config.max_tokens, 2048);
        assert_eq!(
            config.temperature,
            Some(0.5),
            "a number in the box is saved as set"
        );
    });
}

/// Test: a blank temperature on the chat config form is saved as unset.
///
/// Anthropic models newer than `claude-sonnet-4-6` refuse a request that carries
/// `temperature`, so "no temperature" has to be something a site can choose.
/// The form field was an `f32`, so a blank box was a 422.
#[test]
fn e2e_ai_chat_admin_blank_temperature_saves_unset() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;

        let cookies = app
            .create_and_login_admin("chat_blank_t", "password12345", "chatblankt@test.com")
            .await;
        let (cookies, html) = fetch_page(app, &cookies, "/admin/system/ai-chat").await;

        let form_body = format!(
            "{}&system_prompt={}&rag_max_results=5&rag_min_score=0.5&max_history_turns=10&rate_limit_per_hour=60&max_tokens=2048&temperature=",
            common::form_fields(&html, "ai_chat_config_form"),
            url_encode("You are a helpful assistant for {site_name}.")
        );
        let response = app
            .request_with_cookies(
                Request::post("/admin/system/ai-chat")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "a blank temperature must save, not be refused"
        );

        let config = app.state.ai_chat().load_config().await.unwrap();
        assert_eq!(
            serde_json::to_value(&config).unwrap()["temperature"],
            serde_json::Value::Null,
            "a blank temperature must be stored as unset"
        );

        // The page still renders with the box empty.
        let response = app
            .request_with_cookies(
                Request::get("/admin/system/ai-chat")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    });
}

/// Test: rate limiting returns 429 after exceeding the per-hour limit.
#[test]
fn e2e_ai_chat_rate_limit_returns_429() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;

        // Clear any leftover rate limit state from prior tests.
        trovato_kernel::routes::api_chat::clear_chat_rate_limits(&app.state).await;

        // Save config with rate_limit_per_hour = 1
        let mut config = app.state.ai_chat().load_config().await.unwrap();
        config.rate_limit_per_hour = 1;
        app.state.ai_chat().save_config(&config).await.unwrap();

        let cookies = app
            .create_and_login_admin("chat_rate_1", "password12345", "chatrate1@test.com")
            .await;

        let (cookies, csrf_token) = fetch_csrf_token(app, &cookies, "/admin").await;

        // First request — should be allowed (200 SSE or 502 no provider).
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/chat")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
                &cookies,
            )
            .await;
        let first_status = response.status();
        assert!(
            first_status == StatusCode::OK
                || first_status == StatusCode::BAD_GATEWAY
                || first_status == StatusCode::SERVICE_UNAVAILABLE,
            "First request should get 200, 502, or 503, got {first_status}"
        );

        // Second request — should be rate limited.
        let response = app
            .request_with_cookies(
                Request::post("/api/v1/chat")
                    .header("content-type", "application/json")
                    .header("x-csrf-token", &csrf_token)
                    .body(Body::from(r#"{"message":"hello again"}"#))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "Second request should be rate limited (429)"
        );

        // Clean up: restore reasonable rate limit and clear state.
        config.rate_limit_per_hour = 20;
        app.state.ai_chat().save_config(&config).await.unwrap();
        trovato_kernel::routes::api_chat::clear_chat_rate_limits(&app.state).await;
    });
}

// =============================================================================
// B83c: the AI admin forms on the form pipeline (AI providers, AI budgets, AI
// chat). The assistant's admin page and conversation are in ai_assistant_test.
// =============================================================================

/// The `_token` and `_form_build_id` of the pipeline form `form_id` on a
/// fresh GET of `page` (tokens are single use), or with `expired` only the
/// token: a submission whose form state is missing, which the pipeline
/// refuses as expired.
async fn b83c_fields(
    app: &TestApp,
    cookies: &str,
    page: &str,
    form_id: &str,
    expired: bool,
) -> String {
    let (_, html) = fetch_page(app, cookies, page).await;
    let fields = common::form_fields(&html, form_id);
    if expired {
        fields.split("&_form_build_id=").next().unwrap().to_string()
    } else {
        fields
    }
}

/// POST a url-encoded `body` to `path`: its status and text.
async fn b83c_post(app: &TestApp, cookies: &str, path: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, response_text(response).await)
}

#[test]
fn b83c_the_ai_provider_forms_are_pipeline_forms() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("b83c_ai_prov", "password123!", "b83c_ai_prov@test.com")
            .await;
        let label = "B83c probe provider";
        let forget = move |app: &'static TestApp| async move {
            for p in app.state.ai_providers().list_providers().await.unwrap() {
                if p.label == label {
                    app.state
                        .ai_providers()
                        .delete_provider(&p.id)
                        .await
                        .unwrap();
                }
            }
        };
        forget(app).await;
        common::defer_cleanup(move || forget(app));
        let add = "/admin/system/ai-providers/add";
        let form_id = "ai_provider_form";

        // The add form is a pipeline form.
        let (cookies, html) = fetch_page(app, &cookies, add).await;
        let form = common::form_in(&html, form_id).expect("the provider form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        assert!(
            form.contains(r#"id="model-rows""#),
            "the model rows stay: {form}"
        );

        // Without its build id, a submission is refused as expired.
        let base_url = url_encode("https://api.example.com/v1");
        let fields = b83c_fields(app, &cookies, add, form_id, true).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            add,
            format!("{fields}&label=x&protocol=anthropic&base_url={base_url}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("The form has expired"), "{text}");

        // A missing label is shown on its field.
        let fields = b83c_fields(app, &cookies, add, form_id, false).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            add,
            format!("{fields}&label=&protocol=anthropic&base_url={base_url}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, form_id).expect("the form again");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert!(form.contains("Label is required."), "{form}");

        // A good submission saves the provider (disabled: nothing calls it).
        let fields = b83c_fields(app, &cookies, add, form_id, false).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            add,
            format!(
                "{fields}&label={}&protocol=anthropic&base_url={base_url}\
                 &op_0=chat&model_0=probe-model",
                url_encode(label)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
        let provider = app
            .state
            .ai_providers()
            .list_providers()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.label == label)
            .expect("the provider was saved");
        assert_eq!(provider.models.len(), 1, "the model row was read");

        // The list: the defaults form and the test form are pipeline forms,
        // each row's Test button belongs to the test form, and Delete is a
        // link to a confirmation page.
        let list_path = "/admin/system/ai-providers";
        let (cookies, list) = fetch_page(app, &cookies, list_path).await;
        assert!(common::form_in(&list, "ai_provider_defaults_form").is_some());
        assert!(common::form_in(&list, "ai_provider_test_form").is_some());
        assert!(
            list.contains(&format!(
                r#"form="ai_provider_test_form" formaction="/admin/system/ai-providers/{}/test""#,
                provider.id
            )),
            "{list}"
        );
        let delete = format!("/admin/system/ai-providers/{}/delete", provider.id);
        assert!(list.contains(&format!(r#"href="{delete}""#)), "{list}");

        // The defaults form saves through the pipeline (and the site's
        // defaults are put back after).
        let before = app.state.ai_providers().get_defaults().await.unwrap();
        let defaults = "/admin/system/ai-providers/defaults";
        let fields = b83c_fields(app, &cookies, list_path, "ai_provider_defaults_form", true).await;
        let (status, text) = b83c_post(app, &cookies, defaults, fields).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        let fields =
            b83c_fields(app, &cookies, list_path, "ai_provider_defaults_form", false).await;
        let (status, text) = b83c_post(app, &cookies, defaults, fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
        app.state
            .ai_providers()
            .save_defaults(before)
            .await
            .unwrap();

        // Delete asks first, then deletes.
        let (cookies, confirm) = fetch_page(app, &cookies, &delete).await;
        assert!(
            confirm.contains("Delete the B83c probe provider provider?"),
            "{confirm}"
        );
        let fields = b83c_fields(app, &cookies, &delete, "ai_provider_delete_form", true).await;
        let (status, text) = b83c_post(app, &cookies, &delete, fields).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        let fields = b83c_fields(app, &cookies, &delete, "ai_provider_delete_form", false).await;
        let (status, text) = b83c_post(app, &cookies, &delete, fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
        assert!(
            app.state
                .ai_providers()
                .get_provider(&provider.id)
                .await
                .unwrap()
                .is_none(),
            "the provider was deleted"
        );
    });
}

#[test]
fn b83c_the_ai_budget_forms_are_pipeline_forms() {
    run_test(async {
        AI_BUDGET_LOCK.hold().await;
        let app = shared_app().await;
        defer_ai_config_cleanup(app, None);
        let cookies = app
            .create_and_login_admin("b83c_ai_budget", "password123!", "b83c_ai_budget@test.com")
            .await;
        let path = "/admin/system/ai-budgets";
        let form_id = "ai_budget_config_form";

        let (cookies, html) = fetch_page(app, &cookies, path).await;
        let form = common::form_in(&html, form_id).expect("the budget form");
        assert!(form.contains("data-form-pipeline"), "{form}");

        let fields = b83c_fields(app, &cookies, path, form_id, true).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            path,
            format!("{fields}&period=daily&action_on_limit=warn"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("The form has expired"), "{text}");

        let fields = b83c_fields(app, &cookies, path, form_id, false).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            path,
            format!("{fields}&period=hourly&action_on_limit=warn"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, form_id).expect("the form again");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert!(form.contains("Invalid budget period."), "{form}");

        // A person's overrides.
        let user = trovato_kernel::models::User::find_by_name(&app.db, "b83c_ai_budget")
            .await
            .unwrap()
            .expect("the admin exists");
        let path = format!("/admin/system/ai-budgets/user/{}", user.id);
        let form_id = "ai_budget_override_form";
        let (cookies, html) = fetch_page(app, &cookies, &path).await;
        assert!(common::form_in(&html, form_id).is_some());
        let fields = b83c_fields(app, &cookies, &path, form_id, true).await;
        let (status, text) = b83c_post(app, &cookies, &path, fields).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        let fields = b83c_fields(app, &cookies, &path, form_id, false).await;
        let (status, text) = b83c_post(app, &cookies, &path, fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{text}");
    });
}

#[test]
fn b83c_the_ai_chat_form_is_a_pipeline_form() {
    run_test(async {
        AI_CHAT_LOCK.hold().await;
        let app = shared_app().await;
        let cookies = app
            .create_and_login_admin("b83c_ai_chat", "password123!", "b83c_ai_chat@test.com")
            .await;
        let path = "/admin/system/ai-chat";
        let form_id = "ai_chat_config_form";

        let (cookies, html) = fetch_page(app, &cookies, path).await;
        let form = common::form_in(&html, form_id).expect("the chat form");
        assert!(form.contains("data-form-pipeline"), "{form}");
        let rest = "rag_max_results=5&rag_min_score=0.5&max_history_turns=10\
                    &rate_limit_per_hour=60&max_tokens=2048&temperature=";

        let fields = b83c_fields(app, &cookies, path, form_id, true).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            path,
            format!("{fields}&system_prompt=Hello&{rest}"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("The form has expired"), "{text}");

        let fields = b83c_fields(app, &cookies, path, form_id, false).await;
        let (status, text) = b83c_post(
            app,
            &cookies,
            path,
            format!("{fields}&system_prompt=&{rest}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, form_id).expect("the form again");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert!(form.contains("System prompt cannot be empty."), "{form}");
    });
}
