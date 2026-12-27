#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The edit bar on public item pages (B657): View, Edit, Translate and
//! Revisions, above the page, for a signed in viewer who may edit or
//! translate the item, and nothing at all for anybody else.
//!
//! Every link the bar draws is followed as the viewer it was drawn for: a
//! link to a page that would refuse them is the failure these tests exist to
//! catch.
//!
//! Everything here runs on a scratch database of its own, dropped when the
//! process ends, so the site wide state some tests change (the theme, the
//! front page, the languages) is nobody else's. Requires Postgres (a user
//! allowed to create a database), Redis and the built plugins.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, SiteConfig, UrlAlias};
use trovato_kernel::tap::UserContext;
use trovato_kernel::theme::choice::{self, Writer};
use uuid::Uuid;

/// A request without a `Host` is never offered to the page cache.
const HOST: &str = "item-edit-bar.test";
const TRANSLATION: &str = "trovato_content_translation";
/// Registers a tab beside an item's own (`/admin/content/:id`) that needs
/// [`TASK_PERMISSION`], and one that needs none.
const TASK_PLUGIN: &str = "test_menu_entries";
const TASK_PERMISSION: &str = "see test menu extra";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Held alone by a test that changes the site (its theme, front page,
/// languages or plugins), shared by every other.
static SITE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("item edit bar test app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("b657").await;
    let url = db.url();
    for plugin in ["trovato_locale", TRANSLATION, TASK_PLUGIN] {
        trovato_kernel::plugin::status::install_plugin(db.pool(), plugin, "1.0.0")
            .await
            .expect("enable the plugin");
    }
    db.keep_until_exit().await;
    let root = common::project_root();
    let app = TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![root.join("plugins")];
        config.database_max_connections = 8;
        config.themes_dirs = vec![root.join("themes")];
        config.runtime.page_cache.ttl_secs = 60;
        config.runtime.edge_cache.max_age = 60;
        config.runtime.edge_cache.s_maxage = 600;
    })
    .await;
    common::ensure_translation_table(&app);
    sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('it', 'Italian', 5, FALSE, 'ltr') ON CONFLICT (id) DO NOTHING",
    )
    .execute(&app.db)
    .await
    .expect("add Italian");
    app.state.reload_languages().await.expect("read languages");
    app
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

struct Page {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn get(cookies: &str, path: &str) -> Page {
    let response = app()
        .request_with_cookies(
            Request::get(path)
                .header(header::HOST, HOST)
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 8 * 1024 * 1024).await.expect("read body");
    Page {
        status: parts.status,
        headers: parts.headers,
        // Autoescape writes `/` as `&#x2F;`; read it as a browser does.
        body: String::from_utf8_lossy(&bytes)
            .replace("&#x2F;", "/")
            .replace("&amp;", "&"),
    }
}

async fn get_ok(cookies: &str, path: &str) -> String {
    let page = get(cookies, path).await;
    assert_eq!(page.status, StatusCode::OK, "GET {path}: {}", page.body);
    page.body
}

/// One link of the bar.
#[derive(Debug, PartialEq, Eq)]
struct Link {
    label: String,
    href: String,
    current: bool,
}

/// The bar's links in order, or `None` when the page has no bar.
fn bar(html: &str) -> Option<Vec<Link>> {
    let start = html.find("<nav class=\"item-tasks\"")?;
    let nav = &html[start..start + html[start..].find("</nav>").expect("the end of the bar")];
    assert_eq!(html.matches("class=\"item-tasks\"").count(), 1, "one bar");
    Some(
        nav.split("<a ")
            .skip(1)
            .map(|link| {
                let (tag, rest) = link.split_once('>').expect("a whole tag");
                let href = tag.split_once("href=\"").expect("an address").1;
                Link {
                    label: rest.split_once("</a>").unwrap().0.trim().to_string(),
                    href: href.split_once('"').unwrap().0.to_string(),
                    current: tag.contains("aria-current=\"page\""),
                }
            })
            .collect(),
    )
}

fn labels(links: &[Link]) -> Vec<&str> {
    links.iter().map(|link| link.label.as_str()).collect()
}

fn href<'a>(links: &'a [Link], label: &str) -> &'a str {
    &links
        .iter()
        .find(|link| link.label == label)
        .unwrap_or_else(|| panic!("no {label} in {links:?}"))
        .href
}

