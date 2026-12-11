#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B336 Part 2: a breadcrumb links every crumb but the current page.
//!
//! The item route built `Home > {content type label} > {title}` and the gather
//! route `Home > {title}`, each crumb after Home with `path: null`, which the
//! kernel's `page.html` printed as `href=""`: a link to the page itself. The
//! type label was never a page at all. The trail is now built from the page's
//! own address: each parent segment that is a page the viewer may open (an
//! item alias, a gather page) becomes a linked crumb with that page's title,
//! a segment that is no page is left out, and the last crumb is the current
//! page, marked `aria-current="page"` and not linked.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, UrlAlias};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A short unique lowercase marker, for paths and titles no other test uses.
fn marker() -> String {
    let id = Uuid::now_v7().simple().to_string();
    format!("b336{}", &id[id.len() - 12..])
}

/// An item titled `title`, published or not. Removed, with its aliases, when
/// the test ends.
async fn item(app: &TestApp, title: &str, published: bool) -> Uuid {
    app.ensure_conference_type().await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(i16::from(published)),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02" })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("b336 breadcrumb test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    // An alias another test's pathauto pattern may have given it while that
    // test ran (`tutorial_test` sets one for `conference`): each test here
    // decides the item's address itself.
    sqlx::query("DELETE FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .execute(&app.db)
        .await
        .expect("clear generated aliases");
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// A gather page labelled `label`, served at the alias `path`. Removed when
/// the test ends.
async fn gather_page(app: &TestApp, m: &str, label: &str, path: &str) {
    let query_id = gather(app, m, label, serde_json::json!({}), None).await;
    alias(app, &format!("/gather/{query_id}"), path).await;
}

/// Register a gather labelled `label`, with `display` merged over a table
/// display and, when given, an access permission. Returns its id. Removed,
/// with any alias to it, when the test ends.
async fn gather(
    app: &TestApp,
    m: &str,
    label: &str,
    display: serde_json::Value,
    permission: Option<&str>,
) -> String {
    let query_id = format!("b336_crumb_{m}");
    let mut display_json = serde_json::json!({ "format": "table", "items_per_page": 10 });
    if let (Some(base), Some(more)) = (display_json.as_object_mut(), display.as_object()) {
        base.extend(more.clone());
    }
    let mut definition = serde_json::json!({
        "base_table": "item",
        "item_type": "conference",
        "filters": [{
            "exposed": false,
            "field": "title",
            "operator": "contains",
            "value": m,
        }],
        "stage_aware": true,
    });
    if let Some(permission) = permission {
        definition["access"] = serde_json::json!({ "permission": permission });
    }
    let query: trovato_kernel::gather::GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": label,
        "definition": definition,
        "display": display_json,
        "plugin": "core"
    }))
    .expect("gather deserializes");
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register gather");
    let state = app.state.clone();
    let pool = app.db.clone();
    let source = format!("/gather/{query_id}");
    let cleanup_id = query_id.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(&source)
            .execute(&pool)
            .await;
        let _ = state.gather().delete_query(&cleanup_id).await;
    });
    query_id
}

async fn alias(app: &TestApp, source: &str, path: &str) {
    UrlAlias::create(
        &app.db,
        CreateUrlAlias {
            source: source.to_string(),
            alias: path.to_string(),
            language: Some("en".to_string()),
            stage_id: Some(LIVE_STAGE_ID),
        },
    )
    .await
    .expect("create alias");
}

/// GET `uri` with `cookies` (empty for an anonymous visitor): the status and
/// the body, unescaped as [`get`] does.
async fn get_status(app: &TestApp, uri: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (
        status,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

/// A published item titled `title` on `stage`, with no alias of its own.
/// Removed by the stage's cleanup.
async fn item_on(app: &TestApp, title: &str, stage: Uuid) -> Uuid {
    app.ensure_conference_type().await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02" })),
                stage_id: Some(stage),
                language: Some("en".to_string()),
                log: Some("b336 breadcrumb test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create staged item")
        .id;
    sqlx::query("DELETE FROM url_alias WHERE source = $1")
        .bind(format!("/item/{id}"))
        .execute(&app.db)
        .await
        .expect("clear generated aliases");
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
    });
    id
}

