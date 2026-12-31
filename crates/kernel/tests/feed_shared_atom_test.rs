#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B427: feeds whose RSS paths derive the same Atom path.
//!
//! An RSS path's Atom sibling is derived (`/blog/feed` and `/blog/feed.xml`
//! both give `/blog/feed.atom`). The router used to treat a taken Atom sibling
//! as a taken feed and drop the whole declaration, RSS path included, and it
//! walked the gathers in registry order, which changes between starts: a
//! migrated site answered `/blog/feed` or `/blog/feed.xml` at random per start.
//!
//! What is pinned here:
//!
//! - every declared RSS path is served, whatever order the gathers come in;
//! - a shared Atom path is served by the same gather in every order, and a
//!   feed never advertises an Atom URL it does not serve;
//! - two feeds on one RSS path serve the same one in every order, with a
//!   warning naming both gathers;
//! - saving or importing a gather whose feed path or derived Atom path is
//!   another gather's is refused, naming that gather and the path;
//! - argument feeds keep working.
//!
//! Every path carries a per-test prefix: the gathers are registered in the
//! shared database, and a fixed `/blog/feed.xml` would collide with the stock
//! blog gather in every other test binary that starts meanwhile.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for, user_holding};
use serde_json::{Value, json};
use tower::ServiceExt;
use trovato_kernel::config_storage::yaml::{ConfigImportFailed, import_config};
use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage, DirectConfigStorage};
use trovato_kernel::gather::types::{
    GatherQuery, QueryDefinition, QueryDisplay, QuerySort, SortDirection,
};
use trovato_kernel::routes::feed::{FeedLink, build_feed_router, feed_links};
use uuid::Uuid;

/// A unique, short stamp for one test's paths and ids.
fn stamp() -> String {
    let s = Uuid::now_v7().simple().to_string();
    s[s.len() - 12..].to_string()
}

/// A gather over items, newest first, whose feed is `feed` (the JSON a
/// `gather_query.display.feed` holds) titled `title`.
fn gather(query_id: &str, title: &str, feed: Value) -> GatherQuery {
    let mut feed = feed;
    feed["title"] = json!(title);
    GatherQuery {
        query_id: query_id.to_string(),
        label: title.to_string(),
        description: Some(format!("{title} description")),
        definition: QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(format!("b427_none_{query_id}").replace(['.', '-'], "_")),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "created".to_string(),
                direction: SortDirection::Desc,
                nulls: None,
            }],
            ..Default::default()
        },
        display: QueryDisplay {
            items_per_page: Some(10),
            feed: Some(serde_json::from_value(feed).expect("feed config")),
            ..Default::default()
        },
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

/// Register `queries` with the gather service, where the feed handler finds
/// them, and remove them when the test ends.
async fn register(app: &'static TestApp, queries: &[&GatherQuery]) {
    for query in queries {
        let id = query.query_id.clone();
        defer_cleanup(move || async move {
            app.state.gather().delete_query(&id).await.ok();
        });
        app.state
            .gather()
            .register_query((*query).clone())
            .await
            .expect("register gather query");
    }
}

/// The feed router built from `queries` in the order given, the way `main`
/// builds it at startup, wrapped in the session layer the handler needs.
async fn router(app: &TestApp, queries: &[GatherQuery]) -> axum::Router {
    let session_layer = trovato_kernel::session::create_session_layer(
        &trovato_test_utils::env::redis_url(),
        tower_sessions::cookie::SameSite::Strict,
        trovato_kernel::session::CookieSecure::Always,
    )
    .await
    .expect("create session layer");
    build_feed_router(queries)
        .with_state(app.state.clone())
        .layer(session_layer)
}

