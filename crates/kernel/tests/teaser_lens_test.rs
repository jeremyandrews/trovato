#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Teasers through lenses (B478d): the front page's promoted list and the
//! blog listing draw each item through `summary`, RSS and Atom entries
//! through `feed`, and search results through `search_result`.
//!
//! Before any of that moved, the four surfaces were drawn by hand built code,
//! and their HTML for one fixed post was recorded under
//! `tests/fixtures/teasers/` (`TEASER_SNAPSHOT_RECORD=1` records it again).
//! The test checks the lens drawn output says the same things as the
//! snapshot: the same title, the same links, the same date and the same
//! summary text, cut at a word boundary where the old one cut mid word. Every
//! markup difference is listed in the B478d pull request.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use tower::ServiceExt;
use trovato_kernel::gather::types::{
    GatherQuery, QueryDefinition, QueryDisplay, QuerySort, SortDirection,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::routes::feed::build_feed_router;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// 2030-01-15 12:00 UTC: newer than anything else a test makes, so the post
/// leads every newest first list it is in.
const CREATED: i64 = 1_894_708_800;

/// The fixed term the post's title carries, so a search finds it alone.
const TERM: &str = "zqteasersnapshot";

/// The body: longer than every teaser cut, with markup.
const BODY: &str = "<p>The harbour at dawn is a <strong>quiet</strong> place, where the fishing \
    boats come home one by one and the gulls wait on the pilings for whatever the nets let fall. \
    Nobody hurries here; the tide sets the pace and everyone knows it, from the harbourmaster to \
    the youngest deckhand.</p><p>A second paragraph that no teaser reaches.</p>";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Serializes this file's seeding with any other run of it on the database.
const SEED_LOCK: i64 = 0x_B478_D000_0001;

/// The `blog` type, if no earlier test registered it, and `trovato_blog`'s
/// listing query.
async fn ensure_blog(app: &TestApp) {
    common::ensure_plugin_tables(app, "trovato_blog");
    if !app.state.content_types().exists("blog") {
        // Created here, so removed here when the test ends: the database
        // and the registry go back to having no `blog` type. Registered
        // first so it runs after the cleanups of what the test makes.
        let pool = app.db.clone();
        let types = std::sync::Arc::clone(app.state.content_types());
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = 'blog'")
                .execute(&pool)
                .await;
            let _ = types.reload_from_db().await;
        });
        let settings = serde_json::json!({ "fields": [] });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('blog', 'Blog Post', 'A blog entry', true, 'Title', 'blog', $1) \
             ON CONFLICT (type) DO NOTHING",
        )
        .bind(&settings)
        .execute(&app.db)
        .await
        .expect("seed blog type");
        app.state
            .content_types()
            .replace("blog", "Blog Post", Some("A blog entry"), settings)
            .await
            .ok();
    }
    let (definition, display, label, description, changed): (
        serde_json::Value,
        serde_json::Value,
        String,
        Option<String>,
        i64,
    ) = sqlx::query_as(
        "SELECT definition, display, label, description, changed \
         FROM gather_query WHERE query_id = 'blog_listing'",
    )
    .fetch_one(&app.db)
    .await
    .expect("blog_listing is seeded");
    let query: GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": "blog_listing",
        "label": label,
        "description": description,
        "definition": definition,
        "display": display,
        "plugin": "blog",
        "created": 0,
        "changed": changed,
    }))
    .expect("blog_listing deserializes");
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register blog_listing");
}

/// The snapshot post: published, promoted and sticky, created at
/// [`CREATED`], removed when the test ends.
async fn seed_post(app: &TestApp) -> Uuid {
    let mut tx = app.db.begin().await.expect("begin seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take the seed lock");
    // A post a killed earlier run left behind.
    let stale: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
        .bind(format!("%{TERM}%"))
        .fetch_all(&mut *tx)
        .await
        .expect("find stale posts");
    tx.commit().await.expect("release the seed lock");
    for id in stale {
        app.state.items().delete(id, &admin()).await.ok();
    }

    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "blog".to_string(),
                title: format!("The harbour {TERM}"),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(1),
                sticky: Some(1),
                fields: Some(serde_json::json!({
                    "field_body": { "value": BODY, "format": "filtered_html" },
                })),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("teaser lens test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create the post");
    let id = item.id;
    sqlx::query("UPDATE item SET created = $2, changed = $2 WHERE id = $1")
        .bind(id)
        .bind(CREATED)
        .execute(&app.db)
        .await
        .expect("date the post");
    let items = std::sync::Arc::clone(app.state.items());
    common::defer_cleanup(move || async move {
        let _ = items.delete(id, &admin()).await;
    });
    id
}

