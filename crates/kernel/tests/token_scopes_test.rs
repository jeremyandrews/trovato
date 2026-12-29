#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a token may do is the user's permissions intersected with the token's
//! grant (B419c), through the full production stack: the JSON API, the tools,
//! the admin pages, account management and the MCP principal.
//!
//! Requires Postgres + Redis.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use chrono::{Duration, Utc};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::auth_scope::{Scope, TokenGrant};
use trovato_kernel::models::Role;
use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::tools::{Channel, Mode, Principal, catalog, invoke};
use uuid::Uuid;

const PASSWORD: &str = "test-password-123";

/// Mint a token with `grant` for `user`, and remove it (and the rows its calls
/// leave) when the test ends.
async fn mint(app: &TestApp, user: Uuid, grant: TokenGrant) -> (Uuid, String) {
    let (token, raw) = ApiToken::create(&app.db, user, "scope test", &grant)
        .await
        .expect("mint token");
    let pool = app.db.clone();
    let id = token.id;
    common::defer_cleanup(move || async move {
        let _ = ApiToken::delete(&pool, id, user).await;
        for table in ["tool_invocation", "tool_proposal"] {
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE user_id = $1"
            )))
            .bind(user)
            .execute(&pool)
            .await;
        }
    });
    (id, raw)
}

fn octet() -> u8 {
    (Uuid::new_v4().as_u128() % 250) as u8 + 1
}

async fn send(
    app: &TestApp,
    method: &str,
    path: &str,
    raw: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {raw}"))
        .header("x-forwarded-for", format!("10.78.{}.{}", octet(), octet()));
    let request = match body {
        Some(b) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            builder.body(Body::from(b.to_string())).unwrap()
        }
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.request(request).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn editor(app: &TestApp, prefix: &str) -> Uuid {
    common::user_holding(
        app,
        prefix,
        &[
            "access content",
            "create page content",
            "edit any content",
            "delete any content",
        ],
    )
    .await
    .0
}

async fn admin(app: &TestApp, prefix: &str) -> Uuid {
    let name = common::username(prefix);
    app.create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    common::user_id_of(app, &name).await
}

async fn proposal_count(app: &TestApp, user: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM tool_proposal WHERE user_id = $1")
        .bind(user)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

fn create_input(title: &str) -> serde_json::Value {
    serde_json::json!({"content_type": "page", "title": title, "fields": {}})
}

fn names(body: &serde_json::Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_read_token_reads_and_its_write_is_refused_not_proposed() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_read").await;
        let (_, raw) = mint(app, user, TokenGrant::new(&[Scope::ContentRead])).await;

        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tools/item_list",
            &raw,
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = send(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listed = names(&body);
        assert!(listed.contains(&"item_list".to_string()), "{listed:?}");
        assert!(
            !listed.contains(&"item_create".to_string()),
            "a write tool is hidden from a read token: {listed:?}"
        );

        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tools/item_create",
            &raw,
            Some(create_input("scope read")),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(proposal_count(app, user).await, 0, "refused, not proposed");
    });
}

#[test]
fn a_write_token_proposes_without_apply_and_runs_with_it() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_write").await;
        let (_, plain) = mint(app, user, TokenGrant::new(&[Scope::ContentWrite])).await;
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tools/item_create",
            &plain,
            Some(create_input("scope proposal")),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(proposal_count(app, user).await, 1);

        let (_, apply) = mint(
            app,
            user,
            TokenGrant::new(&[Scope::ContentWrite]).apply(true),
        )
        .await;
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tools/item_create",
            &apply,
            Some(create_input("scope applied")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let id: Uuid = body["id"].as_str().unwrap().parse().unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        assert_eq!(proposal_count(app, user).await, 1, "no second proposal");

        // `apply` is never honoured on MCP.
        let principal = Principal::api_token(
            user,
            mint(
                app,
                user,
                TokenGrant::new(&[Scope::ContentWrite]).apply(true),
            )
            .await
            .0,
        );
        let invoked = invoke(
            &app.state,
            &principal,
            Channel::Mcp,
            "item_create",
            create_input("scope mcp"),
            Mode::Execute,
        )
        .await
        .unwrap();
        assert!(matches!(
            invoked,
            trovato_kernel::tools::Invoked::Proposal(_)
        ));
    });
}

