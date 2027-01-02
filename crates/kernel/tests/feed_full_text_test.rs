#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B664: feeds carry the full text by default.
//!
//! A feed that does not say otherwise carries each post in full, RSS and Atom
//! alike; `full_content: false` keeps the summary alone, and that choice is
//! written wherever a gather is saved, so it survives a save and a reopen.
//! An entry gets its item's type, fields and text format whatever columns the
//! gather lists, and nothing the fetching visitor may not see on the site
//! reaches the feed: not a field they may not view, not an unpublished item,
//! not an item of a private group.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for, user_holding};
use serde_json::{Value, json};
use tower::ServiceExt;
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::gather::types::GatherQuery;
use trovato_kernel::group::{GroupContentType, GroupType, GroupVisibility};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The body every post here carries: markup the text format keeps, a link
/// and an image relative to the site, and a code block.
const BODY: &str = "<p>The <strong>whole</strong> post, past any summary cut. \
    It goes on <a href=\"/about\">about the site</a> and <a href=\"#later\">further down</a>.</p>\
    <p><img src=\"/files/b664/harbour.png\" alt=\"The harbour\"></p>\
    <pre><code>let answer = 42;</code></pre>";

/// What only a visitor who may see the post's private field may read.
const PRIVATE_MARKER: &str = "zqb664privatefield";
/// What only a visitor who may see an unpublished post may read.
const UNPUBLISHED_MARKER: &str = "zqb664unpublished";
/// What only a member of the private group may read.
const GROUPED_MARKER: &str = "zqb664grouped";

/// One test's own names, and the cleanup of everything carrying them.
struct Fixture {
    app: &'static TestApp,
    sfx: String,
}

impl Fixture {
    async fn new() -> Self {
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string()[20..].to_string();
        let (db, groups) = (app.db.clone(), app.state.groups().clone());
        let like = format!("b664%{sfx}");
        let types = std::sync::Arc::clone(app.state.content_types());
        defer_cleanup(move || async move {
            let group_types: Vec<String> = sqlx::query_scalar(
                "SELECT machine_name FROM group_type WHERE machine_name LIKE $1",
            )
            .bind(&like)
            .fetch_all(&db)
            .await
            .expect("the group types");
            for t in group_types {
                groups.delete_type(&t).await.ok();
            }
            for sql in [
                "DELETE FROM site_gather_query WHERE query_id LIKE $1",
                "DELETE FROM group_relationship WHERE group_id IN \
                 (SELECT id FROM item WHERE type LIKE $1)",
                "DELETE FROM group_relationship WHERE item_id IN \
                 (SELECT id FROM item WHERE type LIKE $1)",
                "DELETE FROM group_stats WHERE group_id IN \
                 (SELECT id FROM item WHERE type LIKE $1)",
            ] {
                sqlx::query(sql).bind(&like).execute(&db).await.ok();
            }
            let items: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type LIKE $1")
                .bind(&like)
                .fetch_all(&db)
                .await
                .unwrap_or_default();
            for id in items {
                sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(id)
                    .execute(&db)
                    .await
                    .ok();
            }
            let names: Vec<String> =
                sqlx::query_scalar("SELECT type FROM item_type WHERE type LIKE $1")
                    .bind(&like)
                    .fetch_all(&db)
                    .await
                    .unwrap_or_default();
            for name in names {
                common::remove_type(&db, &name).await.ok();
            }
            sqlx::query("DELETE FROM users WHERE name LIKE $1")
                .bind(&like)
                .execute(&db)
                .await
                .ok();
            types.reload_from_db().await.ok();
        });
        Self { app, sfx }
    }

    fn name(&self, what: &str) -> String {
        format!("b664{what}{}", self.sfx)
    }

    /// A content type of this test's own: a `body`, as an imported site's
    /// posts have, and `field_private`, which only a role nobody here holds
    /// may view.
    async fn post_type(&self, what: &str) -> String {
        self.post_type_limiting(what, "field_private").await
    }