fn feed_query(path: &str, full_content: bool) -> GatherQuery {
    GatherQuery {
        query_id: format!(
            "teaser_feed_{}",
            if full_content { "full" } else { "summary" }
        ),
        label: "Teaser feed".to_string(),
        description: Some("The teaser test's feed".to_string()),
        definition: QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some("blog".to_string()),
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
            feed: Some(
                serde_json::from_value(serde_json::json!({
                    "path": path,
                    "title": "Teaser feed",
                    "items": 1,
                    "full_content": full_content,
                }))
                .expect("feed config"),
            ),
            ..Default::default()
        },
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

async fn fetch_feed(app: &TestApp, query: &GatherQuery, path: &str) -> String {
    app.state
        .gather()
        .register_query(query.clone())
        .await
        .expect("register the feed query");
    let query_id = query.query_id.clone();
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(query_id)
            .execute(&db)
            .await;
    });
    let session_layer = trovato_kernel::session::create_session_layer(
        &trovato_test_utils::env::redis_url(),
        tower_sessions::cookie::SameSite::Strict,
        trovato_kernel::session::CookieSecure::Always,
    )
    .await
    .expect("create session layer");
    let response = build_feed_router(std::slice::from_ref(query))
        .with_state(app.state.clone())
        .layer(session_layer)
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .expect("serve feed");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn get(app: &TestApp, path: &str) -> String {
    let response = app
        .request(
            Request::get(path)
                .header("x-forwarded-for", "10.78.0.4")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// The element that starts at the last of `starts` before `needle`, through
/// its matching end tag.
fn fragment(html: &str, needle: &str, starts: &[&str]) -> Option<String> {
    let at = html.find(needle)?;
    let start = starts.iter().filter_map(|s| html[..at].rfind(s)).max()?;
    let name: String = html[start + 1..]
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    let (open, close) = (format!("<{name}"), format!("</{name}>"));
    let mut depth = 0usize;
    let mut i = start;
    while i < html.len() {
        if html[i..].starts_with(&close) {
            depth -= 1;
            if depth == 0 {
                return Some(html[start..i + close.len()].to_string());
            }
            i += close.len();
        } else if html[i..].starts_with(&open)
            && html[i + open.len()..]
                .chars()
                .next()
                .is_some_and(|c| c == ' ' || c == '>')
        {
            depth += 1;
            i += open.len();
        } else {
            i += html[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    None
}

/// The item's id and the run's term, as fixed placeholders.
fn normalise(fragment: &str, id: Uuid) -> String {
    fragment.replace(&id.to_string(), "{ID}")
}

/// What a teaser says, whatever its markup: its text, its links, its dates
/// and its images.
#[derive(Debug, PartialEq)]
struct Says {
    text: String,
    links: Vec<String>,
    dates: Vec<String>,
    images: Vec<String>,
}

fn decode(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&rarr;", "→")
        .replace("&#8230;", "…")
}

fn says(html: &str) -> Says {
    let attr = |re: &str| -> Vec<String> {
        let re = regex::Regex::new(re).unwrap();
        re.captures_iter(html).map(|c| decode(&c[1])).collect()
    };
    let mut links = attr(r#"<a [^>]*href="([^"]*)""#);
    links.sort();
    links.dedup();
    let dates = regex::Regex::new(r"(?s)<time[^>]*>(.*?)</time>")
        .unwrap()
        .captures_iter(html)
        .map(|c| decode(c[1].trim()))
        .collect();
    let images = attr(r#"<img [^>]*src="([^"]*)""#);
    let text = regex::Regex::new(r"(?s)<[^>]*>")
        .unwrap()
        .replace_all(html, " ")
        .to_string();
    let text = decode(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Says {
        text,
        links,
        dates,
        images,
    }
}

/// The snapshot fixture `name`, recorded when `TEASER_SNAPSHOT_RECORD` is
/// set, else read.
fn snapshot(name: &str, now: &str) -> String {
    let path = common::project_root()
        .join("crates/kernel/tests/fixtures/teasers")
        .join(name);
    // The markup now, beside the snapshot, for a reader listing the
    // differences.
    if let Some(dir) = std::env::var_os("TEASER_SNAPSHOT_DUMP") {
        std::fs::write(std::path::Path::new(&dir).join(name), now).unwrap();
    }
    if std::env::var_os("TEASER_SNAPSHOT_RECORD").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, now).unwrap();
        return now.to_string();
    }
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The words of the summary the old teaser showed, up to its last whole
/// word: the new one cuts at a word boundary, so it holds these words at
/// least, in order.
fn whole_words(text: &str) -> String {
    let text = text.trim_end_matches("...").trim_end_matches('…');
    match text.rsplit_once(' ') {
        Some((head, _)) => head.to_string(),
        None => text.to_string(),
    }
}

/// Check `now` says what `before` said: the same title, links and dates,
/// the same images, and `before`'s summary words. `extra` lists text the
/// lens adds on purpose (the summary lens's byline).
fn assert_same(surface: &str, before: &str, now: &str, summary: Option<&str>, extra: &[&str]) {
    let (b, n) = (says(before), says(now));
    for link in &b.links {
        assert!(
            n.links.contains(link),
            "{surface}: link {link} lost\nbefore: {before}\nnow: {now}"
        );
    }
    for date in &b.dates {
        assert!(
            n.dates.contains(date),
            "{surface}: date {date} lost\nbefore: {before}\nnow: {now}"
        );
    }
    assert_eq!(
        b.images, n.images,
        "{surface}: images\nbefore: {before}\nnow: {now}"
    );
    assert!(
        n.text.contains(&format!("The harbour {TERM}")),
        "{surface}: title\n{now}"
    );
    if let Some(summary) = summary {
        let words = whole_words(summary);
        assert!(
            n.text.contains(&words),
            "{surface}: summary lost\nwanted: {words}\nnow: {}",
            n.text
        );
    }
    for text in extra {
        assert!(n.text.contains(text), "{surface}: {text}\n{}", n.text);
    }
}

/// The summary text a snapshot shows: what is between `start` and `end`.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let from = text.find(start).map_or(0, |i| i + start.len());
    let to = text[from..].find(end).map_or(text.len(), |i| from + i);
    text[from..to].trim()
}

/// The front page, the blog listing, both feed formats and the search page
/// say what they said before teasers moved onto lenses.
#[test]
fn every_teaser_says_what_it_said_before_lenses() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new("teaser_snapshot");
        TURN.hold().await;
        // The turn every test that changes `blog` takes, after its own: where
        // there was no `blog`, this test removes the type at its end.
        static BLOG_TYPE: common::SiteLock = common::SiteLock::new("type:blog");
        BLOG_TYPE.hold().await;
        let app = shared_app().await;
        ensure_blog(app).await;
        let id = seed_post(app).await;
        let title = format!("The harbour {TERM}");

        // The front page's promoted list.
        let html = get(app, "/").await;
        let front = fragment(
            &html,
            &title,
            &["<div class=\"blog-teaser\"", "<article class=\"lens "],
        )
        .unwrap_or_else(|| panic!("the post is not on the front page:\n{html}"));
        let front = normalise(&front, id);
        let before = snapshot("front.html", &front);
        let summary = says(&before).text;
        assert_same(
            "front page",
            &before,
            &front,
            // The words after the date: the date is checked on its own,
            // and the lens puts the byline between the two.
            Some(between(&summary, "2030", "Read more")),
            &["Read more"],
        );

        // The blog listing.
        let html = get(app, "/gather/blog_listing").await;
        let blog = fragment(
            &html,
            &title,
            &["<article class=\"blog-teaser\"", "<article class=\"lens "],
        )
        .unwrap_or_else(|| panic!("the post is not in the blog listing:\n{html}"));
        let blog = normalise(&blog, id);
        let before = snapshot("blog.html", &blog);
        let summary = says(&before).text;
        let summary = between(&summary, "2030", "Read more").to_string();
        let summary = summary.split_once(' ').map_or("", |(_, s)| s);
        assert_same(
            "blog listing",
            &before,
            &blog,
            Some(summary),
            &["Read more"],
        );

        // RSS and Atom, the summary feed and the full content one.
        for (full, path) in [
            (false, "/teaser-test/summary.xml"),
            (true, "/teaser-test/full.xml"),
        ] {
            let xml = fetch_feed(app, &feed_query(path, full), path).await;
            let rss = fragment(&xml, &title, &["<item>"])
                .unwrap_or_else(|| panic!("the post is not in the feed:\n{xml}"));
            let rss = normalise(&rss, id);
            let name = if full { "rss_full.xml" } else { "rss.xml" };
            let before = snapshot(name, &rss);
            let tag = |doc: &str, name: &str| -> Option<String> {
                let re = regex::Regex::new(&format!(r"(?s)<{name}[^>]*>(.*?)</{name}>")).unwrap();
                re.captures(doc).map(|c| c[1].to_string())
            };
            for element in ["title", "link", "guid", "pubDate"] {
                assert_eq!(tag(&before, element), tag(&rss, element), "rss {element}");
            }
            let was = tag(&before, "description").unwrap_or_default();
            let is = tag(&rss, "description").unwrap_or_default();
            assert!(
                decode(&is).contains(&whole_words(&decode(&was))),
                "rss description lost\nbefore: {was}\nnow: {is}"
            );
            if full {
                let content = tag(&rss, "content:encoded").expect("full content");
                assert!(
                    content.contains("A second paragraph that no teaser reaches."),
                    "{content}"
                );
                assert!(content.contains("<strong>quiet</strong>"), "{content}");
            } else {
                assert!(tag(&rss, "content:encoded").is_none(), "{rss}");
            }
        }

        // The search page.
        let html = get(app, &format!("/search?q={TERM}")).await;
        let search = fragment(
            &html,
            &title,
            &["<article class=\"search-result\"", "<article class=\"lens "],
        )
        .unwrap_or_else(|| panic!("the post is not in the results:\n{html}"));
        let search = normalise(&search, id);
        let before = snapshot("search.html", &search);
        assert_same("search", &before, &search, None, &["harbour"]);
    });
}