async fn get(app: &TestApp, uri: &str) -> String {
    let response = app
        .request(Request::get(uri).body(Body::empty()).unwrap())
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    // Tera's autoescape writes `/` in an attribute as `&#x2F;`.
    let body = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
    assert_eq!(status, StatusCode::OK, "GET {uri}:\n{body}");
    body
}

/// One crumb as the kernel's `page.html` drew it: its text, the `href` it
/// links (`None` when it is not a link), and whether it is marked current.
#[derive(Debug, PartialEq)]
struct Crumb {
    title: String,
    href: Option<String>,
    current: bool,
}

fn crumb(title: &str, href: Option<&str>, current: bool) -> Crumb {
    Crumb {
        title: title.to_string(),
        href: href.map(str::to_string),
        current,
    }
}

/// The crumbs of the page's breadcrumb `<nav>`, in order. Empty when the page
/// has none.
fn crumbs(html: &str) -> Vec<Crumb> {
    let Some(start) = html.find("<nav class=\"breadcrumb\"") else {
        return Vec::new();
    };
    let nav = &html[start..];
    let nav = &nav[..nav.find("</nav>").expect("the breadcrumb nav closes")];
    let mut out = Vec::new();
    let mut rest = nav[nav.find('>').unwrap() + 1..].trim_start();
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let tag_end = rest.find('>').unwrap();
        let tag = &rest[..=tag_end];
        if tag.starts_with("<a ") || tag.starts_with("<span") {
            let name = if tag.starts_with("<a ") { "a" } else { "span" };
            let close = format!("</{name}>");
            let body_end = rest.find(&close).unwrap();
            let text = rest[tag_end + 1..body_end].trim().to_string();
            if !tag.contains("breadcrumb__separator") {
                let href = tag
                    .split("href=\"")
                    .nth(1)
                    .map(|h| h[..h.find('"').unwrap()].to_string());
                out.push(Crumb {
                    title: text,
                    href,
                    current: tag.contains("aria-current=\"page\""),
                });
            }
            rest = &rest[body_end + close.len()..];
        } else {
            rest = &rest[tag_end + 1..];
        }
    }
    out
}

/// Every crumb but the last is a link with a real address, never `href=""`.
fn assert_linked_but_last(html: &str, trail: &[Crumb]) {
    let nav = &html[html
        .find("<nav class=\"breadcrumb\"")
        .expect("a breadcrumb")..];
    let nav = &nav[..nav.find("</nav>").expect("the breadcrumb nav closes")];
    assert!(!nav.contains("href=\"\""), "no crumb links nowhere:\n{nav}");
    let (last, before) = trail.split_last().expect("a trail has a crumb");
    assert!(last.current && last.href.is_none(), "{trail:?}");
    for c in before {
        assert!(
            c.href.as_deref().is_some_and(|h| !h.is_empty()) && !c.current,
            "every crumb but the last is a link: {trail:?}"
        );
    }
}

/// `/learn/part-1` under a gather page `/learn` titled "Learn":
/// `Home > Learn > Part 1`, the middle crumb a link to `/learn`.
#[test]
fn an_item_under_a_gather_page_links_that_page() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let learn = format!("/{m}learn");
        gather_page(app, &m, "Learn", &learn).await;
        let id = item(app, &format!("Part 1 {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{learn}/part-1")).await;

        let html = get(app, &format!("{learn}/part-1")).await;
        let trail = crumbs(&html);
        assert_eq!(
            trail,
            vec![
                crumb("Home", Some("/"), false),
                crumb("Learn", Some(&learn), false),
                crumb(&format!("Part 1 {m}"), None, true),
            ],
            "{html}"
        );
        assert_linked_but_last(&html, &trail);

        // The middle crumb's link opens the Learn page.
        let learn_page = get(app, &learn).await;
        assert_eq!(
            crumbs(&learn_page),
            vec![crumb("Home", Some("/"), false), crumb("Learn", None, true)],
            "{learn_page}"
        );
    });
}