    /// [`Self::post_type`], with `limited` the field only a role nobody here
    /// holds may view.
    async fn post_type_limiting(&self, what: &str, limited: &str) -> String {
        let name = self.name(what);
        let fields = vec![
            FieldDefinition::new("body", FieldType::TextLong).label("Body"),
            FieldDefinition::new("field_private", FieldType::TextLong).label("Private"),
        ];
        let types = self.app.state.content_types();
        types
            .create(&name, "B664 post", None, json!({ "fields": fields }))
            .await
            .expect("create the type");
        types
            .set_field_limits(
                &name,
                &[(
                    limited.to_string(),
                    FieldLimits {
                        view: true,
                        edit: false,
                    },
                )],
            )
            .await
            .expect("limit the private field");
        name
    }

    /// A post of `item_type`, created at `created`, by `author`.
    async fn post(
        &self,
        item_type: &str,
        title: &str,
        status: i16,
        created: i64,
        author: Uuid,
        body: &str,
    ) -> Uuid {
        let id = self
            .app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: format!("{title} {}", self.sfx),
                    author_id: author,
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({
                        "body": { "value": body, "format": "filtered_html" },
                        "field_private": { "value": format!("<p>{PRIVATE_MARKER}</p>"), "format": "filtered_html" },
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("b664".to_string()),
                },
                &admin(),
            )
            .await
            .expect("create the post")
            .id;
        sqlx::query("UPDATE item SET created = $2, changed = $2 WHERE id = $1")
            .bind(id)
            .bind(created)
            .execute(&self.app.db)
            .await
            .expect("date the post");
        self.app.state.items().invalidate(id);
        id
    }

    /// A gather of `types`, newest first, of this test's posts alone, with a
    /// feed declared as `feed`. `listed` lists its columns the way a site
    /// builder does: id, title, created, and the body's value labelled
    /// `body`.
    fn gather(&self, what: &str, types: &[&str], listed: bool, feed: Value) -> GatherQuery {
        let mut filters = vec![json!({
            "field": "title", "operator": "contains", "value": self.sfx
        })];
        let item_type = match types {
            [one] => Some(one.to_string()),
            many => {
                filters.push(json!({ "field": "type", "operator": "in", "value": many }));
                None
            }
        };
        let fields = if listed {
            json!([
                { "field_name": "id" },
                { "field_name": "title" },
                { "field_name": "created" },
                { "field_name": "fields.body.value", "label": "body" },
            ])
        } else {
            json!([])
        };
        serde_json::from_value(json!({
            "query_id": self.name(what),
            "label": "B664 feed",
            "description": "Posts, in full",
            "definition": {
                "base_table": "item",
                "item_type": item_type,
                "fields": fields,
                "filters": filters,
                "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
            },
            "display": { "format": "list", "items_per_page": 10, "feed": feed },
            "plugin": "core"
        }))
        .expect("the gather")
    }

    /// A feed declaration at this test's own path for `what`, with
    /// `full_content` as given, or without it.
    fn feed(&self, what: &str, full_content: Option<bool>) -> (String, Value) {
        let path = format!("/rss/{}.xml", self.name(what));
        let mut feed = json!({ "path": path, "title": "B664 feed", "items": 20 });
        if let Some(full) = full_content {
            feed["full_content"] = json!(full);
        }
        (path, feed)
    }

    async fn register(&self, query: &GatherQuery) {
        self.app
            .state
            .gather()
            .register_query(query.clone())
            .await
            .expect("register the gather");
    }

    fn site_url(&self) -> String {
        self.app
            .state
            .runtime()
            .site_url
            .trim_end_matches('/')
            .to_string()
    }
}