/// GET `path` through `router`: the status and the body.
async fn fetch(router: &axum::Router, path: &str) -> (StatusCode, String) {
    let response = router
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .expect("serve feed");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The feed title a served document carries, RSS or Atom.
fn title_of(body: &str) -> String {
    let feed = feed_rs::parser::parse(body.as_bytes())
        .unwrap_or_else(|e| panic!("the document parses ({e}): {body}"));
    feed.title.map(|t| t.content).unwrap_or_default()
}

/// The path of an absolute URL a document carries.
fn path_of(url: &str) -> String {
    url::Url::parse(url)
        .unwrap_or_else(|e| panic!("{url} is an absolute URL: {e}"))
        .path()
        .to_string()
}

/// The `href` of the first `<{tag} ... rel="self" ... href="...">` in `body`.
fn self_href(body: &str, tag: &str) -> String {
    let mut rest = body;
    while let Some(at) = rest.find(&format!("<{tag} ")) {
        let end = at + rest[at..].find('>').expect("tag closes");
        let element = &rest[at..end];
        if element.contains("rel=\"self\"") {
            let start = element.find("href=\"").expect("an href") + 6;
            let stop = start + element[start..].find('"').expect("href closes");
            return element[start..stop].to_string();
        }
        rest = &rest[end..];
    }
    panic!("no <{tag} rel=\"self\"> in {body}");
}

/// Delete the test user `id` when the test ends.
fn forget_user(app: &'static TestApp, id: Uuid) {
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await;
    });
}

/// Both orders of two gathers.
fn both_orders(a: &GatherQuery, b: &GatherQuery) -> [Vec<GatherQuery>; 2] {
    [vec![a.clone(), b.clone()], vec![b.clone(), a.clone()]]
}

/// A `MakeWriter` keeping everything logged.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Build the feed router from `queries` and return what building it logged.
fn logged_while_building(queries: &[GatherQuery]) -> String {
    common::scoped_subscribers_see_every_callsite();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let _router: axum::Router<trovato_kernel::state::AppState> = build_feed_router(queries);
    });
    String::from_utf8(captured.0.lock().unwrap().clone()).unwrap()
}

// -----------------------------------------------------------------------------
// Serving
// -----------------------------------------------------------------------------

/// Two gathers, feeds at `/blog/feed` and `/blog/feed.xml`: both RSS paths
/// answer with their own feed in either order, and `/blog/feed.atom` is served
/// by the same gather in both.
#[test]
fn two_gathers_sharing_an_atom_path_both_serve_rss_and_one_atom_in_every_order() {
    run_test(async {
        let app = shared_app().await;
        let s = stamp();
        let base = format!("/b427{s}/blog");
        let a = gather(
            &format!("b427.share_a_{s}"),
            "Feed A",
            json!({ "path": format!("{base}/feed") }),
        );
        let b = gather(
            &format!("b427.share_b_{s}"),
            "Feed B",
            json!({ "path": format!("{base}/feed.xml") }),
        );
        register(app, &[&a, &b]).await;

        let mut atom_titles = Vec::new();
        for queries in both_orders(&a, &b) {
            let order: Vec<&str> = queries.iter().map(|q| q.query_id.as_str()).collect();
            let router = router(app, &queries).await;

            let (status, body) = fetch(&router, &format!("{base}/feed")).await;
            assert_eq!(status, StatusCode::OK, "{order:?}: /feed: {body}");
            assert_eq!(title_of(&body), "Feed A", "{order:?}: /feed is A's own");

            let (status, body) = fetch(&router, &format!("{base}/feed.xml")).await;
            assert_eq!(status, StatusCode::OK, "{order:?}: /feed.xml: {body}");
            assert_eq!(title_of(&body), "Feed B", "{order:?}: /feed.xml is B's own");

            let (status, body) = fetch(&router, &format!("{base}/feed.atom")).await;
            assert_eq!(status, StatusCode::OK, "{order:?}: /feed.atom: {body}");
            atom_titles.push(title_of(&body));
        }
        assert_eq!(
            atom_titles[0], atom_titles[1],
            "the shared Atom path is served by the same gather in both orders"
        );
    });
}

/// One gather declaring `path: /blog/feed` and `paths: [/blog/feed.xml]`: both
/// RSS paths and `/blog/feed.atom` answer, all the same feed.
#[test]
fn one_gather_whose_paths_share_an_atom_path_serves_all_three() {
    run_test(async {
        let app = shared_app().await;
        let s = stamp();
        let base = format!("/b427{s}/blog");
        let q = gather(
            &format!("b427.own_{s}"),
            "Own Feed",
            json!({ "path": format!("{base}/feed"), "paths": [format!("{base}/feed.xml")] }),
        );
        register(app, &[&q]).await;
        let router = router(app, std::slice::from_ref(&q)).await;

        for path in ["feed", "feed.xml", "feed.atom"] {
            let (status, body) = fetch(&router, &format!("{base}/{path}")).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(title_of(&body), "Own Feed", "{path} is the gather's feed");
        }
    });
}

