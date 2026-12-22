#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The front page of a theme with the `lead` signature (Rivista,
//! docs/design/themes.md): the newest sticky story, else the newest, leads;
//! the next two follow it; none of the three appears again in the list; and
//! with the sidebar on, the sidebar names each author's latest story. A
//! site on stock draws none of it.
//!
//! And of one with the `project` signature (Manuale): the site's `docs` menu
//! is its documentation grid.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateMenuLink, MenuLink};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::theme::{choice, registry};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg27ia-test.invalid";
const BASE_DOMAIN: &str = "bg27ia-test.invalid";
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
        .expect("lead stories test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// An account of `tenant` (the network's for `None`), removed when the
/// test ends.
async fn author(app: &'static TestApp, name: &str, tenant: Option<Uuid>) -> Uuid {
    app.create_test_user(name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, name).await;
    if let Some(tenant) = tenant {
        app.put_account_on_tenant(id, tenant).await;
    }
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    id
}

/// Take the network's theme keys, which the theme test binaries change in
/// turns and every site's theme is chosen against, until the test ends.
async fn take_turn(app: &'static TestApp) {
    common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
}

/// A routed site on `theme` with `settings`; it and every row put on it go
/// when the test ends.
async fn site(app: &'static TestApp, theme: &str, settings: serde_json::Value) -> (String, Uuid) {
    let label = format!("bg27ia-{}", suffix());
    let owner = author(app, &format!("{label}-owner"), None).await;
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
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM menu_link WHERE tenant_id = $1",
            "DELETE FROM tile WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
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
    (host, tenant)
}

/// A promoted story on `tenant`'s site, `age` hours old.
async fn story(app: &TestApp, tenant: Uuid, by: Uuid, title: &str, age: i64, sticky: bool) {
    let id = item(
        app,
        tenant,
        CreateItem {
            author_id: by,
            promote: Some(1),
            sticky: Some(i16::from(sticky)),
            ..page(title, json!({}))
        },
    )
    .await;
    // One created time per story, so the order never rests on a tie.
    sqlx::query("UPDATE item SET created = created - $1 WHERE id = $2")
        .bind(age * 3600)
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
}

/// A published page, on no list.
fn page(title: &str, fields: serde_json::Value) -> CreateItem {
    CreateItem {
        item_type: ITEM_TYPE.to_string(),
        title: title.to_string(),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(fields),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    }
}

/// `new` created on `tenant`'s site.
async fn item(app: &TestApp, tenant: Uuid, new: CreateItem) -> Uuid {
    let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
    tenant_scope::scope(scope_of(tenant), async {
        let created = app.state.items().create(new, &admin).await;
        created.expect("create item").id
    })
    .await
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: false,
    }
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

/// Stories `a` (oldest) to `e` (newest), the sticky ones given; the lead,
/// the two after it and the rest of the list, for each theme.
#[test]
fn the_lead_is_the_newest_sticky_story_else_the_newest_and_none_repeats() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let cases: [(&str, &[usize], [&str; 3], [&str; 2]); 4] = [
            ("rivista", &[0], ["a", "e", "d"], ["c", "b"]),
            ("rivista", &[0, 2], ["c", "a", "e"], ["d", "b"]),
            ("rivista", &[], ["e", "d", "c"], ["b", "a"]),
            ("stock", &[0], ["", "", ""], ["", ""]),
        ];
        for (theme, sticky, lead, rest) in cases {
            let (host, tenant) = site(app, theme, json!({})).await;
            let by = author(app, &format!("bg27ia-by-{}", suffix()), Some(tenant)).await;
            let m = suffix();
            let titles: Vec<String> = ["a", "b", "c", "d", "e"]
                .iter()
                .map(|t| format!("Story {t} {m}"))
                .collect();
            for (i, title) in titles.iter().enumerate() {
                story(app, tenant, by, title, 10 - i as i64, sticky.contains(&i)).await;
            }
            let named = |letters: &[&str]| -> Vec<String> {
                letters
                    .iter()
                    .filter(|l| !l.is_empty())
                    .map(|l| format!("Story {l} {m}"))
                    .collect()
            };
            let all: Vec<&str> = titles.iter().map(String::as_str).collect();
            let page = front(app, &host).await;
            let block = between(&page, "<section class=\"lead-stories\"", "</section>");
            let first = between(block, "lead-stories__lead", "</article>");
            let list = between(&page, "<div class=\"post-list", "<footer");

            assert_eq!(
                order(first, &all),
                named(&lead[..1]),
                "{theme} {sticky:?}: lead"
            );
            assert_eq!(order(block, &all), named(&lead), "{theme} {sticky:?}: top");
            if theme != "stock" {
                assert_eq!(order(list, &all), named(&rest), "{theme} {sticky:?}: list");
                assert!(
                    !first.contains("<figure"),
                    "a lead with no image has no image box"
                );
            }
            for title in &titles {
                assert_eq!(
                    page.matches(&format!(">{title}<")).count(),
                    1,
                    "{title} once"
                );
            }
        }
    });
}

