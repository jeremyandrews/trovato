//! Browser state binding and last method protection on the external login routes.
// Test fixture failures should stop at the request that failed.
#![allow(clippy::expect_used)]
mod common;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use common::{TestApp, run_test};
use serde_json::json;
use trovato_kernel::models::{SiteConfig, tenant::DEFAULT_TENANT_ID};
use uuid::Uuid;

async fn html(response: axum::response::Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("response body");
    String::from_utf8(bytes.to_vec()).expect("HTML")
}

#[test]
fn external_account_pages_consume_state_and_preserve_the_last_method() {
    run_test(async {
        let app = TestApp::new().await;
        app.state.set_plugin_enabled("trovato_oidc_login", true);
        common::ensure_plugin_tables(&app, "trovato_oidc_login");
        let provider = format!("provider{}", Uuid::new_v4().simple());
        let config_key = format!("plugin.trovato_oidc_login.provider_{provider}");
        let config = json!({"kind":"oauth2","enabled":true,"label":"Example","client_id":"test","scopes":"profile","authorize_url":"https://provider.example/auth","token_url":"https://provider.example/token","userinfo_url":"https://provider.example/user"});
        SiteConfig::set(&app.db, &config_key, json!(config.to_string()))
            .await
            .expect("configure provider");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM site_config WHERE key=$1 AND tenant_id=$2")
                .bind(config_key)
                .bind(DEFAULT_TENANT_ID)
                .execute(&db)
                .await
                .expect("remove provider");
        });
        let name = common::username("external");
        let ip = common::test_ip_for(&name);
        let get = |url: &str| {
            Request::get(url)
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .expect("GET")
        };
        let page = html(app.request(get("/user/login?destination=%2Fwelcome")).await).await;
        assert!(page.contains("Continue with Example"));
        let start = app
            .request(get(&format!(
                "/user/external/{provider}/start?destination=/welcome"
            )))
            .await;
        assert_eq!(start.status(), StatusCode::SEE_OTHER);
        let cookie = common::extract_cookies(&start);
        let redirect = url::Url::parse(
            start.headers()[header::LOCATION]
                .to_str()
                .expect("location"),
        )
        .expect("authorize URL");
        let token = redirect
            .query_pairs()
            .find(|(k, _)| k == "state")
            .expect("state")
            .1
            .into_owned();
        let callback = format!("/user/external/{provider}/callback?state={token}");
        use trovato_kernel::redis_conn::BoundedRedis;
        let mut redis = app.state.redis().bounded_connection().await.expect("Redis");
        let redis_key = format!("oidc:{token}");

        assert_eq!(
            app.request(get(&callback)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let retained: i32 = redis::cmd("EXISTS")
            .arg(&redis_key)
            .query_async(&mut redis)
            .await
            .expect("state after foreign callback");
        assert_eq!(retained, 1);
        assert_eq!(
            app.request_with_cookies(get(&callback), &cookie)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let remaining: i32 = redis::cmd("EXISTS")
            .arg(&redis_key)
            .query_async(&mut redis)
            .await
            .expect("state after cancellation");
        assert_eq!(remaining, 0);
        assert_eq!(
            app.request_with_cookies(get(&callback), &cookie)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let cookie = app
            .create_and_login_user(&name, "test-login-password", &format!("{name}@example.org"))
            .await;
        let user = common::user_id_of(&app, &name).await;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE id=$1")
                .bind(user)
                .execute(&db)
                .await
                .expect("remove user");
        });
        let id:Uuid=sqlx::query_scalar("INSERT INTO external_identity (tenant_id,provider,issuer,subject,user_id) VALUES ($1,$2,'https://provider.example/user','1234',$3) RETURNING id")
            .bind(DEFAULT_TENANT_ID).bind(&provider).bind(user).fetch_one(&app.db).await.expect("linked identity");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM external_identity WHERE id=$1")
                .bind(id)
                .execute(&db)
                .await
                .expect("remove link");
        });
        sqlx::query("UPDATE users SET pass='' WHERE id=$1")
            .bind(user)
            .execute(&app.db)
            .await
            .expect("external only account");
        let path = "/user/linked-accounts";
        let page = html(app.request_with_cookies(get(path), &cookie).await).await;
        assert!(page.contains("1234"));
        let fields = common::form_fields(&page, "external_unlink");
        let post = Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &ip)
            .body(Body::from(format!("{fields}&action=unlink&choice={id}")))
            .expect("unlink");
        let response = app.request_with_cookies(post, &cookie).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("refusal body");
        assert!(String::from_utf8_lossy(&body).contains("Keep another sign in method"));
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM external_identity WHERE id=$1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .expect("link count");
        assert_eq!(count, 1);
    });
}