#[test]
fn an_administrators_write_token_is_refused_every_admin_page_and_full_reaches_them() {
    run_test(async {
        let app = shared_app().await;
        let user = admin(app, "scope_admin").await;
        let (_, narrow) = mint(app, user, TokenGrant::new(&[Scope::ContentWrite])).await;
        let (_, full) = mint(app, user, TokenGrant::new(&[Scope::Full])).await;

        for path in ["/admin/reports/log", "/admin/people"] {
            let (status, _) = send(app, "GET", path, &full, None).await;
            assert_eq!(status, StatusCode::OK, "full reaches {path}");
            let (status, _) = send(app, "GET", path, &narrow, None).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "content:write is refused {path}"
            );
        }

        // But the administrator's write token still writes content.
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tools/item_create",
            &narrow,
            Some(create_input("admin narrow")),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    });
}

#[test]
fn a_tool_allowlist_hides_and_refuses_other_tools() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_tools").await;
        let grant = TokenGrant::new(&[Scope::ContentWrite]).tools(&["item_list", "search_*"]);
        let (_, raw) = mint(app, user, grant).await;

        let (_, body) = send(app, "GET", "/api/v1/tools", &raw, None).await;
        let listed = names(&body);
        assert!(listed.contains(&"item_list".to_string()), "{listed:?}");
        assert!(listed.contains(&"search_query".to_string()), "{listed:?}");
        assert!(!listed.contains(&"item_get".to_string()), "{listed:?}");
        assert!(!listed.contains(&"item_create".to_string()), "{listed:?}");

        let (status, _) = send(app, "GET", "/api/v1/tools/item_get", &raw, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tools/item_get",
            &raw,
            Some(serde_json::json!({"id": Uuid::now_v7()})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    });
}

#[test]
fn an_expired_token_fails_on_the_next_call() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_expire").await;
        let (id, raw) = mint(app, user, TokenGrant::new(&[Scope::ContentRead])).await;
        let (status, _) = send(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::OK);

        sqlx::query("UPDATE api_tokens SET expires_at = $2 WHERE id = $1")
            .bind(id)
            .bind(Utc::now() - Duration::seconds(5))
            .execute(&app.db)
            .await
            .unwrap();
        let (status, _) = send(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // The invoker alone refuses it too: an MCP call does not go through the
        // HTTP middleware.
        let principal = Principal::api_token(user, id);
        assert!(catalog(&app.state, &principal).await.is_err());
    });
}

/// A server of this file's own that hears no other server's change: what a
/// server that has not yet heard of another's change is.
///
/// The shared app's watcher clears its whole permission cache on every
/// permissions bump in the process, and the other tests here bump one every
/// time they make a user or a role, so a stale entry set up on it lasted only
/// until the next poll (B575b). This server reads its cache generations from
/// a Redis database of its own (`common::own_site::QUIET_REDIS_DB`), where
/// nothing bumps them: every write in the process bumps the generations of the
/// process's first state, the shared app's, which is built first for that
/// reason. Its watcher polls as usual and finds nothing to clear, so no wait or
/// timing is involved.
fn quiet_server() -> &'static TestApp {
    static QUIET: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    QUIET.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let _ = shared_app().await;
                let mut url = url::Url::parse(&trovato_test_utils::env::redis_url())
                    .expect("REDIS_URL is a URL");
                url.set_path(&format!("/{}", common::own_site::QUIET_REDIS_DB));
                TestApp::with_config(move |config| config.redis_url = url.to_string()).await
            })
        })
        .join()
        .expect("quiet server init thread panicked")
    })
}

