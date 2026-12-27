#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Cronaca's front page aside, "Most discussed this week"
//! (docs/design/themes.md, "Cronaca: technical news"): this site's posts of
//! the last seven days with published comments, at most five, most
//! discussed first, in the sidebar whichever side it sits; none with the
//! sidebar off. The stored count it ranks by is published comments only, and
//! a story in a list links to its thread only where its page shows it.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::content::comment_kind::CommentChange;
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
    themed_site(app, "cronaca", settings).await
}

/// [`site`] on `theme`.
async fn themed_site(
    app: &'static TestApp,
    theme: &str,
    settings: serde_json::Value,
) -> (String, Uuid, Uuid) {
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
    choice::set_for_host(&app.db, app.state.theme(), &host, theme, Some(settings))
        .await
        .expect("theme set");
    registry::load_active(&app.db, app.state.theme()).await;
    (host, tenant, owner)
}

/// A promoted post on `tenant`'s site, `age` hours old.
async fn post(app: &TestApp, tenant: Uuid, by: Uuid, title: &str, age: i64) -> Uuid {
    post_of(app, tenant, by, ITEM_TYPE, title, age).await
}

/// [`post`] of `item_type`.
async fn post_of(
    app: &TestApp,
    tenant: Uuid,
    by: Uuid,
    item_type: &str,
    title: &str,
    age: i64,
) -> Uuid {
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
                    item_type: item_type.to_string(),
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
    sqlx::query("UPDATE item SET created = created - $1 WHERE id = $2")
        .bind(age * 3600)
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    id
}

/// `count` comments by `by` on `item`, each with `status` (1 published, 2
/// pending, 3 spam); they go with the item.
async fn comment(app: &TestApp, item: Uuid, by: Uuid, status: i16, count: i32) {
    for _ in 0..count {
        common::comments::Seed {
            status,
            created: 0,
            ..common::comments::Seed::new(item, by, "A comment.")
        }
        .store(&app.db)
        .await;
    }
}

/// The `public` count kept for `item`: what a list shows.
async fn stored_count(app: &TestApp, item: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE((SELECT value FROM item_aggregate \
         WHERE name = 'comments' AND key = $1::text AND scope = 'public'), 0)",
    )
    .bind(item)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

async fn front(app: &TestApp, host: &str) -> String {
    get(app, host, "/").await
}