/// `/blog/2026/post` where `/blog` is a page and `/blog/2026` is not: the
/// segment that is no page is left out.
#[test]
fn a_segment_that_is_no_page_is_left_out() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let blog = format!("/{m}blog");
        gather_page(app, &m, "Blog", &blog).await;
        let id = item(app, &format!("Post {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{blog}/2026/post")).await;

        let html = get(app, &format!("{blog}/2026/post")).await;
        let trail = crumbs(&html);
        assert_eq!(
            trail,
            vec![
                crumb("Home", Some("/"), false),
                crumb("Blog", Some(&blog), false),
                crumb(&format!("Post {m}"), None, true),
            ],
            "{html}"
        );
        assert_linked_but_last(&html, &trail);
    });
}

/// An item whose parent segment is another item's alias links that item,
/// titled by its title.
#[test]
fn an_item_under_an_item_alias_links_that_item() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let guide = format!("/{m}guide");
        let parent = item(app, &format!("Guide {m}"), true).await;
        alias(app, &format!("/item/{parent}"), &guide).await;
        let child = item(app, &format!("Chapter {m}"), true).await;
        alias(app, &format!("/item/{child}"), &format!("{guide}/chapter")).await;

        let html = get(app, &format!("{guide}/chapter")).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/"), false),
                crumb(&format!("Guide {m}"), Some(&guide), false),
                crumb(&format!("Chapter {m}"), None, true),
            ],
            "{html}"
        );
    });
}

/// An item with no alias: `Home > {title}`, and no content type label.
#[test]
fn an_item_with_no_alias_is_home_then_its_title() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let id = item(app, &format!("Plain {m}"), true).await;

        let html = get(app, &format!("/item/{id}")).await;
        let trail = crumbs(&html);
        assert_eq!(
            trail,
            vec![
                crumb("Home", Some("/"), false),
                crumb(&format!("Plain {m}"), None, true),
            ],
            "{html}"
        );
        assert_linked_but_last(&html, &trail);
    });
}

/// A gather page at `/news`: `Home > News`, News current.
#[test]
fn a_gather_page_is_home_then_its_title() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let news = format!("/{m}news");
        gather_page(app, &m, "News", &news).await;

        let html = get(app, &news).await;
        let trail = crumbs(&html);
        assert_eq!(
            trail,
            vec![crumb("Home", Some("/"), false), crumb("News", None, true),],
            "{html}"
        );
        assert_linked_but_last(&html, &trail);
    });
}

/// An unpublished item's alias is no crumb for an anonymous visitor: the
/// trail never links a page the viewer cannot open, nor names it.
#[test]
fn an_unpublished_parent_is_not_a_crumb_for_an_anonymous_visitor() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let secret = format!("/{m}secret");
        let hidden = item(app, &format!("Hidden {m}"), false).await;
        alias(app, &format!("/item/{hidden}"), &secret).await;
        let child = item(app, &format!("Visible {m}"), true).await;
        alias(app, &format!("/item/{child}"), &format!("{secret}/visible")).await;

        let html = get(app, &format!("{secret}/visible")).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/"), false),
                crumb(&format!("Visible {m}"), None, true),
            ],
            "{html}"
        );
        assert!(!html.contains(&format!("Hidden {m}")), "{html}");
    });
}

/// Under a language prefix every crumb's link carries it, Home included.
#[test]
fn crumbs_carry_the_language_prefix() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        let m = marker();
        let learn = format!("/{m}learn");
        gather_page(app, &m, "Learn", &learn).await;
        let id = item(app, &format!("Part 1 {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{learn}/part-1")).await;

        let html = get(app, &format!("/it{learn}/part-1")).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/it"), false),
                crumb("Learn", Some(&format!("/it{learn}")), false),
                crumb(&format!("Part 1 {m}"), None, true),
            ],
            "{html}"
        );
    });
}