#[test]
fn a_role_removed_mid_session_takes_effect_on_the_next_mcp_call() {
    run_test(async {
        let app = quiet_server();
        let name = common::username("scope_role");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        let user = common::user_id_of(app, &name).await;
        let role = Role::create(&app.db, &format!("scoperole-{}", Uuid::now_v7().simple()))
            .await
            .unwrap();
        common::track_test_role(&app.db, role.id);
        Role::add_permission(&app.db, role.id, "create page content")
            .await
            .unwrap();
        Role::assign_to_user(&app.db, user, role.id).await.unwrap();
        app.state.permissions().invalidate_user(user);

        let (id, _) = mint(app, user, TokenGrant::new(&[Scope::ContentWrite])).await;
        let principal = Principal::api_token(user, id);
        // `item_create` is listed for anyone who may read, so the create
        // permission is read through a call, which checks it.
        let may_create = || async {
            invoke(
                &app.state,
                &principal,
                Channel::Mcp,
                "item_create",
                create_input("scope role"),
                Mode::Describe,
            )
            .await
            .is_ok()
        };
        assert!(may_create().await);

        // Warm the role cache, then remove the role underneath it without
        // invalidating: another server removing the role leaves this one's
        // cache stale until the cross process signal arrives, and a token
        // call must not depend on that.
        let record = app.state.users().find_by_id(user).await.unwrap().unwrap();
        let warm = app.state.permissions().user_access(&record).await.unwrap();
        assert!(warm.permissions.contains("create page content"));
        Role::remove_from_user(&app.db, user, role.id)
            .await
            .unwrap();
        // Meanwhile another test in this process changes someone else's
        // roles, which every server hears of; give the watchers time to.
        app.state.permissions().invalidate_user(Uuid::now_v7());
        tokio::time::sleep(trovato_kernel::cache::generation::SETTLE).await;
        let stale = app.state.permissions().user_access(&record).await.unwrap();
        assert!(
            stale.permissions.contains("create page content"),
            "the cache is stale, as on a server that has not heard of the change"
        );
        assert!(!may_create().await, "the role is gone");
    });
}

