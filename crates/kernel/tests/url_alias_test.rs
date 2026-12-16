#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for URL alias system.
//!
//! Uses the shared [`TestApp`] and [`run_test`] infrastructure to avoid
//! exhausting virtual memory and prevent cross-runtime connection staling.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateUrlAlias, UrlAlias};

#[test]
fn test_alias_create_and_lookup() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_alias_create_and_lookup");
        TURN.hold().await;
        let app = shared_app().await;

        // Create an alias
        let input = CreateUrlAlias {
            source: "/item/test-123".to_string(),
            alias: "/about-us".to_string(),
            language: None,
            stage_id: None,
        };

        let created = UrlAlias::create(&app.db, input).await.unwrap();
        assert_eq!(created.source, "/item/test-123");
        assert_eq!(created.alias, "/about-us");
        assert_eq!(created.language, "en");
        assert_eq!(created.stage_id, LIVE_STAGE_ID);

        // Look up by alias
        let found = UrlAlias::find_by_alias(&app.db, "/about-us")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.id, created.id);
        assert_eq!(found.source, "/item/test-123");

        // Look up by source
        let aliases = UrlAlias::find_by_source(&app.db, "/item/test-123")
            .await
            .unwrap();
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases[0].alias, "/about-us");

        // Cleanup
        UrlAlias::delete(&app.db, created.id).await.unwrap();
    });
}

#[test]
fn test_alias_canonical_url() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_alias_canonical_url");
        TURN.hold().await;
        let app = shared_app().await;

        // Create an alias
        let input = CreateUrlAlias {
            source: "/item/canonical-test".to_string(),
            alias: "/my-page".to_string(),
            language: None,
            stage_id: None,
        };

        let alias1 = UrlAlias::create(&app.db, input).await.unwrap();

        // Get canonical alias
        let canonical = UrlAlias::get_canonical_alias(&app.db, "/item/canonical-test")
            .await
            .unwrap();
        assert_eq!(canonical, Some("/my-page".to_string()));

        // No alias for non-existent source
        let no_alias = UrlAlias::get_canonical_alias(&app.db, "/item/non-existent")
            .await
            .unwrap();
        assert_eq!(no_alias, None);

        // Cleanup
        UrlAlias::delete(&app.db, alias1.id).await.unwrap();
    });
}

#[test]
fn test_alias_multiple_for_same_source() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_alias_multiple_for_same_source");
        TURN.hold().await;
        let app = shared_app().await;

        // Generate unique source path for this test run
        let source = format!("/item/multi-test-{}", uuid::Uuid::new_v4());

        // Create first alias
        let input1 = CreateUrlAlias {
            source: source.clone(),
            alias: format!("/old-page-{}", uuid::Uuid::new_v4()),
            language: None,
            stage_id: None,
        };
        let alias1 = UrlAlias::create(&app.db, input1.clone()).await.unwrap();

        // Small delay to ensure different created timestamp (using millis in UUIDv7)
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // Create second alias (newer)
        let input2 = CreateUrlAlias {
            source: source.clone(),
            alias: format!("/new-page-{}", uuid::Uuid::new_v4()),
            language: None,
            stage_id: None,
        };
        let alias2 = UrlAlias::create(&app.db, input2.clone()).await.unwrap();

        // Most recent alias should be canonical
        let canonical = UrlAlias::get_canonical_alias(&app.db, &source)
            .await
            .unwrap();
        assert_eq!(canonical, Some(input2.alias.clone()));

        // Both should be findable by source
        let aliases = UrlAlias::find_by_source(&app.db, &source).await.unwrap();
        assert_eq!(aliases.len(), 2);
        // Most recent should be first (ordered by created DESC, id DESC)
        assert_eq!(aliases[0].alias, input2.alias);
        assert_eq!(aliases[1].alias, input1.alias);

        // Cleanup
        UrlAlias::delete(&app.db, alias1.id).await.unwrap();
        UrlAlias::delete(&app.db, alias2.id).await.unwrap();
    });
}