/// The Atom document's self link, the RSS `atom:link`, and every
/// `<link rel="alternate">` the site advertises point at a document that is
/// served, and an advertised Atom URL is the same feed as the RSS beside it.
#[test]
fn no_feed_advertises_an_atom_url_it_does_not_serve() {
    run_test(async {
        let app = shared_app().await;
        let s = stamp();
        let base = format!("/b427{s}/blog");
        let a = gather(
            &format!("b427.adv_a_{s}"),
            "Adv A",
            json!({ "path": format!("{base}/feed") }),
        );
        let b = gather(
            &format!("b427.adv_b_{s}"),
            "Adv B",
            json!({ "path": format!("{base}/feed.xml") }),
        );
        let own = gather(
            &format!("b427.adv_own_{s}"),
            "Adv Own",
            json!({ "path": format!("{base}/own"), "paths": [format!("{base}/own.rss")] }),
        );
        register(app, &[&a, &b, &own]).await;

        for queries in both_orders(&a, &b) {
            let mut queries = queries;
            queries.push(own.clone());
            let order: Vec<&str> = queries.iter().map(|q| q.query_id.as_str()).collect();
            let router = router(app, &queries).await;

            let links: Vec<FeedLink> = feed_links(&queries);
            let rss: Vec<&str> = links.iter().map(|l| l.path.as_str()).collect();
            for path in ["feed", "feed.xml", "own", "own.rss"] {
                assert!(
                    rss.contains(&format!("{base}/{path}").as_str()),
                    "{order:?}: {path} is advertised: {links:?}"
                );
            }

            for link in &links {
                let (status, body) = fetch(&router, &link.path).await;
                assert_eq!(status, StatusCode::OK, "{order:?}: {link:?}: {body}");
                assert_eq!(title_of(&body), link.title, "{order:?}: {link:?}");
                // The RSS `atom:link rel="self"` is the document's own URL.
                let rss_self = path_of(&self_href(&body, "atom:link"));
                assert_eq!(rss_self, link.path, "{order:?}: RSS self link");

                if link.atom_path.is_empty() {
                    continue;
                }
                let (status, atom) = fetch(&router, &link.atom_path).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{order:?}: {link:?} advertises an Atom URL that is not served"
                );
                assert_eq!(
                    title_of(&atom),
                    link.title,
                    "{order:?}: {link:?} advertises another feed's Atom document"
                );
                let atom_self = path_of(&self_href(&atom, "link"));
                assert_eq!(atom_self, link.atom_path, "{order:?}: Atom self link");
            }

            // The pair that only collides on its Atom path: exactly one of them
            // advertises it.
            let advertising: Vec<&FeedLink> = links
                .iter()
                .filter(|l| l.atom_path == format!("{base}/feed.atom"))
                .collect();
            assert_eq!(advertising.len(), 1, "{order:?}: {links:?}");
        }
    });
}

/// Two feeds on one RSS path: exactly one is served, the same one in both
/// orders, and the skip is logged naming both gathers.
#[test]
fn two_feeds_on_one_rss_path_serve_the_same_one_in_every_order_with_a_warning() {
    run_test(async {
        let app = shared_app().await;
        let s = stamp();
        let path = format!("/b427{s}/same/feed.xml");
        let a = gather(
            &format!("b427.same_a_{s}"),
            "Same A",
            json!({ "path": path }),
        );
        let b = gather(
            &format!("b427.same_b_{s}"),
            "Same B",
            json!({ "path": path }),
        );
        register(app, &[&a, &b]).await;

        let mut served = Vec::new();
        for queries in both_orders(&a, &b) {
            let order: Vec<&str> = queries.iter().map(|q| q.query_id.as_str()).collect();
            let router = router(app, &queries).await;
            let (status, body) = fetch(&router, &path).await;
            assert_eq!(status, StatusCode::OK, "{order:?}: {body}");
            served.push(title_of(&body));

            let logged = logged_while_building(&queries);
            let warning = logged
                .lines()
                .find(|line| line.contains("WARN") && line.contains(&path))
                .unwrap_or_else(|| panic!("{order:?}: a warning names the path: {logged}"));
            assert!(
                warning.contains(&a.query_id) && warning.contains(&b.query_id),
                "{order:?}: the warning names both gathers: {warning}"
            );
        }
        assert_eq!(served[0], served[1], "the same feed in both orders");
    });
}