#[test]
fn a_narrow_token_cannot_manage_tokens_and_a_full_one_can() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_mgmt").await;
        let (victim, _) = mint(app, user, TokenGrant::new(&[Scope::ContentRead])).await;
        let (_, narrow) = mint(app, user, TokenGrant::new(&[Scope::ContentWrite])).await;
        let (_, full) = mint(app, user, TokenGrant::new(&[Scope::Full])).await;

        let (status, _) = send(app, "GET", "/api/v1/tokens", &narrow, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "list");
        let (status, _) = send(
            app,
            "POST",
            "/api/v1/tokens",
            &narrow,
            Some(serde_json::json!({"name": "wide", "scopes": ["full"], "expires_in_days": 30})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "create");
        let (status, _) = send(
            app,
            "DELETE",
            &format!("/api/v1/tokens/{victim}"),
            &narrow,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "delete");
        for path in [
            "/user/tokens",
            "/user/sessions",
            "/user/passkeys",
            "/user/two-factor",
        ] {
            let (status, _) = send(app, "GET", path, &narrow, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
        assert!(
            ApiToken::find_by_token(&app.db, "x")
                .await
                .unwrap()
                .is_none()
        );

        let (status, body) = send(app, "GET", "/api/v1/tokens", &full, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tokens",
            &full,
            Some(serde_json::json!({"name": "from full", "scopes": ["content:read"], "expires_in_days": 30})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["scopes"], serde_json::json!(["content:read"]));
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tokens",
            &full,
            Some(serde_json::json!({"name": "no scopes", "scopes": [], "expires_in_days": 30})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, body) = send(
            app,
            "POST",
            "/api/v1/tokens",
            &full,
            Some(
                serde_json::json!({"name": "too long", "scopes": ["full"], "expires_in_days": 400}),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    });
}

#[test]
fn oauth_authorize_refuses_every_token() {
    run_test(async {
        let app = shared_app().await;
        let user = admin(app, "scope_oauth").await;
        let (_, full) = mint(app, user, TokenGrant::new(&[Scope::Full])).await;
        let (status, _) = send(
            app,
            "GET",
            "/oauth/authorize?response_type=code&client_id=x&redirect_uri=http%3A%2F%2Flocalhost%2Fcb",
            &full,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    });
}

#[test]
fn a_cookie_plus_a_narrow_token_acts_as_the_cookie_user() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("scope_cookie");
        app.create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        let user = common::user_id_of(app, &name).await;
        let (_, narrow) = mint(app, user, TokenGrant::new(&[Scope::ContentRead])).await;
        let cookies = app.login(&name, PASSWORD).await;
        let response = app
            .request_with_cookies(
                Request::get("/admin/reports/log")
                    .header(header::AUTHORIZATION, format!("Bearer {narrow}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    });
}

#[test]
fn a_read_token_lists_and_runs_no_write_tool_whatever_grants_the_item() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_readonly").await;
        // `apply` on a read token changes nothing: it has no write to apply.
        let (id, raw) = mint(
            app,
            user,
            TokenGrant::new(&[Scope::ContentRead]).apply(true),
        )
        .await;
        let principal = Principal::api_token(user, id);
        let tools = catalog(&app.state, &principal).await.unwrap();
        assert!(!tools.is_empty());
        for tool in &tools {
            assert_eq!(
                tool.effect,
                trovato_kernel::tools::Effect::Read,
                "{} is a write in a read token's catalog",
                tool.name
            );
        }
        let (status, _) = send(
            app,
            "POST",
            "/api/v1/tools/item_delete",
            &raw,
            Some(serde_json::json!({"id": Uuid::now_v7().to_string()})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "a write tool is out of scope"
        );
        assert_eq!(proposal_count(app, user).await, 0);
    });
}

#[test]
fn a_narrow_token_cannot_use_a_full_only_permission_its_roles_grant() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("scope_ai");
        app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        let user = common::user_id_of(app, &name).await;
        let role = Role::create(&app.db, &format!("scopeai-{}", Uuid::now_v7().simple()))
            .await
            .unwrap();
        common::track_test_role(&app.db, role.id);
        for p in ["access content", "use ai", "use ai chat"] {
            Role::add_permission(&app.db, role.id, p).await.unwrap();
        }
        Role::assign_to_user(&app.db, user, role.id).await.unwrap();
        app.state.permissions().invalidate_user(user);

        let mut record = app.state.users().find_by_id(user).await.unwrap().unwrap();
        let permissions = app.state.permissions();
        assert!(
            permissions
                .user_has_permission(&record, "use ai")
                .await
                .unwrap()
        );
        record.credential_grant = Some(TokenGrant::new(&[Scope::ContentRead]));
        assert!(
            permissions
                .user_has_permission(&record, "access content")
                .await
                .unwrap()
        );
        assert!(
            !permissions
                .user_has_permission(&record, "use ai")
                .await
                .unwrap()
        );
        assert!(
            !permissions
                .user_has_permission(&record, "use ai chat")
                .await
                .unwrap()
        );
    });
}

#[test]
fn an_administrators_narrow_token_keeps_the_permissions_its_scope_grants() {
    run_test(async {
        let app = shared_app().await;
        let user = admin(app, "scope_adminperm").await;
        let (_, raw) = mint(app, user, TokenGrant::new(&[Scope::ContentWrite])).await;
        // An administrator holds `access content` through the flag alone, so
        // both the tool invoker and a web helper must still grant it.
        let (status, _) = send(app, "GET", "/api/v1/tools", &raw, None).await;
        assert_eq!(status, StatusCode::OK);
        let mut record = app.state.users().find_by_id(user).await.unwrap().unwrap();
        record.credential_grant = Some(TokenGrant::new(&[Scope::ContentWrite]));
        let permissions = app.state.permissions();
        assert!(
            permissions
                .user_has_permission(&record, "access content")
                .await
                .unwrap()
        );
        assert!(
            !permissions
                .user_has_permission(&record, "administer site")
                .await
                .unwrap()
        );
        let context = trovato_kernel::routes::helpers::user_context_for(&app.state, &record).await;
        assert!(context.can("create page content"));
        assert!(!context.can("administer site"));
    });
}

#[test]
fn a_narrow_token_is_refused_the_admin_content_pages_its_roles_could_open() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_modpage").await;
        let (_, narrow) = mint(app, user, TokenGrant::new(&[Scope::ContentWrite])).await;
        for path in ["/admin/content", "/admin/content/moderated"] {
            let (status, _) = send(app, "GET", path, &narrow, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
    });
}

#[test]
fn a_token_inserted_without_an_expiry_by_the_previous_release_still_expires() {
    run_test(async {
        let app = shared_app().await;
        let user = editor(app, "scope_legacy").await;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO api_tokens (id, user_id, token_hash, name, expires_at) \
             VALUES ($1, $2, $3, 'legacy', NULL)",
        )
        .bind(id)
        .bind(user)
        .bind(format!("legacy-{}", id.simple()))
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = ApiToken::delete(&pool, id, user).await;
        });
        let expires: Option<chrono::DateTime<Utc>> =
            sqlx::query_scalar("SELECT expires_at FROM api_tokens WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let expires = expires.expect("an expiry was given on insert");
        assert!(expires > Utc::now() + Duration::days(300));
        assert!(expires < Utc::now() + Duration::days(366));
    });
}