#[test]
fn test_alias_update() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("url_alias_test:test_alias_update");
        TURN.hold().await;
        let app = shared_app().await;

        // Create an alias
        let input = CreateUrlAlias {
            source: "/item/update-test".to_string(),
            alias: "/original-path".to_string(),
            language: None,
            stage_id: None,
        };
        let created = UrlAlias::create(&app.db, input).await.unwrap();

        // Update the alias
        let update = trovato_kernel::models::UpdateUrlAlias {
            source: None,
            alias: Some("/updated-path".to_string()),
            language: None,
            stage_id: None,
        };
        let updated = UrlAlias::update(&app.db, created.id, update)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.alias, "/updated-path");
        assert_eq!(updated.source, "/item/update-test"); // Source unchanged

        // Old alias should not exist
        let old = UrlAlias::find_by_alias(&app.db, "/original-path")
            .await
            .unwrap();
        assert!(old.is_none());

        // New alias should work
        let found = UrlAlias::find_by_alias(&app.db, "/updated-path")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.id, created.id);

        // Cleanup
        UrlAlias::delete(&app.db, created.id).await.unwrap();
    });
}

#[test]
fn test_alias_delete_by_source() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_alias_delete_by_source");
        TURN.hold().await;
        let app = shared_app().await;

        // Create multiple aliases for the same source
        let input1 = CreateUrlAlias {
            source: "/item/delete-source-test".to_string(),
            alias: "/page-1".to_string(),
            language: None,
            stage_id: None,
        };
        UrlAlias::create(&app.db, input1).await.unwrap();

        let input2 = CreateUrlAlias {
            source: "/item/delete-source-test".to_string(),
            alias: "/page-2".to_string(),
            language: None,
            stage_id: None,
        };
        UrlAlias::create(&app.db, input2).await.unwrap();

        // Verify both exist
        let aliases = UrlAlias::find_by_source(&app.db, "/item/delete-source-test")
            .await
            .unwrap();
        assert_eq!(aliases.len(), 2);

        // Delete all aliases for this source
        let deleted = UrlAlias::delete_by_source(&app.db, "/item/delete-source-test")
            .await
            .unwrap();
        assert_eq!(deleted, 2);

        // Verify none exist
        let aliases = UrlAlias::find_by_source(&app.db, "/item/delete-source-test")
            .await
            .unwrap();
        assert!(aliases.is_empty());
    });
}

#[test]
fn test_alias_upsert() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("url_alias_test:test_alias_upsert");
        TURN.hold().await;
        let app = shared_app().await;

        // Upsert creates when no alias exists
        let alias1 = UrlAlias::upsert_for_source(
            &app.db,
            "/item/upsert-test",
            "/first-path",
            LIVE_STAGE_ID,
            "en",
        )
        .await
        .unwrap();
        assert_eq!(alias1.alias, "/first-path");

        // Upsert updates existing alias
        let alias2 = UrlAlias::upsert_for_source(
            &app.db,
            "/item/upsert-test",
            "/second-path",
            LIVE_STAGE_ID,
            "en",
        )
        .await
        .unwrap();
        assert_eq!(alias2.id, alias1.id); // Same record
        assert_eq!(alias2.alias, "/second-path");

        // Only one alias should exist
        let aliases = UrlAlias::find_by_source(&app.db, "/item/upsert-test")
            .await
            .unwrap();
        assert_eq!(aliases.len(), 1);

        // Cleanup
        UrlAlias::delete(&app.db, alias1.id).await.unwrap();
    });
}

#[test]
fn test_alias_list_and_count() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_alias_list_and_count");
        TURN.hold().await;
        let app = shared_app().await;

        // Generate unique aliases for this test run
        let alias1_path = format!("/list-page-1-{}", uuid::Uuid::new_v4());
        let alias2_path = format!("/list-page-2-{}", uuid::Uuid::new_v4());

        // Create test aliases
        let input1 = CreateUrlAlias {
            source: format!("/item/list-test-1-{}", uuid::Uuid::new_v4()),
            alias: alias1_path.clone(),
            language: None,
            stage_id: None,
        };
        let alias1 = UrlAlias::create(&app.db, input1).await.unwrap();

        let input2 = CreateUrlAlias {
            source: format!("/item/list-test-2-{}", uuid::Uuid::new_v4()),
            alias: alias2_path.clone(),
            language: None,
            stage_id: None,
        };
        let alias2 = UrlAlias::create(&app.db, input2).await.unwrap();

        // Count should be at least 2 (our aliases exist)
        let count = UrlAlias::count_all(&app.db).await.unwrap();
        assert!(count >= 2, "expected at least 2 aliases, got {count}");

        // List should include our aliases
        let all = UrlAlias::list_all(&app.db, 100, 0).await.unwrap();
        assert!(
            all.iter().any(|a| a.alias == alias1_path),
            "alias1 not found in list"
        );
        assert!(
            all.iter().any(|a| a.alias == alias2_path),
            "alias2 not found in list"
        );

        // Cleanup
        UrlAlias::delete(&app.db, alias1.id).await.unwrap();
        UrlAlias::delete(&app.db, alias2.id).await.unwrap();
    });
}