async fn get(app: &TestApp, host: &str, path: &str) -> String {
    let request = Request::get(path)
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

/// Six posts of this week with published comments, one with only comments
/// waiting in moderation, one from last week with the most, and another
/// site's most discussed post: the aside holds the five with the most
/// published comments this week, this site's only, wherever the sidebar
/// sits; with the sidebar off there is no aside.
#[test]
fn the_aside_lists_this_sites_five_most_discussed_posts_of_the_week() {
    run_test(async {
        let app = app();
        common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
        let m = suffix();
        let (_, other, other_owner) = site(app, json!({})).await;
        let elsewhere = format!("Elsewhere {m}");
        let id = post(app, other, other_owner, &elsewhere, 1).await;
        comment(app, id, other_owner, 1, 90).await;

        for (sidebar, shown) in [("right", true), ("left", true), ("none", false)] {
            let (host, tenant, by) = site(app, json!({ "sidebar": sidebar })).await;
            // (title, hours old, published comments, pending comments)
            let posts = [
                ("Three", 2, 3, 1),
                ("Nine", 30, 9, 1),
                ("Waiting", 3, 0, 20),
                ("Five", 50, 5, 1),
                ("One", 4, 1, 1),
                ("Seven", 100, 7, 1),
                ("Two", 6, 2, 1),
                ("Last week", 8 * 24, 40, 0),
            ];
            let titles: Vec<String> = posts.iter().map(|(t, ..)| format!("{t} {m}")).collect();
            for ((_, age, published, pending), title) in posts.iter().zip(&titles) {
                let id = post(app, tenant, by, title, *age).await;
                comment(app, id, by, 1, *published).await;
                comment(app, id, by, 2, *pending).await;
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

/// Pietra ends a story in the list with a link to its thread. A story whose
/// thread its page does not show, by its own setting or its type's, has no
/// link, whatever comments it holds; one that opens what its type hides has.
#[test]
fn a_story_links_to_its_comments_only_where_its_page_shows_them() {
    run_test(async {
        let app = app();
        common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let m = suffix();
        let hidden_type = format!("bg27ha_hidden_{m}");
        app.cleanup_content_type_on_exit(&hidden_type);
        app.state
            .content_types()
            .replace(
                &hidden_type,
                "Hidden comments",
                None,
                json!({ "fields": [], "comment_mode": "hidden" }),
            )
            .await
            .expect("create the type");
        let (host, tenant, by) = themed_site(app, "pietra", json!({})).await;
        // (item type, the item's own setting, its page shows the thread)
        let cases = [
            (ITEM_TYPE, None, true),
            (ITEM_TYPE, Some("closed"), true),
            (ITEM_TYPE, Some("hidden"), false),
            (hidden_type.as_str(), None, false),
            (hidden_type.as_str(), Some("open"), true),
        ];
        let mut posts = Vec::new();
        for (n, (item_type, own, shown)) in cases.into_iter().enumerate() {
            let id = post_of(app, tenant, by, item_type, &format!("Story {n} {m}"), 1).await;
            comment(app, id, by, 1, 3).await;
            sqlx::query("UPDATE item SET comment_mode = $1 WHERE id = $2")
                .bind(own)
                .bind(id)
                .execute(&app.db)
                .await
                .unwrap();
            app.state.items().invalidate(id);
            posts.push((id, item_type, own, shown));
        }
        // Tera writes the slashes of an address as `&#x2F;`.
        let list = front(app, &host).await.replace("&#x2F;", "/");
        for (id, item_type, own, shown) in posts {
            let what = format!("{item_type}, own setting {own:?}");
            assert!(list.contains(&format!("/item/{id}\"")), "listed: {what}");
            assert_eq!(
                list.contains(&format!("/item/{id}#comments\"")),
                shown,
                "the list's link: {what}"
            );
            let page = get(app, &host, &format!("/item/{id}")).await;
            assert_eq!(
                page.contains("id=\"comments\""),
                shown,
                "the thread it links to: {what}"
            );
        }
    });
}

/// The stored count is the published comments only, kept as a comment is
/// added, moderated, moved to spam or deleted.
#[test]
fn the_stored_count_follows_published_comments_through_moderation() {
    run_test(async {
        let app = app();
        let (_, tenant, by) = site(app, json!({})).await;
        let item = post(app, tenant, by, &format!("Moderated {}", suffix()), 1).await;
        comment(app, item, by, 1, 2).await;
        comment(app, item, by, 2, 3).await;
        comment(app, item, by, 3, 1).await;
        assert_eq!(
            stored_count(app, item).await,
            2,
            "pending and spam are not counted"
        );

        // As a moderator does, through the service.
        let moderator = UserContext::administrator(Uuid::nil(), Vec::new());
        let one_of = |status: i16| {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM comment WHERE item_id = $1 AND status = $2 LIMIT 1",
            )
            .bind(item)
            .bind(status)
            .fetch_one(&app.db)
        };
        let change = async |from: i16, change: CommentChange| {
            let id = one_of(from).await.unwrap();
            app.state
                .items()
                .update_comment(id, change, &moderator)
                .await
                .unwrap();
        };
        let set = |status: i16| CommentChange {
            status: Some(status),
            ..CommentChange::default()
        };
        change(2, set(1)).await;
        assert_eq!(
            stored_count(app, item).await,
            3,
            "a pending comment published"
        );
        change(1, set(3)).await;
        assert_eq!(
            stored_count(app, item).await,
            2,
            "a published comment marked spam"
        );
        change(
            1,
            CommentChange {
                body: Some("Edited.".to_string()),
                ..CommentChange::default()
            },
        )
        .await;
        assert_eq!(stored_count(app, item).await, 2, "an edit counts nothing");
        let remove = async |status: i16| {
            let id = one_of(status).await.unwrap();
            app.state
                .items()
                .delete_comment(id, &moderator)
                .await
                .unwrap();
        };
        remove(1).await;
        assert_eq!(
            stored_count(app, item).await,
            1,
            "a published comment deleted"
        );
        for _ in 0..2 {
            remove(2).await;
        }
        assert_eq!(stored_count(app, item).await, 1, "pending comments deleted");
    });
}

/// A published reply under a comment that is not published is seen by nobody,
/// so no list counts it: Cronaca's aside and Pietra's stories say what the
/// thread shows.
#[test]
fn a_reply_nobody_sees_is_in_no_lists_count() {
    run_test(async {
        let app = app();
        common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
        app.ensure_plugin_enabled("trovato_comments").await;
        for (theme, open, close, shown) in [
            (
                "cronaca",
                "<section class=\"most-discussed\"",
                "</section>",
                "2 comments",
            ),
            (
                "pietra",
                "<p class=\"story__comments\"",
                "</p>",
                "Comments (2)",
            ),
        ] {
            let (host, tenant, by) = themed_site(app, theme, json!({})).await;
            let title = format!("Counted {}", suffix());
            let item = post(app, tenant, by, &title, 1).await;
            comment(app, item, by, 1, 2).await;
            let held = common::comments::Seed {
                status: 2,
                ..common::comments::Seed::new(item, by, "Held back.")
            }
            .store(&app.db)
            .await;
            common::comments::Seed {
                parent: Some(held),
                ..common::comments::Seed::new(item, by, "An answer to it.")
            }
            .store(&app.db)
            .await;
            assert_eq!(stored_count(app, item).await, 2, "{theme}");
            let page = front(app, &host).await;
            let part = between(&page, open, close);
            assert!(part.contains(shown), "{theme}: {part}");
        }
    });
}