/// A crumb title is text: markup in a parent's title is escaped.
#[test]
fn a_crumb_title_is_escaped() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let guide = format!("/{m}tags");
        let parent = item(app, &format!("<b>Bold</b> {m}"), true).await;
        alias(app, &format!("/item/{parent}"), &guide).await;
        let child = item(app, &format!("Leaf {m}"), true).await;
        alias(app, &format!("/item/{child}"), &format!("{guide}/leaf")).await;

        let html = get(app, &format!("{guide}/leaf")).await;
        let trail = crumbs(&html);
        assert_eq!(trail.len(), 3, "{html}");
        assert_eq!(trail[1].title, format!("&lt;b&gt;Bold&lt;/b&gt; {m}"));
    });
}

/// A gather's `canonical_url` with no alias to it is no page (the address
/// answers 404), so it is no crumb either.
#[test]
fn a_gather_canonical_url_without_an_alias_is_no_crumb() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let docs = format!("/{m}docs");
        gather(
            app,
            &m,
            "Docs",
            serde_json::json!({ "canonical_url": docs }),
            None,
        )
        .await;
        let id = item(app, &format!("Page {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{docs}/page")).await;

        let (status, _) = get_status(app, &docs, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "nothing serves {docs}");
        let html = get(app, &format!("{docs}/page")).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/"), false),
                crumb(&format!("Page {m}"), None, true),
            ],
            "{html}"
        );
    });
}

/// Where one parent address has an alias in two languages and none in the
/// request's own, the crumb names the page that address serves: the English
/// one, as request routing prefers, not merely the newest.
#[test]
fn a_parent_alias_in_several_languages_names_the_page_its_link_opens() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let hub = format!("/{m}hub");
        let english = item(app, &format!("Hub English {m}"), true).await;
        alias(app, &format!("/item/{english}"), &hub).await;
        let hebrew = item(app, &format!("Hub Hebrew {m}"), true).await;
        UrlAlias::create(
            &app.db,
            CreateUrlAlias {
                source: format!("/item/{hebrew}"),
                alias: hub.clone(),
                language: Some("he".to_string()),
                stage_id: Some(LIVE_STAGE_ID),
            },
        )
        .await
        .expect("create the Hebrew alias");
        // The Hebrew row is the newer one.
        sqlx::query("UPDATE url_alias SET created = created + 60 WHERE source = $1")
            .bind(format!("/item/{hebrew}"))
            .execute(&app.db)
            .await
            .expect("age the rows apart");
        let leaf = item(app, &format!("Leaf {m}"), true).await;
        alias(app, &format!("/item/{leaf}"), &format!("{hub}/leaf")).await;

        let served = get(app, &format!("/it{hub}")).await;
        assert!(served.contains(&format!("Hub English {m}")), "{served}");
        let html = get(app, &format!("/it{hub}/leaf")).await;
        assert_eq!(
            crumbs(&html)[1],
            crumb(
                &format!("Hub English {m}"),
                Some(&format!("/it{hub}")),
                false
            ),
            "{html}"
        );
    });
}

/// An item served at two aliases walks the one it was asked at, not only its
/// canonical one.
#[test]
fn an_item_at_a_secondary_alias_walks_that_alias() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let guides = format!("/{m}guides");
        let courses = format!("/{m}courses");
        gather_page(app, &format!("{m}g"), "Guides", &guides).await;
        gather_page(app, &format!("{m}c"), "Courses", &courses).await;
        let id = item(app, &format!("Start {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{guides}/start")).await;
        alias(app, &format!("/item/{id}"), &format!("{courses}/start")).await;
        sqlx::query("UPDATE url_alias SET created = created + 60 WHERE alias = $1")
            .bind(format!("{courses}/start"))
            .execute(&app.db)
            .await
            .expect("make the courses alias canonical");

        let html = get(app, &format!("{guides}/start")).await;
        assert_eq!(
            crumbs(&html)[1],
            crumb("Guides", Some(&guides), false),
            "{html}"
        );
        let html = get(app, &format!("{courses}/start")).await;
        assert_eq!(
            crumbs(&html)[1],
            crumb("Courses", Some(&courses), false),
            "{html}"
        );
    });
}