/// An argument feed (`/blog/author/{user}/feed.xml`) beside a pair sharing an
/// Atom path: still served in both formats, and still advertised with its
/// Atom sibling on its own page.
#[test]
fn argument_feeds_keep_their_behaviour() {
    run_test(async {
        let app = shared_app().await;
        let s = stamp();
        let base = format!("/b427{s}/blog");
        let (user_id, _) = user_holding(app, &format!("b427arg{s}"), &[]).await;
        forget_user(app, user_id);
        let name: String = sqlx::query_scalar(
            "SELECT name FROM users WHERE name LIKE $1 ORDER BY created DESC LIMIT 1",
        )
        .bind(format!("b427arg{s}%"))
        .fetch_one(&app.db)
        .await
        .expect("the test user exists");

        let mut arg = gather(
            &format!("b427.arg_{s}"),
            "Arg Feed",
            json!({
                "path": format!("{base}/feed"),
                "paths": [format!("{base}/author/{{user}}/feed.xml")],
            }),
        );
        arg.display.routes = serde_json::from_value(json!([
            {"path": format!("{base}/author/{{user}}"), "params": [{"segment": "user", "param": "author", "user": true}]},
        ]))
        .unwrap();
        let other = gather(
            &format!("b427.arg_other_{s}"),
            "Arg Other",
            json!({ "path": format!("{base}/feed.xml") }),
        );
        register(app, &[&arg, &other]).await;

        for queries in both_orders(&arg, &other) {
            let order: Vec<&str> = queries.iter().map(|q| q.query_id.as_str()).collect();
            let router = router(app, &queries).await;
            for ext in ["xml", "atom"] {
                let path = format!("{base}/author/{name}/feed.{ext}");
                let (status, body) = fetch(&router, &path).await;
                assert_eq!(status, StatusCode::OK, "{order:?}: {path}: {body}");
                assert_eq!(title_of(&body), format!("Arg Feed: {name}"), "{order:?}");
            }
            let (status, _) = fetch(&router, &format!("{base}/author/nobody{s}/feed.xml")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{order:?}: unknown author");
        }

        let segments = std::collections::HashMap::from([("user".to_string(), name.clone())]);
        assert_eq!(
            trovato_kernel::routes::feed::argument_feed_links(&arg, &segments),
            vec![FeedLink {
                path: format!("{base}/author/{name}/feed.xml"),
                atom_path: format!("{base}/author/{name}/feed.atom"),
                title: format!("Arg Feed: {name}"),
            }]
        );
    });
}

// -----------------------------------------------------------------------------
// Saving through the admin form
// -----------------------------------------------------------------------------

async fn body_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn admin_get(app: &TestApp, cookies: &str, path: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", test_ip_for("b427feed"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    body_of(response).await
}

/// Post the query editor at `form_path` to `action` with `query`'s definition
/// and display: the status and the body.
async fn post_editor(
    app: &TestApp,
    cookies: &str,
    form_path: &str,
    action: &str,
    query: &GatherQuery,
) -> (StatusCode, String) {
    let form = admin_get(app, cookies, form_path).await;
    let body = format!(
        "{}&query_id={}&label=B427&description=&definition_json={}&display_json={}",
        common::form_fields(&form, "gather-form"),
        urlencoding::encode(&query.query_id),
        urlencoding::encode(&serde_json::to_string(&query.definition).unwrap()),
        urlencoding::encode(&serde_json::to_string(&query.display).unwrap()),
    );
    let response = app
        .request_with_cookies(
            Request::post(action)
                .header(
                    axum::http::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .header("x-forwarded-for", test_ip_for("b427feed"))
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_of(response).await)
}

/// Create a gather through the admin form.
async fn create_via_form(
    app: &TestApp,
    cookies: &str,
    query: &GatherQuery,
) -> (StatusCode, String) {
    post_editor(
        app,
        cookies,
        "/admin/gather/create",
        "/admin/gather/create",
        query,
    )
    .await
}

/// Save an existing gather through the admin form.
async fn save_via_form(app: &TestApp, cookies: &str, query: &GatherQuery) -> (StatusCode, String) {
    let id = &query.query_id;
    post_editor(
        app,
        cookies,
        &format!("/admin/gather/{id}/edit"),
        &format!("/admin/gather/{id}/save"),
        query,
    )
    .await
}

/// Whether the refusal page names `text`, as written or HTML escaped.
fn names(page: &str, text: &str) -> bool {
    page.contains(text) || page.contains(&text.replace('/', "&#x2F;"))
}

/// Creating or saving a gather whose feed RSS path, or derived Atom path, is
/// another gather's is refused, naming that gather and the path; a gather
/// whose own paths share an Atom sibling is accepted.
#[test]
fn the_admin_form_refuses_a_feed_path_another_gather_serves() {
    run_test(async {
        let app = shared_app().await;
        let (user_id, cookies) = user_holding(app, "b427form", &["administer site"]).await;
        forget_user(app, user_id);
        let s = stamp();
        let base = format!("/b427{s}/blog");

        let existing = gather(
            &format!("b427.form_existing_{s}"),
            "Existing",
            json!({ "path": format!("{base}/feed") }),
        );
        register(app, &[&existing]).await;

        // Same RSS path, and an RSS path whose Atom sibling is the existing
        // feed's: both refused on create.
        for (n, path) in [format!("{base}/feed"), format!("{base}/feed.xml")]
            .iter()
            .enumerate()
        {
            let new = gather(
                &format!("b427.form_new{n}_{s}"),
                "New",
                json!({ "path": path }),
            );
            let id = new.query_id.clone();
            defer_cleanup(move || async move {
                app.state.gather().delete_query(&id).await.ok();
            });
            let (status, page) = create_via_form(app, &cookies, &new).await;
            assert_ne!(status, StatusCode::SEE_OTHER, "{path} must be refused");
            assert!(
                app.state.gather().get_query(&new.query_id).is_none(),
                "{path}: nothing stored"
            );
            assert!(
                names(&page, &existing.query_id),
                "{path}: the refusal names the other gather: {page}"
            );
            let clashing = if path.ends_with(".xml") {
                format!("{base}/feed.atom")
            } else {
                path.clone()
            };
            assert!(
                names(&page, &clashing),
                "{path}: the refusal names the path {clashing}: {page}"
            );
        }

        // An existing gather edited onto the taken Atom path is refused too.
        let other = gather(
            &format!("b427.form_other_{s}"),
            "Other",
            json!({ "path": format!("{base}/other.xml") }),
        );
        register(app, &[&other]).await;
        let mut moved = other.clone();
        moved.display.feed.as_mut().unwrap().path = format!("{base}/feed.rss");
        let (status, page) = save_via_form(app, &cookies, &moved).await;
        assert_ne!(status, StatusCode::SEE_OTHER, "the edit must be refused");
        assert!(names(&page, &existing.query_id), "{page}");
        assert!(names(&page, &format!("{base}/feed.atom")), "{page}");
        assert_eq!(
            app.state
                .gather()
                .get_query(&other.query_id)
                .unwrap()
                .display
                .feed
                .unwrap()
                .path,
            format!("{base}/other.xml"),
            "the refused edit is not stored"
        );

        // A gather whose own paths share an Atom sibling is accepted.
        let own = gather(
            &format!("b427.form_own_{s}"),
            "Own",
            json!({ "path": format!("{base}/own"), "paths": [format!("{base}/own.xml")] }),
        );
        let id = own.query_id.clone();
        defer_cleanup(move || async move {
            app.state.gather().delete_query(&id).await.ok();
        });
        let (status, page) = create_via_form(app, &cookies, &own).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "accepted: {page}");
        let (status, page) = save_via_form(app, &cookies, &own).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "saved again: {page}");
    });
}

