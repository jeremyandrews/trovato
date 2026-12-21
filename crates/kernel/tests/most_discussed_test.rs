#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Cronaca's front page aside, "Most discussed this week"
//! (docs/design/themes.md, "Cronaca: technical news"): this site's posts of
//! the last seven days with comments, at most five, most discussed first,
//! in the sidebar whichever side it sits; none with the sidebar off.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::theme::{choice, registry};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg27ga-test.invalid";
const BASE_DOMAIN: &str = "bg27ga-test.invalid";
/// A type every database has.
const ITEM_TYPE: &str = "page";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs = vec![root.join("themes")];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await
            })
        })
        .join()
        .expect("most discussed test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A routed site on Cronaca with `settings`, and an author on it; they and
/// every row put on the site go when the test ends.
async fn site(app: &'static TestApp, settings: serde_json::Value) -> (String, Uuid, Uuid) {
    let label = format!("bg27ga-{}", suffix());
    app.create_test_user(&label, "test-password-123", &format!("{label}@example.com"))
        .await;
    let owner = common::user_id_of(app, &label).await;
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        &label,
        &label,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    app.put_account_on_tenant(owner, tenant).await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(owner)
            .execute(&db)
            .await;
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::Themes,
        );
    });
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(tenant) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    choice::set_for_host(&app.db, app.state.theme(), &host, "cronaca", Some(settings))
        .await
        .expect("theme set");
    registry::load_active(&app.db, app.state.theme()).await;
    (host, tenant, owner)
}

/// A promoted post on `tenant`'s site, `age` hours old, holding `comments`
/// as its stored comment count.
async fn post(app: &TestApp, tenant: Uuid, by: Uuid, title: &str, age: i64, comments: i32) {
    let scope = Scope {
        tenant,
        network_host: false,
    };
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    let id = tenant_scope::scope(scope, async {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: ITEM_TYPE.to_string(),
                    title: title.to_string(),
                    author_id: by,
                    status: Some(1),
                    promote: Some(1),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin,
            )
            .await
            .expect("create post")
            .id
    })
    .await;
    sqlx::query("UPDATE item SET created = created - $1, comment_count = $2 WHERE id = $3")
        .bind(age * 3600)
        .bind(comments)
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
}

async fn front(app: &TestApp, host: &str) -> String {
    let request = Request::get("/")
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let response = app.request(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The markup between `open` and the first `close` after it.
fn between<'a>(html: &'a str, open: &str, close: &str) -> &'a str {
    let Some(start) = html.find(open) else {
        return "";
    };
    let rest = &html[start..];
    &rest[..rest.find(close).map_or(rest.len(), |end| end + close.len())]
}

/// Which of `titles` `html` holds, in the order it holds them.
fn order<'a>(html: &str, titles: &[&'a str]) -> Vec<&'a str> {
    let mut found: Vec<(usize, &str)> = titles
        .iter()
        .filter_map(|t| html.find(&format!(">{t}<")).map(|at| (at, *t)))
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, t)| t).collect()
}

/// Seven posts of this week with comments, one with none, one from last
/// week with the most, and another site's most discussed post: the aside
/// holds the five most discussed of this week, this site's only, wherever
/// the sidebar sits; with the sidebar off there is no aside.
#[test]
fn the_aside_lists_this_sites_five_most_discussed_posts_of_the_week() {
    run_test(async {
        let app = app();
        common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
        let m = suffix();
        let (_, other, other_owner) = site(app, json!({})).await;
        let elsewhere = format!("Elsewhere {m}");
        post(app, other, other_owner, &elsewhere, 1, 90).await;

        for (sidebar, shown) in [("right", true), ("left", true), ("none", false)] {
            let (host, tenant, by) = site(app, json!({ "sidebar": sidebar })).await;
            // (title, hours old, comments)
            let posts = [
                ("Three", 2, 3),
                ("Nine", 30, 9),
                ("Silent", 3, 0),
                ("Five", 50, 5),
                ("One", 4, 1),
                ("Seven", 100, 7),
                ("Two", 6, 2),
                ("Last week", 8 * 24, 40),
            ];
            let titles: Vec<String> = posts.iter().map(|(t, ..)| format!("{t} {m}")).collect();
            for ((_, age, comments), title) in posts.iter().zip(&titles) {
                post(app, tenant, by, title, *age, *comments).await;
            }
            let mut all: Vec<&str> = titles.iter().map(String::as_str).collect();
            all.push(&elsewhere);

            let page = front(app, &host).await;
            let aside = between(&page, "<section class=\"most-discussed\"", "</section>");
            let want: Vec<String> = if shown {
                ["Nine", "Seven", "Five", "Three", "Two"]
                    .iter()
                    .map(|t| format!("{t} {m}"))
                    .collect()
            } else {
                Vec::new()
            };
            assert_eq!(order(aside, &all), want, "sidebar {sidebar}");
            if shown {
                let sidebar_region =
                    between(&page, "<aside class=\"region region--sidebar", "</aside>");
                assert!(sidebar_region.contains("most-discussed"), "in the sidebar");
                assert!(aside.contains("Most discussed this week"));
                assert!(aside.contains("9 comments"), "{aside}");
            }
        }
    });
}
