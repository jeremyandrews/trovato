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
        let provider = format!("test{:020x}", Uuid::new_v4().as_u128() >> 48);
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
        let fields = common::form_fields(&page, "user_external_unlink");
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

/// The provider returns precisely the signed assertion prepared for the browser's
/// authorization request, after checking the matching PKCE verifier.
#[derive(Clone)]
struct MockProvider {
    issuer: String,
    public: String,
    response: std::sync::Arc<std::sync::Mutex<(String, String)>>,
}

#[test]
fn oidc_callback_matches_verified_email_and_rotates_the_login_session() {
    run_test(async {
        use aws_lc_rs::{
            rand::SystemRandom,
            signature::{Ed25519KeyPair, KeyPair},
        };
        use axum::{
            Form, Json, Router,
            extract::State,
            routing::{get, post},
        };
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
        use sha2::{Digest, Sha256};
        use std::{
            collections::HashMap,
            sync::{Arc, Mutex},
        };
        let app = TestApp::new().await;
        app.state.set_plugin_enabled("trovato_oidc_login", true);
        common::ensure_plugin_tables(&app, "trovato_oidc_login");
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock socket");
        let issuer = format!("http://{}", sock.local_addr().expect("mock address"));
        for suffix in [
            "",
            "/.well-known/openid-configuration",
            "/authorize",
            "/keys",
            "/token",
        ] {
            trovato_kernel::host::allow_loopback_http_for_tests(&format!("{issuer}{suffix}"));
        }
        let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("test key");
        let pair = Ed25519KeyPair::from_pkcs8(private.as_ref()).expect("key pair");
        let mock = MockProvider {
            issuer: issuer.clone(),
            public: URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
            response: Arc::new(Mutex::new((String::new(), String::new()))),
        };
        let mock_router=Router::new().route("/.well-known/openid-configuration",get(|State(m):State<MockProvider>|async move{
            Json(json!({"issuer":m.issuer,"authorization_endpoint":format!("{}/authorize",m.issuer),"token_endpoint":format!("{}/token",m.issuer),"jwks_uri":format!("{}/keys",m.issuer)}))
        })).route("/keys",get(|State(m):State<MockProvider>|async move{
            Json(json!({"keys":[{"kid":"test","kty":"OKP","crv":"Ed25519","x":m.public,"alg":"EdDSA","use":"sig"}]}))
        })).route("/token",post(|State(m):State<MockProvider>,Form(form):Form<HashMap<String,String>>|async move{
            let (challenge,token)=m.response.lock().expect("token response").clone();
            assert_eq!(challenge,URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())));
            Json(json!({"id_token":token}))
        })).with_state(mock.clone());
        let provider = tokio::spawn(async move {
            axum::serve(sock, mock_router).await.expect("mock provider");
        });
        common::defer_cleanup(move || async move {
            provider.abort();
        });
        let key = format!("oidc{:020x}", Uuid::new_v4().as_u128() >> 48);
        let config_key = format!("plugin.trovato_oidc_login.provider_{key}");
        let mut settings = json!({"kind":"oidc","enabled":true,"issuer":issuer,"client_id":"test-client","scopes":"openid email","trusted_email":false});
        let db = app.db.clone();
        let cleanup_key = config_key.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM site_config WHERE key=$1 AND tenant_id=$2")
                .bind(cleanup_key)
                .bind(DEFAULT_TENANT_ID)
                .execute(&db)
                .await
                .expect("remove provider");
        });
        let name = common::username("oidc");
        let mail = format!("{name}@example.org");
        let ip = common::test_ip_for(&name);
        let db = app.db.clone();
        let cleanup_name = name.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE name=$1")
                .bind(cleanup_name)
                .execute(&db)
                .await
                .expect("remove account and links");
        });
        app.create_test_user(&name, "example-password", &mail).await;
        let user = common::user_id_of(&app, &name).await;
        let request = |path: &str| {
            Request::get(path)
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .expect("GET")
        };
        static REGISTRATION: common::SiteLock = common::SiteLock::new("user_registration");
        REGISTRATION.hold().await;
        let prior = SiteConfig::get(&app.db, "user_registration")
            .await
            .expect("registration setting");
        let db = app.db.clone();
        let signup_name = common::username("new_oidc");
        let signup_mail = format!("{signup_name}@example.org");
        let cleanup_signup = signup_name.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE name=$1")
                .bind(cleanup_signup)
                .execute(&db)
                .await
                .expect("remove registered user and link");
            if let Some(value) = prior {
                SiteConfig::set(&db, "user_registration", value)
                    .await
                    .expect("restore registration setting");
            } else {
                SiteConfig::delete(&db, "user_registration")
                    .await
                    .expect("remove registration setting");
            }
        });
        for (trusted, email, subject, expected) in [
            (false, mail.as_str(), "local-confirmation", "/user/login"),
            (true, mail.as_str(), "automatic", "/welcome"),
            (false, "changed@example.org", "automatic", "/welcome"),
            (false, signup_mail.as_str(), "new", "closed"),
            (false, signup_mail.as_str(), "new", "/user/register"),
        ] {
            let mode = if expected == "/user/register" {
                "approval"
            } else {
                "admin_only"
            };
            SiteConfig::set(&app.db, "user_registration", json!(mode))
                .await
                .expect("registration policy");
            settings["trusted_email"] = json!(trusted);
            SiteConfig::set(&app.db, &config_key, json!(settings.to_string()))
                .await
                .expect("configure provider");
            let start = app
                .request(request(&format!(
                    "/user/external/{key}/start?destination=/welcome"
                )))
                .await;
            assert_eq!(start.status(), StatusCode::SEE_OTHER);
            let session = common::extract_cookies(&start);
            let target = url::Url::parse(
                start.headers()[header::LOCATION]
                    .to_str()
                    .expect("redirect"),
            )
            .expect("authorize URL");
            let query: HashMap<_, _> = target.query_pairs().collect();
            let mut header = Header::new(Algorithm::EdDSA);
            header.kid = Some("test".into());
            let claims = json!({
                "iss":issuer, "sub":subject, "aud":"test-client",
                "exp":chrono::Utc::now().timestamp()+180, "nonce":query["nonce"],
                "name":signup_name, "email":email, "email_verified":true,
            });
            let token = encode(
                &header,
                &claims,
                &EncodingKey::from_ed_der(private.as_ref()),
            )
            .expect("mock ID token");
            *mock.response.lock().expect("response slot") =
                (query["code_challenge"].to_string(), token);
            let cb = format!(
                "/user/external/{key}/callback?state={}&code=issued",
                query["state"]
            );
            let response = app.request_with_cookies(request(&cb), &session).await;
            if expected == "closed" {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
                let exists = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM users WHERE mail=$1)",
                )
                .bind(email)
                .fetch_one(&app.db)
                .await
                .expect("check closed registration");
                assert!(!exists);
                continue;
            }
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert_eq!(response.headers()[header::LOCATION], expected);
            if expected == "/welcome" {
                let rotated = common::extract_cookies(&response);
                assert!(!rotated.is_empty() && session != rotated);
                let profile = html(
                    app.request_with_cookies(request("/user/profile"), &rotated)
                        .await,
                )
                .await;
                assert!(profile.contains(&name));
            } else if expected == "/user/register" {
                let form = html(app.request_with_cookies(request(expected), &session).await).await;
                let visible = common::form_in(&form, "user_register").expect("registration form");
                assert_eq!(
                    common::input_value_in(visible, "username").as_deref(),
                    Some(signup_name.as_str())
                );
                assert_eq!(
                    common::input_value_in(visible, "mail").as_deref(),
                    Some(email)
                );
                assert!(!visible.contains("type=\"password\""));
                let fields = common::form_fields(&form, "user_register");
                let submit = Request::post(expected)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(format!(
                        "{fields}&external_registration=1&username={signup_name}&mail={email}"
                    )))
                    .expect("register");
                let body = html(app.request_with_cookies(submit, &session).await).await;
                assert!(body.contains("pending approval"));
                let account:(String,i16,bool)=sqlx::query_as(
                    "SELECT u.pass,u.status,(u.data->>'pending_approval')::boolean FROM users u
                     JOIN external_identity e ON e.user_id=u.id WHERE u.name=$1 AND e.provider=$2 AND e.subject=$3"
                ).bind(&signup_name).bind(&key).bind(subject).fetch_one(&app.db).await.expect("registered identity");
                assert_eq!(account, (String::new(), 0, true));
                continue;
            } else {
                let before: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM external_identity WHERE user_id=$1")
                        .bind(user)
                        .fetch_one(&app.db)
                        .await
                        .expect("count links");
                assert_eq!(before, 0);
                let login = html(
                    app.request_with_cookies(request("/user/login"), &session)
                        .await,
                )
                .await;
                let fields = common::form_fields(&login, "user_login");
                let local = Request::post("/user/login")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(format!(
                        "{fields}&username={name}&password=example-password"
                    )))
                    .expect("local login");
                let result = app.request_with_cookies(local, &session).await;
                assert_eq!(result.status(), StatusCode::SEE_OTHER);
                assert_eq!(result.headers()[header::LOCATION], "/welcome");
            }
            let owner:Uuid=sqlx::query_scalar("SELECT user_id FROM external_identity WHERE provider=$1 AND issuer=$2 AND subject=$3").bind(&key).bind(&issuer).bind(subject).fetch_one(&app.db).await.expect("identity link");
            assert_eq!(owner, user);
        }
    });
}