// -----------------------------------------------------------------------------
// Importing
// -----------------------------------------------------------------------------

/// A database for one import test, dropped when the test ends.
async fn scratch_db(label: &str) -> trovato_test_utils::ScratchDb {
    let db = trovato_test_utils::ScratchDb::create(&format!("b427_{label}")).await;
    trovato_kernel::db::run_migrations(db.pool())
        .await
        .expect("migrate the scratch database");
    db
}

/// A directory of config files, removed on drop.
struct ConfigDir(PathBuf);

impl ConfigDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("trovato_b427_{label}_{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn gather(&self, query_id: &str, feed: Value) -> String {
        let filename = format!("gather_query.{query_id}.yml");
        let yaml = serde_yml::to_string(&json!({
            "query_id": query_id,
            "label": query_id,
            "definition": { "base_table": "item" },
            "display": { "feed": feed },
            "plugin": "core",
        }))
        .unwrap();
        std::fs::write(self.0.join(&filename), yaml).unwrap();
        filename
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `trovato config import` of a gather whose feed RSS path or derived Atom
/// path is another gather's (stored, or in the same set) is refused, naming
/// that gather and the path, and writes nothing; one whose own paths share an
/// Atom sibling imports.
#[test]
fn import_refuses_a_feed_path_another_gather_serves() {
    run_test(async {
        let db = scratch_db("import").await;
        let storage = DirectConfigStorage::new(db.pool().clone());
        let stored = GatherQuery {
            query_id: "stored_blog".to_string(),
            label: "Stored".to_string(),
            description: None,
            definition: QueryDefinition {
                base_table: "item".to_string(),
                ..Default::default()
            },
            display: QueryDisplay {
                feed: Some(serde_json::from_value(json!({ "path": "/blog/feed" })).unwrap()),
                ..Default::default()
            },
            plugin: "core".to_string(),
            created: 0,
            changed: 0,
        };
        storage
            .save(&ConfigEntity::GatherQuery(Box::new(stored)))
            .await
            .expect("store the existing gather");

        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM gather_query")
                .fetch_one(db.pool())
                .await
                .unwrap()
        };
        let before = count().await;

        // Against a stored gather: the same RSS path, and a shared Atom path.
        for (path, clashing) in [
            ("/blog/feed", "/blog/feed"),
            ("/blog/feed.xml", "/blog/feed.atom"),
        ] {
            let dir = ConfigDir::new("stored");
            let filename = dir.gather("imported_blog", json!({ "path": path }));
            let err = import_config(&storage, db.pool(), dir.path(), false)
                .await
                .expect_err("a colliding feed path must fail the import");
            let failed = err
                .downcast_ref::<ConfigImportFailed>()
                .unwrap_or_else(|| panic!("{path}: {err:#}"));
            assert_eq!(failed.imported_total(), 0, "{path}: nothing written");
            assert!(
                failed.failures.iter().any(|f| f.filename == filename
                    && f.error.contains("stored_blog")
                    && f.error.contains(clashing)),
                "{path}: names stored_blog and {clashing}: {:#?}",
                failed.failures
            );
            assert_eq!(count().await, before, "{path}: no gather written");
        }

        // Two gathers in one set sharing an Atom path.
        let dir = ConfigDir::new("set");
        dir.gather("set_a", json!({ "path": "/news/feed" }));
        dir.gather("set_b", json!({ "path": "/news/feed.xml" }));
        let err = import_config(&storage, db.pool(), dir.path(), false)
            .await
            .expect_err("two gathers sharing an Atom path must fail the import");
        let failed = err.downcast_ref::<ConfigImportFailed>().unwrap();
        assert_eq!(failed.imported_total(), 0);
        assert!(
            failed
                .failures
                .iter()
                .any(|f| f.error.contains("/news/feed.atom")
                    && (f.error.contains("set_a") || f.error.contains("set_b"))),
            "{:#?}",
            failed.failures
        );
        assert_eq!(count().await, before, "no gather written");

        // One gather whose own paths share an Atom sibling imports; so does a
        // re-import of the stored gather itself.
        let dir = ConfigDir::new("own");
        dir.gather(
            "own_feed",
            json!({ "path": "/own/feed", "paths": ["/own/feed.xml"] }),
        );
        dir.gather("stored_blog", json!({ "path": "/blog/feed" }));
        import_config(&storage, db.pool(), dir.path(), false)
            .await
            .expect("a gather whose own paths share an Atom path imports");
        assert_eq!(count().await, before + 1);

        drop(db);
    });
}
