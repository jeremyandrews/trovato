#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site reached at a public address whose `SITE_URL` is loopback or which has
//! no mail transport says so (B497).
//!
//! The app is built with a loopback `SITE_URL` and no mail transport; the same
//! requests are sent with `Host: example.com` (the site is public) and
//! `Host: localhost` (a developer), which must see nothing new.
//!
//! Requires Postgres + Redis.

mod common;

use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, test_ip_for};
use trovato_kernel::models::{RegistrationMode, SiteConfig};
use uuid::Uuid;

const PASSWORD: &str = "correct-horse-battery-staple";
const PUBLIC: &str = "example.com";
const LOCAL: &str = "localhost";
const SITE_ADDRESS_BANNER: &str = "This site&#x27;s address is not set";
const MAIL_BANNER: &str = "This site cannot send email: no mail transport is configured";
const VISITOR_NOTICE: &str = "This website is misconfigured and cannot send email right now";
const NOT_SENT: &str = "so no reset link was sent";
const SENT: &str = "a reset link has been sent";

static APP: OnceLock<TestApp> = OnceLock::new();
static APP_WITH_TRANSPORT: OnceLock<TestApp> = OnceLock::new();

/// Build `customize`d app on the shared runtime, once per file: each app holds
/// a connection pool, and eight of them starve the database.
fn shared(
    cell: &'static OnceLock<TestApp>,
    customize: impl FnOnce(&mut trovato_kernel::Config) + Send + 'static,
) -> &'static TestApp {
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(TestApp::with_config(customize)))
            .join()
            .expect("app init thread panicked")
    })
}

/// A loopback `SITE_URL` and no mail transport.
fn app() -> &'static TestApp {
    shared(&APP, |config| {
        config.site_url = "http://localhost:3000".to_string();
        config.smtp_host = None;
    })
}

/// A mail transport that nothing listens behind, so only the loopback
/// `SITE_URL` is wrong.
fn app_with_transport() -> &'static TestApp {
    shared(&APP_WITH_TRANSPORT, |config| {
        config.site_url = "http://localhost:3000".to_string();
        config.smtp_host = Some("127.0.0.1".to_string());
        config.smtp_port = 9;
        config.smtp_encryption = "none".to_string();
    })
}