/// Follow every link as the viewer it was drawn for.
async fn every_link_opens(cookies: &str, links: &[Link]) {
    for link in links {
        // The fixture plugin's tabs are navigation only: it serves no page.
        if link.href.contains("/test-task") {
            continue;
        }
        let page = get(cookies, &link.href).await;
        assert_eq!(page.status, StatusCode::OK, "{link:?}: {}", page.body);
    }
}

// ---------------------------------------------------------------------------
// Seeding
// ---------------------------------------------------------------------------

fn root_user() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn item_by(author: Uuid, title: &str, status: i16) -> Uuid {
    let id = app()
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &root_user(),
        )
        .await
        .expect("create item")
        .id;
    defer_cleanup(move || async move {
        app().state.items().delete(id, &root_user()).await.ok();
    });
    id
}

async fn alias_of(item: Uuid) -> String {
    let alias = format!("/b657-{}", Uuid::now_v7().simple());
    UrlAlias::create(
        &app().db,
        CreateUrlAlias {
            source: format!("/item/{item}"),
            alias: alias.clone(),
            language: Some("en".to_string()),
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create alias");
    alias
}

async fn admin() -> String {
    common::owned_login(app(), "b657admin", true).await.1
}

async fn holder(permissions: &[&str]) -> (Uuid, String) {
    common::user_holding(app(), "b657user", permissions).await
}

async fn translate_into_italian(item: Uuid) {
    sqlx::query(
        "INSERT INTO item_translation (item_id, language, title, fields) \
         VALUES ($1, 'it', 'Tradotto', '{}'::jsonb)",
    )
    .bind(item)
    .execute(&app().db)
    .await
    .expect("record translation");
}

/// Make `stage` the session's stage, as the stage switcher does.
async fn work_in(cookies: &str, stage: Uuid) {
    let html = get_ok(cookies, "/user/profile").await;
    let meta = &html[html.find("name=\"csrf-token\"").expect("a token")..];
    let token = meta.split('"').nth(3).unwrap().to_string();
    let response = app()
        .request_with_cookies(
            Request::post("/admin/stage/switch")
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", token)
                .body(Body::from(
                    json!({ "stage_id": stage.to_string() }).to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    assert!(response.status().is_success(), "{}", response.status());
}

/// A pending revision of `item` in `stage`, with `status`.
async fn stage_version(stage: Uuid, item: Uuid, author: Uuid, title: &str, status: i16) {
    let revision = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) \
         VALUES ($1, $2, $3, $4, $5, '{}', $6, $7)",
    )
    .bind(revision)
    .bind(item)
    .bind(author)
    .bind(title)
    .bind(status)
    .bind(now)
    .bind(stage)
    .execute(&app().db)
    .await
    .expect("create the stage's revision");
    sqlx::query(
        "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, staged_by, staged_at) \
         SELECT $1, id, $2, current_revision_id, $3, $4 FROM item WHERE id = $5",
    )
    .bind(stage)
    .bind(revision)
    .bind(author)
    .bind(now)
    .bind(item)
    .execute(&app().db)
    .await
    .expect("put it in the stage");
}

async fn use_theme(theme: &str) {
    let app = app();
    for (key, value) in [
        ("themes_extra", json!([theme])),
        ("theme_default", json!(theme)),
    ] {
        if theme == "stock" && key == "themes_extra" {
            continue;
        }
        choice::write(
            &app.db,
            app.state.theme(),
            DEFAULT_TENANT_ID,
            Writer::NetworkAdmin,
            key,
            value,
        )
        .await
        .unwrap_or_else(|e| panic!("{key} {theme}: {e:?}"));
    }
}

// ---------------------------------------------------------------------------
// Who sees which link
// ---------------------------------------------------------------------------

#[test]
fn an_administrator_sees_links_that_all_open() {
    run_test(async {
        let _site = SITE.read().await;
        let item = item_by(Uuid::nil(), "B657 admin", 1).await;
        let alias = alias_of(item).await;
        let cookies = admin().await;

        let html = get_ok(&cookies, &alias).await;
        let links = bar(&html).expect("an administrator sees the bar");
        assert_eq!(
            &labels(&links)[..4],
            ["View", "Edit", "Translate", "Revisions"]
        );
        assert_eq!(href(&links, "View"), alias, "the address being read");
        assert_eq!(href(&links, "Edit"), format!("/admin/content/{item}/edit"));
        assert_eq!(href(&links, "Revisions"), format!("/item/{item}/revisions"));
        assert_eq!(
            links.iter().filter(|l| l.current).count(),
            1,
            "only View is the current page: {links:?}"
        );
        assert!(links[0].current);
        every_link_opens(&cookies, &links).await;

        // With a query, the address being read is still this very page.
        let address = format!("{alias}?a=1&b=2");
        let links = bar(&get_ok(&cookies, &address).await).unwrap();
        assert_eq!(href(&links, "View"), address);
    });
}

#[test]
fn an_author_sees_the_bar_on_their_own_item_only() {
    run_test(async {
        let _site = SITE.read().await;
        let (author, cookies) = holder(&["edit own content"]).await;
        let own = item_by(author, "B657 own", 1).await;
        let other = item_by(Uuid::nil(), "B657 not theirs", 1).await;

        let html = get_ok(&cookies, &format!("/item/{own}")).await;
        let links = bar(&html).expect("the author sees the bar on their own item");
        assert_eq!(&labels(&links)[..3], ["View", "Edit", "Revisions"]);
        assert_eq!(href(&links, "Edit"), format!("/item/{own}/edit"));
        every_link_opens(&cookies, &links).await;
        let form = get_ok(&cookies, href(&links, "Edit")).await;
        assert!(form.contains("B657 own") && form.contains("<form"));

        let html = get_ok(&cookies, &format!("/item/{other}")).await;
        assert_eq!(bar(&html), None);
        assert!(!html.contains("item-tasks"), "not even an empty element");
    });
}

/// `access administration pages` opens the admin form, for whoever may edit.
#[test]
fn an_author_admitted_to_the_admin_section_edits_there() {
    run_test(async {
        let _site = SITE.read().await;
        let (author, cookies) = holder(&["edit own content", "access administration pages"]).await;
        let own = item_by(author, "B657 admin author", 1).await;
        let links = bar(&get_ok(&cookies, &format!("/item/{own}")).await).unwrap();
        assert_eq!(href(&links, "Edit"), format!("/admin/content/{own}/edit"));
        every_link_opens(&cookies, &links).await;
    });
}

#[test]
fn a_translator_sees_view_and_translate() {
    run_test(async {
        let _site = SITE.read().await;
        let item = item_by(Uuid::nil(), "B657 translate", 1).await;
        let (_, cookies) = holder(&["translate content"]).await;
        let links = bar(&get_ok(&cookies, &format!("/item/{item}")).await).expect("a bar");
        assert_eq!(labels(&links)[..2], ["View", "Translate"]);
        assert!(!labels(&links).contains(&"Edit"));
        assert!(!labels(&links).contains(&"Revisions"));
        assert_eq!(
            href(&links, "Translate"),
            format!("/admin/content/{item}/translate")
        );
        every_link_opens(&cookies, &links).await;
    });
}

/// The revisions page's own rule: whoever may view the item and holds `view
/// revisions` may read it. That alone is no reason to draw the bar.
#[test]
fn view_revisions_adds_the_link_but_not_the_bar() {
    run_test(async {
        let _site = SITE.read().await;
        let item = item_by(Uuid::nil(), "B657 revisions", 1).await;
        let permission = trovato_kernel::content::VIEW_REVISIONS;

        let (_, cookies) = holder(&["translate content", permission]).await;
        let links = bar(&get_ok(&cookies, &format!("/item/{item}")).await).unwrap();
        assert!(labels(&links).contains(&"Revisions"), "{links:?}");
        every_link_opens(&cookies, &links).await;

        let (_, cookies) = holder(&[permission]).await;
        assert_eq!(bar(&get_ok(&cookies, &format!("/item/{item}")).await), None);
    });
}

#[test]
fn a_translated_page_opens_its_own_languages_form() {
    run_test(async {
        let _site = SITE.read().await;
        let item = item_by(Uuid::nil(), "B657 translated", 1).await;
        translate_into_italian(item).await;
        let cookies = admin().await;
        let html = get_ok(&cookies, &format!("/it/item/{item}")).await;
        let links = bar(&html).unwrap();
        assert_eq!(links[0].href, format!("/it/item/{item}"));
        let translate = format!("/admin/content/{item}/translate/it");
        assert!(links.iter().any(|l| l.href == translate), "{links:?}");
        every_link_opens(&cookies, &links).await;
    });
}

#[test]
fn no_translate_with_one_language_or_the_plugin_off() {
    run_test(async {
        common::hold_until_cleanup(SITE.write().await);
        let app = app();
        let item = item_by(Uuid::nil(), "B657 one language", 1).await;
        let path = format!("/item/{item}");
        let cookies = admin().await;
        let (_, translator) = holder(&["translate content"]).await;
        assert!(bar(&get_ok(&translator, &path).await).is_some());

        defer_cleanup(move || async move {
            app.state.set_plugin_enabled(TRANSLATION, true);
        });
        app.state.set_plugin_enabled(TRANSLATION, false);
        let links = bar(&get_ok(&cookies, &path).await).unwrap();
        assert!(!labels(&links).contains(&"Translate"), "{links:?}");
        assert_eq!(bar(&get_ok(&translator, &path).await), None);
        app.state.set_plugin_enabled(TRANSLATION, true);

        let removed: Vec<(String, String, i32, String)> = sqlx::query_as(
            "DELETE FROM language WHERE NOT is_default RETURNING id, label, weight, direction",
        )
        .fetch_all(&app.db)
        .await
        .expect("leave one language");
        assert!(!removed.is_empty());
        defer_cleanup(move || async move {
            for (id, label, weight, direction) in removed {
                sqlx::query(
                    "INSERT INTO language (id, label, weight, is_default, direction) \
                     VALUES ($1, $2, $3, FALSE, $4)",
                )
                .bind(id)
                .bind(label)
                .bind(weight)
                .bind(direction)
                .execute(&app.db)
                .await
                .expect("put the language back");
            }
            app.state.reload_languages().await.expect("read languages");
        });
        app.state.reload_languages().await.expect("read languages");
        let links = bar(&get_ok(&cookies, &path).await).unwrap();
        assert!(!labels(&links).contains(&"Translate"), "{links:?}");
        assert_eq!(bar(&get_ok(&translator, &path).await), None);
    });
}

/// Whoever may neither edit nor translate gets the page as it was before the
/// bar existed: the bytes between `<body>` and the first thing on the page
/// are those `templates/base.html` has always written.
#[test]
fn a_member_and_a_visitor_get_the_page_without_a_trace_of_the_bar() {
    run_test(async {
        let _site = SITE.read().await;
        let item = item_by(Uuid::nil(), "B657 nobody", 1).await;
        let (_, member) = holder(&[]).await;
        for cookies in ["", member.as_str()] {
            let html = get_ok(cookies, &format!("/item/{item}")).await;
            assert_eq!(bar(&html), None);
            assert!(!html.contains("item-tasks"), "{html}");
            let body = &html[html.find("<body").expect("a body")..];
            let after = body.split_once('>').unwrap().1;
            let top = after.split_once("<a href=\"#main-content\"").unwrap().0;
            assert_eq!(top, "\n    \n    ");
        }
    });
}

#[test]
fn a_plugin_task_shows_only_to_a_holder_of_its_permission() {
    run_test(async {
        let _site = SITE.read().await;
        let (author, without) = holder(&["edit own content"]).await;
        let item = item_by(author, "B657 plugin task", 1).await;
        let path = format!("/item/{item}");
        let links = bar(&get_ok(&without, &path).await).unwrap();
        assert!(!labels(&links).contains(&"Test gated task"), "{links:?}");
        assert_eq!(
            href(&links, "Test open task"),
            format!("/admin/content/{item}/test-task-open")
        );

        common::grant_via_role(app(), author, &[TASK_PERMISSION]).await;
        let links = bar(&get_ok(&without, &path).await).unwrap();
        assert_eq!(
            href(&links, "Test gated task"),
            format!("/admin/content/{item}/test-task")
        );
    });
}

// ---------------------------------------------------------------------------
// Where the bar is drawn
// ---------------------------------------------------------------------------

#[test]
fn the_front_page_item_has_the_bar() {
    run_test(async {
        common::hold_until_cleanup(SITE.write().await);
        let app = app();
        let item = item_by(Uuid::nil(), "B657 front", 1).await;
        defer_cleanup(move || async move {
            SiteConfig::delete(&app.db, "site_front_page").await.ok();
            app.state.front_page().clear();
        });
        SiteConfig::set_front_page(&app.db, &format!("/item/{item}"))
            .await
            .expect("set front page");
        app.state.front_page().clear();

        let cookies = admin().await;
        let html = get_ok(&cookies, "/").await;
        assert!(html.contains("B657 front"));
        let links = bar(&html).expect("the front page has the bar");
        assert_eq!(href(&links, "View"), "/");
        assert_eq!(href(&links, "Edit"), format!("/admin/content/{item}/edit"));
        assert_eq!(bar(&get_ok("", "/").await), None);
    });
}

/// Every theme of `themes/`, in Live and in a stage: the stage warning first,
/// then the bar, then whatever the theme draws.
#[test]
fn every_theme_draws_the_bar_under_the_stage_banner() {
    run_test(async {
        common::hold_until_cleanup(SITE.write().await);
        let app = app();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM site_config WHERE key IN ('theme_default', 'themes_extra')")
                .execute(&app.db)
                .await
                .ok();
            common::delete_default_site_theme(&app.db).await;
            trovato_kernel::theme::registry::load_active(&app.db, app.state.theme()).await;
        });
        let item = item_by(Uuid::nil(), "B657 themes", 1).await;
        let path = format!("/item/{item}");
        let (live, staged) = (admin().await, admin().await);
        let stage = common::create_test_stage(app, "b657").await;
        work_in(&staged, stage).await;

        let mut themes: Vec<String> = std::fs::read_dir(common::project_root().join("themes"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|dir| dir.join("theme.toml").exists())
            .map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        themes.sort();
        assert!(themes.len() >= 8, "{themes:?}");
        themes.push("stock".to_string());
        for theme in &themes {
            use_theme(theme).await;
            let html = get_ok(&live, &path).await;
            if theme != "stock" {
                assert!(
                    html.contains(&format!("themes/{theme}/")),
                    "{theme} did not draw the page: {html}"
                );
            }
            assert!(bar(&html).is_some(), "{theme}: {html}");

            let html = get_ok(&staged, &path).await;
            let at = |needle: &str| {
                html.find(needle)
                    .unwrap_or_else(|| panic!("{theme}: no {needle}: {html}"))
            };
            let (banner, tasks) = (at("class=\"stage-preview\""), at("class=\"item-tasks\""));
            assert!(banner < tasks, "{theme}: the stage warning stays first");
            assert!(tasks < at("href=\"#main-content\""), "{theme}: {html}");
        }
    });
}

// ---------------------------------------------------------------------------
// Stages: the pages behind the links read their own version of the item
// ---------------------------------------------------------------------------

#[test]
fn in_a_stage_the_links_open_whichever_version_is_shown() {
    run_test(async {
        let _site = SITE.read().await;
        let app = app();
        let item = item_by(Uuid::nil(), "B657 live words", 1).await;
        let stage = common::create_test_stage(app, "b657").await;
        stage_version(stage, item, Uuid::nil(), "B657 staged words", 1).await;
        let cookies = admin().await;

        // The stage a link names, while the session works on Live.
        let address = format!("/item/{item}?stage={stage}");
        let html = get_ok(&cookies, &address).await;
        assert!(html.contains("B657 staged words"));
        let links = bar(&html).unwrap();
        assert_eq!(href(&links, "View"), address, "the version being read");
        every_link_opens(&cookies, &links).await;

        work_in(&cookies, stage).await;
        let html = get_ok(&cookies, &format!("/item/{item}")).await;
        assert!(html.contains("B657 staged words"));
        every_link_opens(&cookies, &bar(&html).unwrap()).await;
    });
}

/// The translation pages read the Live item. A translator who sees an item
/// only through a stage that would publish it is offered no way to a page
/// that answers 404.
#[test]
fn a_stage_only_view_offers_no_link_the_live_item_refuses() {
    run_test(async {
        let _site = SITE.read().await;
        let app = app();
        let item = item_by(Uuid::nil(), "B657 unpublished", 0).await;
        let stage = common::create_test_stage(app, "b657").await;
        stage_version(stage, item, Uuid::nil(), "B657 published here", 1).await;
        let (_, cookies) = holder(&["translate content", "use stages"]).await;

        let address = format!("/item/{item}?stage={stage}");
        let html = get_ok(&cookies, &address).await;
        assert!(html.contains("B657 published here"));
        let refused = get(&cookies, &format!("/admin/content/{item}/translate")).await;
        assert_eq!(refused.status, StatusCode::NOT_FOUND);
        assert_eq!(bar(&html), None, "{html}");
    });
}

// ---------------------------------------------------------------------------
// Caches
// ---------------------------------------------------------------------------

/// The page with the bar goes in no cache, the kernel's or a shared one, and
/// the page an anonymous visitor is served from the cache never carries it.
#[test]
fn a_page_with_the_bar_is_never_stored() {
    run_test(async {
        let _site = SITE.read().await;
        let item = item_by(Uuid::nil(), "B657 cache", 1).await;
        translate_into_italian(item).await;
        // Under a language prefix: the address that is always safe to share.
        let path = format!("/it/item/{item}");
        let cookies = admin().await;
        let page_cache = |page: &Page| {
            page.headers
                .get("x-trovato-page-cache")
                .map(|v| v.to_str().unwrap().to_string())
        };
        let private = |page: &Page| {
            let value = page.headers[header::CACHE_CONTROL].to_str().unwrap();
            assert!(
                value.contains("private") && value.contains("no-store"),
                "{value}"
            );
            assert!(!value.contains("public") && !value.contains("s-maxage"));
        };

        // Before anything is stored, and again once a visitor's page is.
        let first = get(&cookies, &path).await;
        assert!(bar(&first.body).is_some());
        assert_eq!(page_cache(&first), None);
        private(&first);

        let miss = get("", &path).await;
        assert_eq!(page_cache(&miss).as_deref(), Some("miss"), "not a hit");
        assert_eq!(bar(&miss.body), None);
        let hit = get("", &path).await;
        assert_eq!(page_cache(&hit).as_deref(), Some("hit"));
        assert_eq!(bar(&hit.body), None);
        assert_eq!(hit.body, miss.body);

        let again = get(&cookies, &path).await;
        assert!(bar(&again.body).is_some());
        assert_eq!(page_cache(&again), None);
        private(&again);
    });
}