/// Fetch `path` from the feed router `main` builds from `query`, as an
/// anonymous visitor, with `headers`.
async fn fetch_with(
    app: &TestApp,
    query: &GatherQuery,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let session_layer = trovato_kernel::session::create_session_layer(
        &trovato_test_utils::env::redis_url(),
        tower_sessions::cookie::SameSite::Strict,
        trovato_kernel::session::CookieSecure::Always,
    )
    .await
    .expect("create session layer");
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = trovato_kernel::routes::feed::build_feed_router(std::slice::from_ref(query))
        .with_state(app.state.clone())
        .layer(session_layer)
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .expect("serve the feed");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read the feed");
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// The RSS and the Atom document of the feed at `path`, each checked to be
/// served and to parse.
async fn both(app: &TestApp, query: &GatherQuery, path: &str) -> [(String, String); 2] {
    let atom = format!("{}.atom", path.trim_end_matches(".xml"));
    let mut out = Vec::new();
    for fetched in [path.to_string(), atom] {
        let (status, _, body) = fetch_with(app, query, &fetched, &[]).await;
        assert_eq!(status, StatusCode::OK, "{fetched}: {body}");
        feed_rs::parser::parse(body.as_bytes())
            .unwrap_or_else(|e| panic!("{fetched} must parse: {e}\n{body}"));
        out.push((fetched, body));
    }
    out.try_into().unwrap()
}

/// What a reader shows of each entry of `body`: its summary and, when it has
/// one, its content, by title, as a feed parser reads them.
fn entries(body: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let feed = feed_rs::parser::parse(body.as_bytes()).expect("the feed parses");
    feed.entries
        .into_iter()
        .map(|entry| {
            (
                entry.title.map(|t| t.content).unwrap_or_default(),
                entry.summary.map(|s| s.content),
                entry.content.and_then(|c| c.body),
            )
        })
        .collect()
}

/// The checks a full entry passes: the body's own markup, drawn through its
/// text format, with every address in it absolute.
fn assert_full(where_: &str, content: Option<&str>, site_url: &str) {
    let content = content.unwrap_or_else(|| panic!("{where_}: no content"));
    assert!(
        content.contains("<strong>whole</strong>"),
        "{where_}: the body as the item page draws it: {content}"
    );
    assert!(
        content.contains(&format!("href=\"{site_url}/about\"")),
        "{where_}: a link inside the post is absolute: {content}"
    );
    assert!(
        content.contains(&format!("src=\"{site_url}/files/b664/harbour.png\"")),
        "{where_}: an image inside the post is absolute: {content}"
    );
    assert!(
        !content.contains("href=\"/") && !content.contains("src=\"/"),
        "{where_}: nothing relative to the site is left: {content}"
    );
    assert!(content.contains("let answer = 42;"), "{where_}: {content}");
}

/// B664, problem 1: a feed without the setting carries the full text, RSS and
/// Atom alike; `true` does too, and `false` keeps the summary alone. Every
/// entry carries its summary either way.
#[test]
fn a_feed_carries_the_full_text_unless_it_says_false() {
    run_test(async {
        let fix = Fixture::new().await;
        let post_type = fix.post_type("t").await;
        let created = chrono::Utc::now().timestamp();
        fix.post(&post_type, "Full post", 1, created, Uuid::nil(), BODY)
            .await;

        for (what, setting, full) in [
            ("absent", None, true),
            ("true", Some(true), true),
            ("false", Some(false), false),
        ] {
            let (path, feed) = fix.feed(what, setting);
            let query = fix.gather(what, &[&post_type], false, feed);
            fix.register(&query).await;
            for (fetched, body) in both(fix.app, &query, &path).await {
                let found = entries(&body);
                assert_eq!(found.len(), 1, "{fetched}: {body}");
                let (_, summary, content) = &found[0];
                assert!(
                    summary
                        .as_deref()
                        .is_some_and(|s| s.contains("The whole post")),
                    "{what} {fetched}: the summary is always there: {body}"
                );
                if full {
                    assert_full(
                        &format!("{what} {fetched}"),
                        content.as_deref(),
                        &fix.site_url(),
                    );
                } else {
                    assert!(
                        content.is_none(),
                        "{what} {fetched}: the summary alone: {body}"
                    );
                }
            }
        }
    });
}

/// A post that is only a photograph has no text, and its feed entry still
/// carries it, RSS and Atom alike, with the image's address absolute.
#[test]
fn a_post_of_only_an_image_carries_the_image() {
    run_test(async {
        let fix = Fixture::new().await;
        let post_type = fix.post_type("i").await;
        let photo = "<p><img src=\"/files/b664/only.png\" alt=\"Only a photograph\"></p>";
        fix.post(
            &post_type,
            "Photo",
            1,
            chrono::Utc::now().timestamp(),
            Uuid::nil(),
            photo,
        )
        .await;
        let (path, feed) = fix.feed("photo", None);
        let query = fix.gather("photo", &[&post_type], false, feed);
        fix.register(&query).await;
        let wanted = format!("src=\"{}/files/b664/only.png\"", fix.site_url());
        for (fetched, body) in both(fix.app, &query, &path).await {
            let found = entries(&body);
            assert_eq!(found.len(), 1, "{fetched}: {body}");
            let content = found[0].2.as_deref().unwrap_or_default();
            assert!(
                content.contains(&wanted),
                "{fetched}: the image is the content: {body}"
            );
        }
    });
}

/// B664, problem 4: a gather over several types that lists its columns, as
/// a site builder lists them, carries each post's text as a gather that
/// lists none does, and so does one over a single type.
#[test]
fn a_gather_that_lists_its_columns_carries_the_text() {
    run_test(async {
        let fix = Fixture::new().await;
        let story = fix.post_type("s").await;
        let page = fix.post_type("p").await;
        let created = chrono::Utc::now().timestamp();
        fix.post(&story, "Story", 1, created, Uuid::nil(), BODY)
            .await;
        fix.post(&page, "Page", 1, created - 60, Uuid::nil(), BODY)
            .await;

        for (what, types, listed) in [
            ("many_listed", vec![story.as_str(), page.as_str()], true),
            ("many_whole", vec![story.as_str(), page.as_str()], false),
            ("one_listed", vec![story.as_str()], true),
        ] {
            let (path, feed) = fix.feed(what, None);
            let query = fix.gather(what, &types, listed, feed);
            fix.register(&query).await;
            for (fetched, body) in both(fix.app, &query, &path).await {
                let found = entries(&body);
                assert_eq!(found.len(), types.len(), "{what} {fetched}: {body}");
                for (title, summary, content) in &found {
                    assert!(
                        summary
                            .as_deref()
                            .is_some_and(|s| s.contains("The whole post")),
                        "{what} {fetched} {title}: a summary: {body}"
                    );
                    assert_full(
                        &format!("{what} {fetched} {title}"),
                        content.as_deref(),
                        &fix.site_url(),
                    );
                }
            }
        }
    });
}

/// A feed with an argument, as the blog's per author feed is, carries the
/// full text of that author's posts alone.
#[test]
fn an_argument_feed_carries_the_full_text() {
    run_test(async {
        let fix = Fixture::new().await;
        let post_type = fix.post_type("a").await;
        let name = fix.name("author");
        fix.app
            .create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&fix.app.db)
            .await
            .expect("the author");
        let created = chrono::Utc::now().timestamp();
        fix.post(&post_type, "Theirs", 1, created, author, BODY)
            .await;
        fix.post(&post_type, "Someone else's", 1, created, Uuid::nil(), BODY)
            .await;

        let base = format!("/{}", fix.name("blog"));
        let pattern = format!("{base}/author/{{user}}/feed.xml");
        let mut query = fix.gather("arg", &[&post_type], true, json!({ "path": pattern }));
        query.definition = serde_json::from_value({
            let mut definition = serde_json::to_value(&query.definition).unwrap();
            definition["filters"].as_array_mut().unwrap().push(json!({
                "field": "author_id", "operator": "equals", "value": { "url_arg": "author" }
            }));
            definition
        })
        .unwrap();
        query.display.routes = serde_json::from_value(json!([{
            "path": format!("{base}/author/{{user}}"),
            "params": [{ "segment": "user", "param": "author", "user": true }]
        }]))
        .unwrap();
        fix.register(&query).await;

        let path = format!("{base}/author/{name}/feed.xml");
        for (fetched, body) in both(fix.app, &query, &path).await {
            let found = entries(&body);
            assert_eq!(found.len(), 1, "{fetched}: {body}");
            assert!(found[0].0.starts_with("Theirs"), "{fetched}: {body}");
            assert_full(&fetched, found[0].2.as_deref(), &fix.site_url());
        }
    });
}