/// With the sidebar on, the sidebar names each author's latest story once,
/// newest first; with it off, there is no such list.
#[test]
fn the_sidebar_names_each_authors_latest_story() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        for (sidebar, shown) in [("right", true), ("none", false)] {
            let (host, tenant) = site(app, "rivista", json!({ "sidebar": sidebar })).await;
            let m = suffix();
            let one = author(app, &format!("bg27ia-one-{m}"), Some(tenant)).await;
            let two = author(app, &format!("bg27ia-two-{m}"), Some(tenant)).await;
            let (older, newer, latest) = (
                format!("Older by one {m}"),
                format!("Newer by one {m}"),
                format!("Latest by two {m}"),
            );
            // Sticky, so first in the list: the sidebar goes by date.
            story(app, tenant, one, &older, 3, true).await;
            story(app, tenant, one, &newer, 2, false).await;
            story(app, tenant, two, &latest, 1, false).await;

            let page = front(app, &host).await;
            let aside = between(&page, "<aside class=\"region region--sidebar", "</aside>");
            let titles = [older.as_str(), newer.as_str(), latest.as_str()];
            let expected: &[&str] = if shown { &titles[1..] } else { &[] };
            let mut want = expected.to_vec();
            want.reverse();
            assert_eq!(order(aside, &titles), want, "sidebar {sidebar}");
            assert_eq!(page.contains("author-latest"), shown, "sidebar {sidebar}");
        }
    });
}

/// The lead and the two after it are summaries whatever the list's shape:
/// the signature belongs to the theme, not to the list.
#[test]
fn the_lead_keeps_its_shape_under_every_list() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        for (post_list, list_lens) in [
            ("sections", "class=\"lens lens--summary "),
            ("cards", "class=\"lens lens--card "),
            ("dense", "class=\"lens lens--compact "),
        ] {
            let (host, tenant) = site(app, "rivista", json!({ "post_list": post_list })).await;
            let by = author(app, &format!("bg27ia-by-{}", suffix()), Some(tenant)).await;
            let m = suffix();
            for i in 0..5 {
                story(app, tenant, by, &format!("Story {i} {m}"), 10 - i, false).await;
            }
            let page = front(app, &host).await;
            let block = between(&page, "<section class=\"lead-stories\"", "</section>");
            let list = between(&page, "<div class=\"post-list", "<footer");
            let summaries = block.matches("class=\"lens lens--summary ").count();
            assert_eq!(summaries, 3, "{post_list}: lead");
            assert_eq!(list.matches(list_lens).count(), 2, "{post_list}: list");
        }
    });
}

/// A fresh site switched to Manuale and given four links in its `docs` menu,
/// nothing else: its front page lists the top level ones, each with the first
/// paragraph of a page the reader may view, over its news; and its docs
/// pages have the tree, the contents and the pager.
#[test]
fn a_docs_menu_alone_gives_a_manuale_site_its_grid_and_docs_layout() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (host, tenant) = site(app, "manuale", json!({})).await;
        let by = author(app, &format!("bg46c-by-{}", suffix()), Some(tenant)).await;
        story(app, tenant, by, "Canapo 0.6", 1, false).await;

        let body = |first: &str| {
            json!({ "field_body": { "format": "filtered_html", "value": format!(
                "<h2>One</h2><p>{first}</p><p>More.</p><h2>Two</h2><h2>Three</h2>"
            ) } })
        };
        let install = page("Installing", body("One <em>binary</em>."));
        let draft = CreateItem {
            status: Some(0),
            ..page("Draft", body("Not yet public."))
        };
        let step = page("A first step", body("Nested."));
        let mut parent = None;
        let mut paths = Vec::new();
        for (weight, new) in [install, draft, step].into_iter().enumerate() {
            let title = new.title.clone();
            let path = format!("/item/{}", item(app, tenant, new).await);
            let link = CreateMenuLink {
                menu_name: Some("docs".to_string()),
                path: path.clone(),
                title,
                parent_id: parent.filter(|_| weight == 2),
                weight: Some(weight as i32),
                hidden: None,
                plugin: None,
                stage_id: Some(LIVE_STAGE_ID),
            };
            let link = tenant_scope::scope(scope_of(tenant), MenuLink::create(&app.db, link))
                .await
                .expect("create link");
            parent = parent.or(Some(link.id));
            paths.push(path);
        }

        let html = front(app, &host).await.replace("&#x2F;", "/");
        let docs = between(&html, "class=\"project__docs\"", "</section>");
        assert!(docs.contains(&format!("href=\"{}\"", paths[0])), "{html}");
        assert_eq!(order(docs, &["Installing", "Draft"]).len(), 2, "{docs}");
        assert!(!docs.contains("A first step"), "top level only: {docs}");
        assert!(docs.contains(">One binary.</p>"), "{docs}");
        assert!(!docs.contains("Not yet public"), "{docs}");
        let news = between(&html, "class=\"project__news\"", "</section>");
        assert!(news.contains("<h3 class=\"lens__title\">"), "{news}");

        let html = get(app, &host, &paths[0]).await;
        for class in ["docs-tree", "page-contents", "docs-pager"] {
            assert_eq!(
                html.matches(&format!("<nav class=\"{class}\"")).count(),
                1,
                "{class}: {html}"
            );
        }
    });
}