// =============================================================================
// End-to-End HTTP Tests
// =============================================================================

/// Test that the path alias middleware rewrites alias URLs to source paths.
/// We verify the rewrite by checking that requesting an alias path returns
/// the same status as requesting the source path directly.
#[test]
fn test_e2e_middleware_rewrites_alias_to_source() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_middleware_rewrites_alias_to_source");
        TURN.hold().await;
        let app = shared_app().await;

        // Create an item directly in the database to avoid content type issues
        let item_id = uuid::Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            r#"
            INSERT INTO item (id, type, title, author_id, status, promote, sticky, fields, created, changed, stage_id)
            VALUES ($1, 'page', 'Test Page for Alias', $2, 1, 0, 0, '{}', $3, $3, $4)
            "#,
        )
        .bind(item_id)
        .bind(uuid::Uuid::nil())
        .bind(now)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("failed to create test item");

        // Create an alias for this item
        let alias_path = format!("/test-alias-page-{}", uuid::Uuid::new_v4());
        let source_path = format!("/item/{item_id}");
        let alias = UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: source_path.clone(),
                alias: alias_path.clone(),
                language: None,
                stage_id: None,
            },
        )
        .await
        .unwrap();

        // Request the direct source path first to see what status it returns
        let direct_response = app
            .request(Request::get(&source_path).body(Body::empty()).unwrap())
            .await;
        let direct_status = direct_response.status();

        // Request the alias path - middleware should rewrite to source
        let alias_response = app
            .request(Request::get(&alias_path).body(Body::empty()).unwrap())
            .await;

        // Both paths should return the same status (middleware rewrote alias to source)
        assert_eq!(
            alias_response.status(),
            direct_status,
            "alias path should return same status as source path after middleware rewrite"
        );

        // Cleanup
        UrlAlias::delete(&app.db, alias.id).await.unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// Test that non-aliased paths still work (middleware passes through).
#[test]
fn test_e2e_middleware_passthrough_for_non_alias() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_middleware_passthrough_for_non_alias");
        TURN.hold().await;
        let app = shared_app().await;

        // Request a path that has no alias - should get 404 (no matching route)
        let response = app
            .request(
                Request::get("/nonexistent-page-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        // Should get 404 since no alias exists and no route matches
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "non-aliased path should return 404"
        );
    });
}

/// Test that system paths are skipped by middleware (no DB lookup).
#[test]
fn test_e2e_middleware_skips_system_paths() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_middleware_skips_system_paths");
        TURN.hold().await;
        let app = shared_app().await;

        // /health should always return 200
        let response = app
            .request(Request::get("/health").body(Body::empty()).unwrap())
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "/health should return 200"
        );
    });
}

/// Test admin alias list page requires authentication.
#[test]
fn test_e2e_admin_alias_list_requires_auth() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_admin_alias_list_requires_auth");
        TURN.hold().await;
        let app = shared_app().await;

        // Request without login: refused, `401` to a script
        let response = app
            .request(
                Request::get("/admin/structure/aliases")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "admin page is refused when not logged in"
        );
    });
}