/// Linking a provider is a form post whose answer goes to the provider. A
/// browser holds the redirect that answers a post to the page's
/// `form-action 'self'` (B364), so the answer is a page that moves on to the
/// provider by itself, and the linked accounts page keeps the site's own
/// `form-action`.
#[test]
fn linking_a_provider_answers_with_a_page_that_moves_on() {
    run_test(async {
        let app = TestApp::new().await;
        app.state.set_plugin_enabled("trovato_oidc_login", true);
        common::ensure_plugin_tables(&app, "trovato_oidc_login");
        let provider = format!("link{:020x}", Uuid::new_v4().as_u128() >> 48);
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
        let name = common::username("extlink");
        let ip = common::test_ip_for(&name);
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

        let path = "/user/linked-accounts";
        let response = app
            .request_with_cookies(
                Request::get(path)
                    .header("x-forwarded-for", &ip)
                    .body(Body::empty())
                    .expect("GET"),
                &cookie,
            )
            .await;
        let policy = response.headers()["content-security-policy"]
            .to_str()
            .expect("a policy")
            .to_string();
        assert!(policy.contains("form-action 'self';"), "{policy}");
        let page = html(response).await;
        let fields = common::form_fields(&page, "user_external_link");
        let post = Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-forwarded-for", &ip)
            // The proof that the account is its owner's (B674).
            .body(Body::from(format!(
                "{fields}&action=link&choice={provider}&current_password=test-login-password"
            )))
            .expect("link");
        let response = app.request_with_cookies(post, &cookie).await;
        assert!(
            response.headers().get(header::LOCATION).is_none(),
            "a redirect off the site answers the post"
        );
        let body = html(response).await.replace("&#x2F;", "/");
        assert!(
            body.contains(r#"http-equiv="refresh" content="0;url=https://provider.example/auth?"#),
            "{body}"
        );
    });
}