/// Open registration for the test, and put the settings back after.
async fn open_registration(app: &TestApp) {
    common::USER_REGISTRATION.hold().await;
    let mut saved = Vec::new();
    for key in ["user_registration", "allow_user_registration"] {
        saved.push((key, SiteConfig::get(&app.db, key).await.ok().flatten()));
    }
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for (key, value) in saved {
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
    RegistrationMode::Open
        .save(&app.db)
        .await
        .expect("open registration");
}

fn forget(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

async fn get(app: &TestApp, host: &str, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, host)
                .header("x-forwarded-for", test_ip_for("b497"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn admin(app: &TestApp) -> String {
    let name = common::username("b497admin");
    let cookies = app
        .create_and_login_admin(&name, PASSWORD, &format!("{name}@test.local"))
        .await;
    forget(app, common::user_id_of(app, &name).await);
    cookies
}

#[test]
fn an_administrator_on_a_public_host_sees_both_banners() {
    run_test(async {
        let app = app();
        let cookies = admin(app).await;
        let (status, html) = get(app, PUBLIC, "/admin", &cookies).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(SITE_ADDRESS_BANNER), "{html}");
        assert!(
            html.replace("&#x2F;", "/")
                .contains("(for example https://example.com)")
        );
        assert!(html.contains(MAIL_BANNER));
    });
}

#[test]
fn a_member_without_administer_site_sees_no_banner() {
    run_test(async {
        let app = app();
        let (id, cookies) =
            common::user_holding(app, "b497member", &["access administration pages"]).await;
        forget(app, id);
        let (status, html) = get(app, PUBLIC, "/admin", &cookies).await;
        assert_eq!(status, StatusCode::OK, "the member reached the dashboard");
        assert!(html.contains("admin-sidebar"), "{html}");
        assert!(!html.contains(SITE_ADDRESS_BANNER));
        assert!(!html.contains(MAIL_BANNER));
    });
}

#[test]
fn an_administrator_on_a_loopback_host_sees_no_banner() {
    run_test(async {
        let app = app();
        let cookies = admin(app).await;
        let (_, html) = get(app, LOCAL, "/admin", &cookies).await;
        assert!(!html.contains(SITE_ADDRESS_BANNER));
        assert!(!html.contains(MAIL_BANNER));
    });
}

#[test]
fn the_register_and_reset_pages_tell_a_public_visitor() {
    run_test(async {
        let app = app();
        open_registration(app).await;
        for path in ["/user/register", "/user/password-reset"] {
            let (status, html) = get(app, PUBLIC, path, "").await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(html.contains(VISITOR_NOTICE), "{path}");
            let (_, html) = get(app, LOCAL, path, "").await;
            assert!(!html.contains(VISITOR_NOTICE), "{path} on localhost");
        }
    });
}

/// Post the reset form for `email` as a browser at `host`; the answer's body.
async fn post_reset(app: &TestApp, host: &str, email: &str) -> String {
    // A fresh client address each time: the reset has per address limits.
    let ip = test_ip_for(&Uuid::now_v7().to_string());
    let response = app
        .request(
            Request::get("/user/password-reset")
                .header(header::HOST, host)
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let cookies = common::extract_cookies(&response);
    let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let token = {
        let needle = r#"name="_token" value=""#;
        let start = html.find(needle).unwrap() + needle.len();
        html[start..start + html[start..].find('"').unwrap()].to_string()
    };
    let build = common::form_build_id(&html, "user_password_reset_request");
    let form = format!(
        "_token={}&_form_build_id={}&email={}",
        urlencoding::encode(&token),
        urlencoding::encode(&build),
        urlencoding::encode(email)
    );
    let response = app
        .request_with_cookies(
            Request::post("/user/password-reset")
                .header(header::HOST, host)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", &ip)
                .body(Body::from(form))
                .unwrap(),
            &cookies,
        )
        .await;
    let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn queued_for(app: &TestApp, email: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM mail_outbox WHERE recipient = $1")
        .bind(email)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn a_reset_with_no_mail_transport_on_a_public_host_says_no_link_was_sent() {
    run_test(async {
        let app = app();
        let (answer_public, answer_local) = (
            post_reset(app, PUBLIC, "nobody@b497.example.test").await,
            post_reset(app, LOCAL, "nobody@b497.example.test").await,
        );
        assert!(answer_public.contains(NOT_SENT), "{answer_public}");
        assert!(!answer_public.contains(SENT));
        assert!(answer_local.contains(SENT), "{answer_local}");
    });
}

#[test]
fn a_reset_with_a_loopback_site_url_on_a_public_host_queues_no_mail() {
    run_test(async {
        let app = app_with_transport();
        // Two accounts, so the mail each request queued can be told apart.
        let mut emails = Vec::new();
        for prefix in ["b497public", "b497local"] {
            let name = common::username(prefix);
            let email = format!("{name}@b497.example.test");
            app.create_test_user(&name, PASSWORD, &email).await;
            forget(app, common::user_id_of(app, &name).await);
            let (pool, recipient) = (app.db.clone(), email.clone());
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM mail_outbox WHERE recipient = $1")
                    .bind(recipient)
                    .execute(&pool)
                    .await;
            });
            emails.push(email);
        }
        let (public_email, local_email) = (&emails[0], &emails[1]);

        let answer = post_reset(app, PUBLIC, public_email).await;
        assert!(answer.contains(NOT_SENT), "{answer}");

        // A developer on localhost still gets a mail queued, as before.
        let email = local_email;
        let answer = post_reset(app, LOCAL, email).await;
        assert!(answer.contains(SENT), "{answer}");
        let mut queued = 0;
        for _ in 0..50 {
            queued = queued_for(app, email).await;
            if queued > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(queued, 1, "the localhost request queued the mail");
        // Its mail is queued, so a public request's would be by now.
        assert_eq!(queued_for(app, public_email).await, 0);
    });
}

#[test]
fn the_status_report_names_both_problems_whatever_the_host() {
    run_test(async {
        let app = app();
        let cookies = admin(app).await;
        let (_, html) = get(app, LOCAL, "/admin/reports/status", &cookies).await;
        for row in ["Site address", "Outgoing email"] {
            let after = &html[html.find(&format!(">{row}</th>")).expect(row)..];
            let status = &after[..after.find("</td>").expect("status cell")];
            assert!(status.contains("badge--error"), "{row}: {status}");
        }
        assert!(html.contains("Set SITE_URL to the address visitors use"));
        assert!(html.contains("choose a mail transport provider with SLOT_MAIL_TRANSPORT"));
    });
}

#[test]
fn the_trusted_health_report_carries_the_configuration_and_stays_healthy() {
    run_test(async {
        let app = app();
        let mut request = Request::get("/health").body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 4000))));
        let response = app.request(request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1_000_000)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "healthy");
        let configuration = &body["services"]["configuration"];
        assert!(configuration["site_url"].is_string(), "{body}");
        assert!(configuration["mail"].is_string(), "{body}");
    });
}