/// Test that alias is preserved through query strings.
#[test]
fn test_e2e_middleware_preserves_query_string() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_middleware_preserves_query_string");
        TURN.hold().await;
        let app = shared_app().await;

        // Create an item directly in the database
        let item_id = uuid::Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            r#"
            INSERT INTO item (id, type, title, author_id, status, promote, sticky, fields, created, changed, stage_id)
            VALUES ($1, 'page', 'Query String Test Page', $2, 1, 0, 0, '{}', $3, $3, $4)
            "#,
        )
        .bind(item_id)
        .bind(uuid::Uuid::nil())
        .bind(now)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("failed to create test item");

        // Create an alias
        let alias_path = format!("/query-test-{}", uuid::Uuid::new_v4());
        let source_path = format!("/item/{item_id}");
        let alias = UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: source_path.clone(),
                alias: alias_path.clone(),
                language: None,
                stage_id: None,
            },
        )
        .await
        .unwrap();

        // Request source path with query string to get baseline
        let direct_response = app
            .request(
                Request::get(format!("{source_path}?foo=bar&baz=qux"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        let direct_status = direct_response.status();

        // Request alias with query string
        let alias_response = app
            .request(
                Request::get(format!("{alias_path}?foo=bar&baz=qux"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        // Both should return the same status (query string preserved through rewrite)
        assert_eq!(
            alias_response.status(),
            direct_status,
            "alias with query string should return same status as source with query string"
        );

        // Cleanup
        UrlAlias::delete(&app.db, alias.id).await.unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
    });
}

/// A language-prefixed address that is a route rather than an alias is served.
///
/// The fallback's language re-dispatch was unreachable. `negotiate_language`
/// strips the prefix off every request it handles, too late to affect route
/// matching but early enough that the fallback's own `strip_language_prefix`
/// found nothing left to strip, so its "a prefix was here, try the stripped
/// path" branch never ran. Every language-prefixed address that was not a
/// content alias 404'd: `/it/search`, `/it/user/login`, a gather page, and `/`
/// itself, which is the address a multilingual site is most often entered on.
///
/// Aliases went on working throughout, which is why this stayed invisible: they
/// take the other branch, and they were the only thing anybody tested.
#[test]
fn language_prefixed_routes_are_served_not_404() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:language_prefixed_routes_are_served_not_404");
        TURN.hold().await;
        let app = shared_app().await;

        for path in ["/it/", "/it", "/it/search", "/it/user/login"] {
            let response = app
                .request(Request::get(path).body(Body::empty()).unwrap())
                .await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{path} is a real route read in Italian, not a missing page"
            );
        }
    });
}

/// A prefixed address for something that does not exist is still a 404.
///
/// The re-dispatch forwards the stripped path; it does not invent a page. The
/// language prefix is not a way to reach content that is not there.
#[test]
fn a_language_prefix_does_not_conjure_a_missing_page() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "url_alias_test:a_language_prefix_does_not_conjure_a_missing_page",
        );
        TURN.hold().await;
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/it/nonexistent-page-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "a prefixed path with nothing behind it is still a 404"
        );
    });
}

// =============================================================================
// B83c: the alias form and its delete confirmation on the form pipeline
// =============================================================================

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// GET `uri` as `cookies`, expecting 200: the page.
async fn page(app: &common::TestApp, cookies: &str, uri: &str) -> String {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    body_text(response).await
}

/// POST a form body to `uri` as `cookies`: the status and the page.
async fn post_body(
    app: &common::TestApp,
    cookies: &str,
    uri: &str,
    body: String,
) -> (StatusCode, String) {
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
    (status, body_text(response).await)
}

/// The first `_token` on `html`.
fn token_in(html: &str) -> String {
    let marker = r#"name="_token" value=""#;
    let start = html.find(marker).expect("a token") + marker.len();
    html[start..].split('"').next().unwrap().to_string()
}