/// Nothing a visitor may not see on the site reaches their feed: a field
/// they may not view, an unpublished post, a post of a private group. Each
/// for a gather that lists its columns and one that lists none, with the
/// full text on.
#[test]
fn nothing_the_visitor_may_not_see_reaches_the_feed() {
    run_test(async {
        let fix = Fixture::new().await;
        let post_type = fix.post_type("x").await;
        // A type whose body itself only a role nobody here holds may view.
        let closed_type = fix.post_type_limiting("y", "body").await;
        let created = chrono::Utc::now().timestamp();
        fix.post(&post_type, "Open", 1, created, Uuid::nil(), BODY)
            .await;
        fix.post(
            &closed_type,
            "Closed body",
            1,
            created - 10,
            Uuid::nil(),
            &format!("<p>{PRIVATE_MARKER} in the body.</p>"),
        )
        .await;
        fix.post(
            &post_type,
            &format!("Draft {UNPUBLISHED_MARKER}"),
            0,
            created + 10,
            Uuid::nil(),
            &format!("<p>{UNPUBLISHED_MARKER}</p>"),
        )
        .await;
        let grouped = fix
            .post(
                &post_type,
                &format!("Members {GROUPED_MARKER}"),
                1,
                created + 20,
                Uuid::nil(),
                &format!("<p>{GROUPED_MARKER}</p>"),
            )
            .await;

        let group_type = fix.name("g");
        let mut group = GroupType::new(&group_type, "B664 group", GroupVisibility::Private);
        group.content_types = vec![GroupContentType {
            item_type: post_type.clone(),
            cardinality: 1,
        }];
        let groups = fix.app.state.groups();
        groups.save_type(&group).await.expect("save the group type");
        fix.app
            .state
            .items()
            .group_rules()
            .reload()
            .await
            .expect("reload the group types");
        let made = groups
            .create_group(&group_type, &format!("Group {}", fix.sfx), 1, &admin())
            .await
            .expect("create the group");
        groups
            .add_content(made.id, grouped)
            .await
            .expect("list the post in the group");
        fix.app.state.items().invalidate(grouped);

        for listed in [true, false] {
            let what = if listed { "listed" } else { "whole" };
            let (path, feed) = fix.feed(what, None);
            let query = fix.gather(what, &[&post_type, &closed_type], listed, feed);
            fix.register(&query).await;
            for (fetched, body) in both(fix.app, &query, &path).await {
                for marker in [PRIVATE_MARKER, UNPUBLISHED_MARKER, GROUPED_MARKER] {
                    assert!(
                        !body.contains(marker),
                        "{what} {fetched}: {marker} must not reach the feed: {body}"
                    );
                }
                let found = entries(&body);
                assert_eq!(found.len(), 2, "{what} {fetched}: the open posts: {body}");
                assert!(found[0].0.starts_with("Open"), "{what} {fetched}: {body}");
                assert_full(
                    &format!("{what} {fetched}"),
                    found[0].2.as_deref(),
                    &fix.site_url(),
                );
                assert!(
                    found[1].0.starts_with("Closed body"),
                    "{what} {fetched}: {body}"
                );
                assert!(
                    found[1].2.is_none(),
                    "{what} {fetched}: a body the visitor may not view is no content: {body}"
                );
            }
        }
    });
}