/// A parent that lives on a staged (internal) stage is a crumb for an
/// administrator, who may open it, and for nobody who may not.
#[test]
fn a_staged_parent_is_a_crumb_for_an_administrator_only() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let stage = common::create_test_stage(app, "b336crumb").await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE stage_id = $1")
                .bind(stage)
                .execute(&pool)
                .await;
            let _ = trovato_kernel::models::stage::Stage::delete(&pool, stage).await;
        });
        let section = format!("/{m}section");
        let parent = item_on(app, &format!("Section {m}"), stage).await;
        alias(app, &format!("/item/{parent}"), &section).await;
        let child = item(app, &format!("Article {m}"), true).await;
        alias(
            app,
            &format!("/item/{child}"),
            &format!("{section}/article"),
        )
        .await;
        let path = format!("{section}/article");

        let admin_cookies = app
            .create_and_login_admin(
                &format!("{m}admin"),
                "test-password-123",
                &format!("{m}admin@example.com"),
            )
            .await;
        let (status, html) = get_status(app, &path, &admin_cookies).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(
            crumbs(&html)[1],
            crumb(&format!("Section {m}"), Some(&section), false),
            "{html}"
        );
        let (status, _) = get_status(app, &section, &admin_cookies).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the administrator can open the crumb"
        );

        let html = get(app, &path).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/"), false),
                crumb(&format!("Article {m}"), None, true),
            ],
            "{html}"
        );
    });
}

/// A gather the visitor may not run is no crumb, even though the alias to it
/// resolves.
#[test]
fn a_gather_behind_a_permission_is_not_a_crumb_for_a_visitor_without_it() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let members = format!("/{m}members");
        let query_id = gather(
            app,
            &m,
            "Members",
            serde_json::json!({}),
            Some("administer site"),
        )
        .await;
        alias(app, &format!("/gather/{query_id}"), &members).await;
        let id = item(app, &format!("Notice {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{members}/notice")).await;

        let html = get(app, &format!("{members}/notice")).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/"), false),
                crumb(&format!("Notice {m}"), None, true),
            ],
            "{html}"
        );
    });
}

/// An aliased item reached at `/item/{uuid}` has the trail of its alias.
#[test]
fn an_aliased_item_at_its_source_path_has_its_alias_trail() {
    run_test(async {
        let app = shared_app().await;
        let m = marker();
        let learn = format!("/{m}learn");
        gather_page(app, &m, "Learn", &learn).await;
        let id = item(app, &format!("Part 2 {m}"), true).await;
        alias(app, &format!("/item/{id}"), &format!("{learn}/part-2")).await;

        let html = get(app, &format!("/item/{id}")).await;
        assert_eq!(
            crumbs(&html),
            vec![
                crumb("Home", Some("/"), false),
                crumb("Learn", Some(&learn), false),
                crumb(&format!("Part 2 {m}"), None, true),
            ],
            "{html}"
        );
    });
}

/// Under a language prefix an item parent is still found, and is titled by
/// its translation when it has one.
#[test]
fn an_item_parent_under_a_language_prefix_uses_its_translated_title() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        let m = marker();
        let guide = format!("/{m}guida");
        let parent = item(app, &format!("Guide {m}"), true).await;
        alias(app, &format!("/item/{parent}"), &guide).await;
        let child = item(app, &format!("Chapter {m}"), true).await;
        alias(app, &format!("/item/{child}"), &format!("{guide}/capitolo")).await;

        let path = format!("/it{guide}/capitolo");
        let html = get(app, &path).await;
        assert_eq!(
            crumbs(&html)[1],
            crumb(&format!("Guide {m}"), Some(&format!("/it{guide}")), false),
            "{html}"
        );

        sqlx::query(
            "INSERT INTO item_translation (item_id, language, title, fields) \
             VALUES ($1, 'it', $2, '{}'::jsonb)",
        )
        .bind(parent)
        .bind(format!("Guida {m}"))
        .execute(&app.db)
        .await
        .expect("translate the parent");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_translation WHERE item_id = $1")
                .bind(parent)
                .execute(&pool)
                .await;
        });
        let html = get(app, &path).await;
        assert_eq!(crumbs(&html)[1].title, format!("Guida {m}"), "{html}");
    });
}