/// The alias form and the delete confirmation are pipeline forms: a post
/// without a build id is refused as expired, a validation error is shown on
/// its field, and the list's Delete is a link to the confirmation, whose
/// form deletes.
#[test]
fn the_alias_forms_go_through_the_pipeline() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:the_alias_forms_go_through_the_pipeline");
        TURN.hold().await;
        let app = shared_app().await;
        let name = common::username("b83c_alias");
        let cookies = app
            .create_and_login_admin(&name, "password123", &format!("{name}@test.local"))
            .await;
        let alias = format!("/b83c-{}", &uuid::Uuid::now_v7().simple().to_string()[20..]);
        let pool = app.db.clone();
        let cleanup = alias.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                .bind(&cleanup)
                .execute(&pool)
                .await;
        });
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM url_alias WHERE alias = $1")
                .bind(&alias)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        let add = "/admin/structure/aliases/add";
        let html = page(app, &cookies, add).await;
        assert!(common::form_in(&html, "url_alias_form").is_some(), "{html}");
        let encoded = alias.replace('/', "%2F");
        let (status, text) = post_body(
            app,
            &cookies,
            add,
            format!(
                "_token={}&source=%2Fitem%2Fb83c&alias={encoded}&language=en",
                token_in(&html)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("expired"), "{text}");
        assert_eq!(count().await, 0);

        let html = page(app, &cookies, add).await;
        let (status, text) = post_body(
            app,
            &cookies,
            add,
            format!(
                "{}&source=&alias={encoded}&language=en",
                common::form_fields(&html, "url_alias_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let form = common::form_in(&text, "url_alias_form").expect("the form again");
        assert!(form.contains("Source path is required."), "{form}");
        assert!(form.contains(r#"aria-invalid="true""#), "{form}");
        assert_eq!(count().await, 0);

        let html = page(app, &cookies, add).await;
        let (status, _) = post_body(
            app,
            &cookies,
            add,
            format!(
                "{}&source=%2Fitem%2Fb83c&alias={encoded}&language=en",
                common::form_fields(&html, "url_alias_form")
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(count().await, 1);
        let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM url_alias WHERE alias = $1")
            .bind(&alias)
            .fetch_one(&app.db)
            .await
            .unwrap();

        let delete = format!("/admin/structure/aliases/{id}/delete");
        let list = page(
            app,
            &cookies,
            &format!("/admin/structure/aliases?q={alias}"),
        )
        .await;
        assert!(
            list.replace("&#x2F;", "/")
                .contains(&format!(r#"href="{delete}""#)),
            "the list links to the confirmation"
        );
        let html = page(app, &cookies, &delete).await;
        assert!(html.contains("Are you sure you want to delete this alias?"));
        let (status, _) = post_body(
            app,
            &cookies,
            &delete,
            format!("_token={}", token_in(&html)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(count().await, 1, "not deleted");
        let html = page(app, &cookies, &delete).await;
        let (status, _) = post_body(
            app,
            &cookies,
            &delete,
            common::form_fields(&html, "url_alias_delete_form"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(count().await, 0, "deleted");
    });
}

/// `/user/login` (even behind a language prefix) and `/search` are kernel
/// paths: aliasing either away is refused at write time, nothing is written,
/// and the real `/user/login` route still answers rather than being shadowed
/// (BG4 part a, `services::reserved_path`).
#[test]
fn test_e2e_reserved_path_cannot_be_aliased() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_reserved_path_cannot_be_aliased");
        TURN.hold().await;
        let app = shared_app().await;
        let aliases = app.state.aliases();

        let error = aliases
            .create(CreateUrlAlias {
                source: "/item/some-item".to_string(),
                alias: "/it/user/login".to_string(),
                language: None,
                stage_id: None,
            })
            .await
            .expect_err("a language-prefixed /user/login must still be refused");
        assert!(error.to_string().contains("kernel path"), "{error}");
        assert!(
            UrlAlias::find_by_alias(&app.db, "/it/user/login")
                .await
                .unwrap()
                .is_none()
        );

        let error = aliases
            .create(CreateUrlAlias {
                source: "/item/some-other-item".to_string(),
                alias: "/search".to_string(),
                language: None,
                stage_id: None,
            })
            .await
            .expect_err("/search is a kernel path");
        assert!(error.to_string().contains("kernel path"), "{error}");
        assert!(
            UrlAlias::find_by_alias(&app.db, "/search")
                .await
                .unwrap()
                .is_none()
        );

        let response = app
            .request(Request::get("/user/login").body(Body::empty()).unwrap())
            .await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the real login page should still answer"
        );
    });
}

/// A first segment that is not a language of the site is not stripped:
/// `/tv/search/...` is an ordinary path on a site with no `tv` language, and
/// a single-site install can still alias it, as it always could.
#[test]
fn test_e2e_a_non_language_prefix_is_not_stripped() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("url_alias_test:test_e2e_a_non_language_prefix_is_not_stripped");
        TURN.hold().await;
        let app = shared_app().await;
        let alias = format!("/tv/search/{}", uuid::Uuid::now_v7().simple());
        let made = app
            .state
            .aliases()
            .create(CreateUrlAlias {
                source: "/item/bg4c-not-a-language".to_string(),
                alias: alias.clone(),
                language: None,
                stage_id: None,
            })
            .await
            .expect("/tv/search/... is not a kernel path when tv is not a language");
        app.state.aliases().delete(made.id).await.unwrap();
        assert_eq!(made.alias, alias);
    });
}