/// The body of the admin form's edit page.
async fn body_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// Save `query` through the gather admin form, posting `display` as the
/// builder does.
async fn save(fix: &Fixture, cookies: &str, query: &GatherQuery, display: &Value) {
    let id = &query.query_id;
    let ip = test_ip_for("b664feed");
    let edit = fix
        .app
        .request_with_cookies(
            Request::get(format!("/admin/gather/{id}/edit"))
                .header("x-forwarded-for", &ip)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let form = body_of(edit).await;
    let body = format!(
        "{}&query_id={id}&label=B664&description=&definition_json={}&display_json={}",
        common::form_fields(&form, "gather-form"),
        urlencoding::encode(&serde_json::to_string(&query.definition).unwrap()),
        urlencoding::encode(&display.to_string()),
    );
    let status = fix
        .app
        .request_with_cookies(
            Request::post(format!("/admin/gather/{id}/save"))
                .header(
                    axum::http::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .header("x-forwarded-for", &ip)
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await
        .status();
    assert!(status.is_redirection(), "saved: {status}");
}

/// The stored `display.feed.full_content` of the gather `id`, as the row
/// holds it: `None` when the row does not say.
async fn stored_choice(app: &TestApp, id: &str) -> Option<Value> {
    sqlx::query_scalar::<_, Option<Value>>(
        "SELECT display->'feed'->'full_content' FROM ( \
             SELECT query_id, display FROM site_gather_query \
             UNION ALL SELECT query_id, display FROM gather_query) q WHERE query_id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .expect("the stored gather")
}

/// B664, problem 2: the choice is written wherever a gather is saved, true or
/// false, so a feed whose owner chose the summary keeps it, through the
/// service the API and the tools save through and through the admin form,
/// and reopening the form shows it.
#[test]
fn the_choice_is_written_on_every_save() {
    run_test(async {
        let fix = Fixture::new().await;
        let post_type = fix.post_type("w").await;
        fix.post(
            &post_type,
            "Saved",
            1,
            chrono::Utc::now().timestamp(),
            Uuid::nil(),
            BODY,
        )
        .await;
        let (_, cookies) = user_holding(fix.app, "b664feed", &["administer site"]).await;

        for (what, setting, full) in [
            ("sabsent", None, true),
            ("strue", Some(true), true),
            ("sfalse", Some(false), false),
        ] {
            let (path, feed) = fix.feed(what, setting);
            let query = fix.gather(what, &[&post_type], false, feed.clone());

            // The service: what the API, the tools and an import save through.
            fix.register(&query).await;
            assert_eq!(
                stored_choice(fix.app, &query.query_id).await,
                Some(json!(full)),
                "{what}: registered"
            );

            // The admin form, posting the feed as the builder posts it, over
            // a gather stored with the opposite choice: only the form's save
            // can set it.
            let mut opposite = query.clone();
            opposite.display.feed.as_mut().unwrap().full_content = !full;
            fix.register(&opposite).await;
            assert_eq!(
                stored_choice(fix.app, &query.query_id).await,
                Some(json!(!full)),
                "{what}: stored with the opposite choice"
            );
            let display = json!({ "format": "list", "items_per_page": 10, "feed": feed });
            save(&fix, &cookies, &query, &display).await;
            assert_eq!(
                stored_choice(fix.app, &query.query_id).await,
                Some(json!(full)),
                "{what}: saved through the admin form"
            );
            let saved = fix.app.state.gather().get_query(&query.query_id).unwrap();
            assert_eq!(saved.display.feed.as_ref().unwrap().full_content, full);

            // Reopening the form hands the builder the choice as saved.
            let edit = fix
                .app
                .request_with_cookies(
                    Request::get(format!("/admin/gather/{}/edit", query.query_id))
                        .header("x-forwarded-for", test_ip_for("b664feed"))
                        .body(Body::empty())
                        .unwrap(),
                    &cookies,
                )
                .await;
            let page = body_of(edit).await;
            assert!(
                page.contains(&format!("&quot;full_content&quot;:{full}"))
                    || page.contains(&format!("\"full_content\":{full}")),
                "{what}: the form's display carries the choice"
            );

            let [(_, rss), (_, atom)] = both(fix.app, &saved, &path).await;
            assert_eq!(rss.contains("<content:encoded>"), full, "{what}: {rss}");
            assert_eq!(
                atom.contains("<content type=\"html\">"),
                full,
                "{what}: {atom}"
            );
        }
    });
}

/// B664, polling: the upgrade moves every feed's validators, so a reader
/// that polls with an `ETag` or an `If-Modified-Since` from before it gets
/// the new document, not a `304` until the next post. The feed is one saved
/// before the setting was written, served as the summary before the upgrade,
/// with a post and the gather itself changed in the current second, so the
/// old `Last-Modified` is as late as it can be.
#[test]
fn the_upgrade_moves_every_feeds_validators() {
    run_test(async {
        let fix = Fixture::new().await;
        let post_type = fix.post_type("u").await;
        let now = chrono::Utc::now().timestamp();
        fix.post(&post_type, "Recent", 1, now, Uuid::nil(), BODY)
            .await;
        let (path, feed) = fix.feed("upgrade", None);
        let mut query = fix.gather("upgrade", &[&post_type], true, feed);
        // In the catalogue, which that release's migration writes.
        fix.app
            .state
            .gather()
            .ship_query(query.clone())
            .await
            .unwrap();
        let (pool, shipped) = (fix.app.db.clone(), query.query_id.clone());
        common::defer_cleanup(move || async move {
            let _ = trovato_kernel::gather::store::unship(&pool, &shipped).await;
        });
        // The row as a release before this one saved it: no `full_content`.
        sqlx::query(
            "UPDATE gather_query SET changed = $2, \
             display = display #- '{feed,full_content}' WHERE query_id = $1",
        )
        .bind(&query.query_id)
        .bind(now)
        .execute(&fix.app.db)
        .await
        .unwrap();
        assert_eq!(stored_choice(fix.app, &query.query_id).await, None);

        // Before the upgrade an absent setting was the summary alone.
        query.changed = now;
        query.display.feed.as_mut().unwrap().full_content = false;
        let (status, before, body) = fetch_with(fix.app, &query, &path, &[]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.contains("<content:encoded>"), "the summary: {body}");
        let etag = before.get("etag").unwrap().to_str().unwrap().to_string();
        let last_modified = before
            .get("last-modified")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        // The upgrade's migration, in a transaction of its own that is rolled
        // back, so no other test's gather is touched.
        let migration = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("_feeds_carry_the_full_text.sql"))
            })
            .expect("the upgrade's migration");
        let sql = std::fs::read_to_string(&migration).unwrap();
        let mut tx = fix.app.db.begin().await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .expect("the migration runs");
        let (changed, display): (i64, Value) =
            sqlx::query_as("SELECT changed, display FROM gather_query WHERE query_id = $1")
                .bind(&query.query_id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.rollback().await.unwrap();
        assert!(changed > now, "the upgrade marks the feed changed");

        // After it, the same row, read as this release reads it.
        query.changed = changed;
        query.display = serde_json::from_value(display).expect("the stored display");
        assert!(query.display.feed.as_ref().unwrap().full_content);
        for headers in [
            vec![("if-none-match", etag.as_str())],
            vec![("if-modified-since", last_modified.as_str())],
        ] {
            let (status, after, body) = fetch_with(fix.app, &query, &path, &headers).await;
            assert_eq!(status, StatusCode::OK, "{headers:?}: {body}");
            assert_ne!(after.get("etag").unwrap().to_str().unwrap(), etag);
            assert!(body.contains("<content:encoded>"), "{body}");
        }
    });
}
