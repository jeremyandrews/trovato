// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The media library (BG15 part 7): `/admin/content/media` in the admin shell
//! and `/media` in the site theme, one list of every media item of the site.
//!
//! Paging is by cursor, so every page is walked by the links the page itself
//! shows, forward and back, under each sort, alone and with one type: no row
//! may come twice or be missed, rows that share a time or a name included.
//! The statement each of those pages runs is taken from the request itself and
//! explained on a table the planner believes holds millions of rows.
//!
//! The tests share a site on a scratch database of this binary's own; the one
//! that explains statements changes the planner's statistics, so it has
//! another. Both go when the process exits.
//!
//! Requires Postgres + Redis.

mod common;

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, Item};
use trovato_kernel::search::SearchVisibility;
use uuid::Uuid;

const ADMIN: &str = "/admin/content/media";
const FRONT: &str = "/media";
const OVERVIEW: &str = "access media overview";

/// Each sort: the word in the address, the order it promises and the partial
/// index that holds it, alone and with one type.
const SORTS: [(&str, &str, &str, &str); 5] = [
    (
        "newest",
        "created DESC, id DESC",
        "idx_item_media_created",
        "idx_item_media_type_created",
    ),
    (
        "oldest",
        "created, id",
        "idx_item_media_created",
        "idx_item_media_type_created",
    ),
    (
        "name",
        "lower(title), id",
        "idx_item_media_name",
        "idx_item_media_type_name",
    ),
    (
        "name-desc",
        "lower(title) DESC, id DESC",
        "idx_item_media_name",
        "idx_item_media_type_name",
    ),
    (
        "changed",
        "changed DESC, id DESC",
        "idx_item_media_changed",
        "idx_item_media_type_changed",
    ),
];

// =============================================================================
// The sites
// =============================================================================

/// The site the tests share, but those with one of their own.
fn site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE)
}

/// The site whose media nobody else adds or removes while its pages are walked:
/// the library is live, so another test's media item leaving moves its pages.
fn walked_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE)
}

/// The site whose planner statistics are rewritten.
fn planned_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE)
}

fn on(cell: &'static OnceLock<TestApp>) -> &'static TestApp {
    // The binary's one global subscriber: a scoped one can miss the first
    // statement of a callsite whose interest was cached before it existed.
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::Layer;
        use tracing_subscriber::filter::dynamic_filter_fn;
        use tracing_subscriber::layer::SubscriberExt;
        let capturing = dynamic_filter_fn(|meta, _| {
            meta.target() == "sqlx::query" && STATEMENTS_OF.try_with(|_| ()).is_ok()
        });
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(KeepStatements.with_filter(capturing)),
        )
        .expect("the only subscriber in this binary");
    });
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_site()))
            .join()
            .expect("the site was not built")
    })
}

async fn build_site() -> TestApp {
    let db = common::migrated_db::migrated_scratch_db("medialibrary").await;
    trovato_kernel::plugin::status::install_plugin(db.pool(), "trovato_media", "1.0.0")
        .await
        .expect("install trovato_media");
    let database_url = db.url();
    db.keep_until_exit().await;
    let app = TestApp::with_config(|config| {
        config.database_url = database_url;
        config.plugins_dirs = Vec::new();
        common::without_jit(config);
    })
    .await;
    common::ensure_plugin_tables(&app, "trovato_media");
    app.state.content_types().reload_from_db().await.unwrap();
    app
}

tokio::task_local! {
    /// Where [`statements_of`] keeps what its future runs.
    static STATEMENTS_OF: Arc<Mutex<Vec<String>>>;
}

/// Keeps the text of every statement of a [`statements_of`] future.
struct KeepStatements;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for KeepStatements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Text(String, String);
        impl tracing::field::Visit for Text {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                match field.name() {
                    "summary" => self.0 = value.to_string(),
                    "db.statement" => self.1 = value.trim().to_string(),
                    _ => {}
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut text = Text::default();
        event.record(&mut text);
        let _ = STATEMENTS_OF.try_with(|kept| {
            kept.lock()
                .unwrap()
                .push(if text.1.is_empty() { text.0 } else { text.1 });
        });
    }
}

/// What `run` answers, and the text of every statement it ran.
async fn statements_of<F: Future>(run: F) -> (F::Output, Vec<String>) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let out = STATEMENTS_OF.scope(kept.clone(), run).await;
    let kept = kept.lock().unwrap().clone();
    (out, kept)
}

// =============================================================================
// What a test makes and asks
// =============================================================================

/// An account holding `permissions`: its id and cookies. The database goes
/// with the process, and the account with it.
async fn holder(app: &TestApp, permissions: &[&str]) -> (Uuid, String) {
    common::user_holding(app, "bg15h", permissions).await
}

/// A media item of `item_type` by `author`, written as a row through the
/// item's triggers, and removed when the test ends.
async fn media(
    app: &'static TestApp,
    author: Uuid,
    item_type: &str,
    title: &str,
    status: i16,
    at: (i64, i64),
    fields: Value,
) -> Uuid {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: item_type.to_string(),
            title: title.to_string(),
            author_id: author,
            status: Some(status),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(fields),
            stage_id: None,
            language: None,
            log: None,
        },
    )
    .await
    .expect("create a media item");
    sqlx::query("UPDATE item SET created = $2, changed = $3 WHERE id = $1")
        .bind(item.id)
        .bind(at.0)
        .bind(at.1)
        .execute(&app.db)
        .await
        .expect("date the media item");
    let id = item.id;
    defer_cleanup(move || async move {
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&app.db).await;
        }
    });
    id
}

struct Answer {
    status: StatusCode,
    location: Option<String>,
    page: String,
}

/// GET `path` as a browser does.
async fn get(app: &TestApp, path: &str, cookies: &str) -> Answer {
    let request = Request::get(path)
        .header(header::ACCEPT, "text/html")
        .body(Body::empty())
        .unwrap();
    let response = if cookies.is_empty() {
        app.request(request).await
    } else {
        app.request_with_cookies(request, cookies).await
    };
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Answer {
        status,
        location,
        page: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// A page of the library, which must answer 200.
async fn library(app: &TestApp, path: &str, cookies: &str) -> String {
    let answer = get(app, path, cookies).await;
    assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.page);
    answer.page
}

/// The media items a page lists, in order: each name carries `row-<id>`.
fn listed(page: &str) -> Vec<Uuid> {
    page.split("id=\"row-")
        .skip(1)
        .map(|rest| Uuid::parse_str(&rest[..36]).expect("a row's id is a media item's"))
        .collect()
}

/// The address of the pager's `rel` link, as a browser reads it.
fn pager_link(page: &str, rel: &str) -> Option<String> {
    let at = page.find(&format!("rel=\"{rel}\""))?;
    let tag = &page[page[..at].rfind("<a ").expect("the link's start")..];
    let tag = &tag[..tag.find('>').unwrap()];
    let href = tag.split("href=\"").nth(1).expect("the link's address");
    Some(
        href[..href.find('"').unwrap()]
            .replace("&#x2F;", "/")
            .replace("&amp;", "&"),
    )
}

/// Every page from `path` on by its `rel` link: the ids of each. A walk of
/// more than ten pages is one that goes nowhere.
async fn walk(app: &TestApp, path: String, rel: &str, cookies: &str) -> (Vec<Vec<Uuid>>, String) {
    let mut pages = Vec::new();
    let mut at = path;
    loop {
        let page = library(app, &at, cookies).await;
        pages.push(listed(&page));
        assert!(pages.len() <= 10, "the pager never ends: {at}");
        match pager_link(&page, rel) {
            Some(next) => at = next,
            None => return (pages, at),
        }
    }
}

// =============================================================================
// The list
// =============================================================================

/// 120 media items of three types, page by page under each sort and each sort
/// with a type: forward by "next" and back by "previous", every row once and
/// in the sort's order. Twelve rows share each time, and names come in pairs
/// that differ in case alone, so only the id tells some rows apart.
#[test]
fn every_sort_pages_through_every_row_once() {
    run_test(async {
        let app = walked_site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        let mut mine: HashSet<Uuid> = HashSet::new();
        for n in 0..120_i64 {
            let item_type = match n % 24 {
                0..=12 => "image",
                13..=22 => "document",
                _ => "audio",
            };
            // `Photo 7` and `PHOTO 7`: equal in lower case.
            let name = if n % 2 == 0 { "Photo" } else { "PHOTO" };
            let title = format!("{name} {}", n / 2);
            let at = (1_700_000_000 + n / 12, 1_700_000_000 + (n * 7 % 120) / 12);
            let status = i16::from(n % 5 != 0);
            mine.insert(media(app, author, item_type, &title, status, at, json!({})).await);
        }
        let ids: Vec<Uuid> = mine.iter().copied().collect();

        for (sort, order, ..) in SORTS {
            for item_type in [None, Some("image"), Some("document"), Some("audio")] {
                let expected: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT id FROM item WHERE id = ANY($1) AND ($2::text IS NULL OR type = $2) \
                     ORDER BY {order}"
                )))
                .bind(&ids)
                .bind(item_type)
                .fetch_all(&app.db)
                .await
                .unwrap();
                let filter = item_type.map(|t| format!("&type={t}")).unwrap_or_default();
                let first = format!("{ADMIN}?display=table&sort={sort}{filter}");
                let what = format!("sort {sort}, type {item_type:?}");

                let (pages, last) = walk(app, first, "next", &cookies).await;
                let rows: Vec<Uuid> = pages.iter().flatten().copied().collect();
                let seen: BTreeSet<Uuid> = rows.iter().copied().collect();
                assert_eq!(seen.len(), rows.len(), "{what}: a row came twice");
                let forward: Vec<Uuid> = rows
                    .iter()
                    .copied()
                    .filter(|id| mine.contains(id))
                    .collect();
                assert_eq!(forward, expected, "{what}: forward");
                for page in &pages[..pages.len() - 1] {
                    assert_eq!(page.len(), 50, "{what}: a full page is 50 rows");
                }

                let (back, _) = walk(app, last, "prev", &cookies).await;
                let back: Vec<Uuid> = back
                    .iter()
                    .rev()
                    .flatten()
                    .copied()
                    .filter(|id| mine.contains(id))
                    .collect();
                assert_eq!(back, expected, "{what}: back");
            }
        }
    });
}

/// The library is for `access media overview` alone, in both shells: nobody
/// signed in and an account without it are refused, and an editor with it
/// sees another person's unpublished media item.
#[test]
fn both_addresses_ask_access_media_overview() {
    run_test(async {
        let app = site();
        let (author, _) = holder(app, &[]).await;
        let title = format!("Harbour {}", Uuid::now_v7().simple());
        let now = chrono::Utc::now().timestamp();
        let id = media(app, author, "image", &title, 0, (now, now), json!({})).await;
        let (_, editor) = holder(app, &[OVERVIEW]).await;
        let (_, other) = holder(
            app,
            &[
                "access content",
                "access files",
                "access administration pages",
            ],
        )
        .await;
        for path in [ADMIN, FRONT] {
            for display in ["grid", "table"] {
                let page = library(app, &format!("{path}?display={display}"), &editor).await;
                assert!(listed(&page).contains(&id), "{path}, {display}");
                assert!(page.contains(&title), "{path}, {display}");
            }
            assert_eq!(get(app, path, "").await.status, StatusCode::FORBIDDEN);
            assert_eq!(get(app, path, &other).await.status, StatusCode::FORBIDDEN);
        }
        // One list, two shells: this test's own rows, since the others add
        // theirs between the two requests.
        let mut mine = vec![id];
        for n in 1..=4 {
            let at = now - n;
            mine.push(media(app, author, "document", "Quay", 1, (at, at), json!({})).await);
        }
        let admin = library(app, ADMIN, &editor).await;
        let front = library(app, FRONT, &editor).await;
        assert!(admin.contains("class=\"admin-main") || admin.contains("admin-shell"));
        assert!(!front.contains("admin.css"), "/media is in the site theme");
        for page in [&admin, &front] {
            let rows = listed(page).into_iter().filter(|id| mine.contains(id));
            assert_eq!(rows.collect::<Vec<_>>(), mine);
        }
    });
}

/// `/admin/media` moved for good, keeping what still means something, and an
/// old numbered page goes to the first page of the same list.
#[test]
fn old_addresses_answer_301() {
    run_test(async {
        let app = site();
        let (_, cookies) = holder(app, &[OVERVIEW]).await;
        for (old, new) in [
            ("/admin/media", ADMIN.to_string()),
            ("/admin/media?type=all&page=2&q=boat", ADMIN.to_string()),
            ("/admin/media?type=image", format!("{ADMIN}?type=image")),
            ("/admin/content/media?page=3", ADMIN.to_string()),
            (
                "/admin/content/media?page=3&sort=name&type=image",
                format!("{ADMIN}?type=image&sort=name"),
            ),
            ("/media?page=3", FRONT.to_string()),
        ] {
            let answer = get(app, old, &cookies).await;
            assert_eq!(answer.status, StatusCode::MOVED_PERMANENTLY, "{old}");
            assert_eq!(answer.location.as_deref(), Some(new.as_str()), "{old}");
        }
    });
}

/// The display an editor chose is theirs on the next visit, in either shell,
/// and nobody else's.
#[test]
fn the_display_is_remembered_per_user() {
    run_test(async {
        let app = site();
        let (author, first) = holder(app, &[OVERVIEW]).await;
        let (_, second) = holder(app, &[OVERVIEW]).await;
        let now = chrono::Utc::now().timestamp();
        media(app, author, "image", "Shown", 1, (now, now), json!({})).await;
        let is_grid = |page: &str| page.contains("<ul class=\"media-grid\">");

        assert!(!is_grid(
            &library(app, &format!("{ADMIN}?display=table"), &first).await
        ));
        assert!(!is_grid(&library(app, ADMIN, &first).await));
        assert!(!is_grid(&library(app, FRONT, &first).await));
        assert!(is_grid(&library(app, ADMIN, &second).await), "the default");
        assert!(is_grid(
            &library(app, &format!("{FRONT}?display=grid"), &first).await
        ));
        assert!(is_grid(&library(app, ADMIN, &first).await));
        // Anything else is no choice at all.
        assert!(is_grid(
            &library(app, &format!("{ADMIN}?display=list"), &first).await
        ));
    });
}

/// The type filter shows that type alone and stays on the pager's links; a
/// type with nothing says so and links to the whole list; a cursor that names
/// no row's place, or a place past the last row, opens the first page.
#[test]
fn the_type_filter_and_a_broken_cursor() {
    run_test(async {
        let app = site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        // Newer than every other test's, so they lead the first page.
        let future = chrono::Utc::now().timestamp() + 2_000_000;
        let mut videos = Vec::new();
        for n in 0..52 {
            let at = future - n;
            videos.push(media(app, author, "video", "Tide", 1, (at, at), json!({})).await);
        }
        for path in [ADMIN, FRONT] {
            let page = library(app, &format!("{path}?type=video"), &cookies).await;
            assert_eq!(listed(&page), videos[..50], "{path}: that type alone");
            assert!(page.contains(r#"<option value="video" selected>"#));
            let next = pager_link(&page, "next").expect("a second page");
            assert!(next.starts_with(&format!("{path}?type=video&after=")));
            let page = library(app, &next, &cookies).await;
            assert_eq!(listed(&page), videos[50..], "{path}: its second page");

            let page = library(app, &format!("{path}?type=remote_video"), &cookies).await;
            assert!(listed(&page).is_empty(), "{path}");
            assert!(page.contains("No media matches this filter."), "{path}");
            let clear = format!("href=\"{path}\"");
            assert!(page.replace("&#x2F;", "/").contains(&clear), "{path}");

            let nowhere = format!("{}.-1", Uuid::nil());
            for cursor in ["after=x", "before=", &format!("after={nowhere}")] {
                let page = library(app, &format!("{path}?type=video&{cursor}"), &cookies).await;
                assert_eq!(listed(&page), videos[..50], "{path}: {cursor}");
            }
            // Fewer rows than a page before this one: the first page, whole.
            let second = format!("before={}.{}", videos[3], future - 3);
            let page = library(app, &format!("{path}?type=video&{second}"), &cookies).await;
            assert_eq!(listed(&page), videos[..50], "{path}: a short page before");
        }
    });
}

/// A media item of another site is on no page here.
#[test]
fn another_sites_media_never_appear() {
    run_test(async {
        let app = site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        let other = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(other)
            .bind(format!("bg15h-{}", other.simple()))
            .execute(&app.db)
            .await
            .expect("create a second site");
        // Newest of all, so it would lead the first page.
        let future = chrono::Utc::now().timestamp() + 1_000_000;
        let ours = media(app, author, "image", "Ours", 1, (future, future), json!({})).await;
        let title = format!("Theirs {}", other.simple());
        let theirs = media(app, author, "image", &title, 1, (future, future), json!({})).await;
        let copy = app.account_on(other, author).await;
        sqlx::query("UPDATE item SET tenant_id = $2, author_id = $3 WHERE id = $1")
            .bind(theirs)
            .bind(other)
            .bind(copy)
            .execute(&app.db)
            .await
            .expect("move the media item to the second site");
        assert_ne!(other, DEFAULT_TENANT_ID);
        for path in [ADMIN, FRONT] {
            for query in ["", "?type=image", "?sort=changed"] {
                let page = library(app, &format!("{path}{query}"), &cookies).await;
                assert!(listed(&page).contains(&ours), "{path}{query}");
                assert!(!listed(&page).contains(&theirs), "{path}{query}");
                assert!(!page.contains(&title), "{path}{query}");
            }
        }
    });
}

/// A media item's words are in its search vector (its name, alternative text,
/// caption and file name), and public search still returns no media, for
/// anyone.
#[test]
fn media_have_words_and_public_search_returns_none() {
    run_test(async {
        let app = site();
        let (author, _) = holder(app, &[]).await;
        // Words no English rule changes.
        let word = |what: &str| format!("{what}{}", &Uuid::now_v7().simple().to_string()[20..]);
        let (name, alt, caption, file_word) = (word("zn"), word("za"), word("zc"), word("zf"));
        let file = app
            .state
            .files()
            .upload(
                author,
                &format!("{file_word}_0042.pdf"),
                "application/pdf",
                b"%PDF-1.4\n%%EOF\n",
            )
            .await
            .expect("upload")
            .id;
        let files = app.state.files().clone();
        defer_cleanup(move || async move {
            let _ = files.delete(file).await;
        });
        let now = chrono::Utc::now().timestamp();
        let fields = json!({ "file": file.to_string(), "alt": alt,
                             "caption": { "value": format!("<p>{caption}</p>"), "format": "filtered_html" } });
        let id = media(app, author, "image", &name, 1, (now, now), fields).await;
        for found in [&name, &alt, &caption, &file_word] {
            let holds: bool = sqlx::query_scalar(
                "SELECT search_vector @@ plainto_tsquery('english', $2) FROM item WHERE id = $1",
            )
            .bind(id)
            .bind(found)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert!(holds, "{found} is in the vector");
            let live = [trovato_kernel::models::stage::LIVE_STAGE_ID];
            let mut everyone = SearchVisibility::public(live);
            let mut own = SearchVisibility::public(live);
            own.own_unpublished_author = Some(author);
            everyone.admin_bypass = true;
            for who in [SearchVisibility::public(live), own, everyone] {
                let results = app
                    .state
                    .search()
                    .search_unrecorded(found, &who, 50, 0)
                    .await
                    .expect("search");
                assert_eq!(results.total, 0, "{found}");
                assert!(results.results.is_empty(), "{found}");
            }
        }
    });
}

// =============================================================================
// The plans
// =============================================================================

/// Every node of `plan`, depth first.
fn nodes(plan: &Value, all: &mut Vec<Value>) {
    all.push(plan.clone());
    for child in plan["Plans"].as_array().into_iter().flatten() {
        nodes(child, all);
    }
}

/// The statement each page runs, taken from the request: under each sort,
/// alone and with one type, on the first page, the next and the one before,
/// it is one scan of the sort's own index, sorts nothing and never reads
/// `item` whole, in a table the planner believes holds 10,000,000 media.
#[test]
fn every_page_is_one_index_scan_at_ten_million_media() {
    run_test(async {
        let app = planned_site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        // As a replica, so the triggers and the checks of another site's
        // author stay out of it: the plans read no value they would write.
        let mut seed = app.db.begin().await.unwrap();
        for sql in [
            "SET LOCAL session_replication_role = replica",
            "INSERT INTO tenant (id, name, machine_name) \
             SELECT md5('bg15h-site-' || n)::uuid, 'bg15h ' || n, 'bg15h-' || n \
             FROM generate_series(1, 4) n",
        ] {
            sqlx::query(sql).execute(&mut *seed).await.expect(sql);
        }
        // Half the media are this site's; a tenth of the rows are content.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind) \
             SELECT gen_random_uuid(), \
                    CASE WHEN n % 10 = 9 THEN 'page' \
                         ELSE (ARRAY['image','image','image','document','video'])[1 + n % 5] END, \
                    'Media ' || md5(n::text), $1, 1, 1600000000 + n * 60, \
                    1600000000 + (n * 7919 % 10000) * 60, 0, 0, '{}', 'en', \
                    CASE WHEN n % 2 = 0 THEN $2 ELSE md5('bg15h-site-' || (1 + n / 2 % 4))::uuid END, \
                    CASE WHEN n % 10 = 9 THEN 0 ELSE 5 END \
             FROM generate_series(1, 10000) n",
        )
        .bind(author)
        .bind(DEFAULT_TENANT_ID)
        .execute(&mut *seed)
        .await
        .expect("seed the media");
        seed.commit().await.unwrap();
        for sql in [
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "ANALYZE item",
            // The planner takes a table's rows for its pages now times
            // `reltuples / relpages`, so the ratio is what makes it read these
            // 10,000 rows as 11,000,000.
            "UPDATE pg_class SET reltuples = reltuples * 1100, relpages = relpages \
             WHERE oid = 'item'::regclass \
                OR oid IN (SELECT indexrelid FROM pg_index WHERE indrelid = 'item'::regclass)",
        ] {
            sqlx::query(sql).execute(&app.db).await.expect(sql);
        }

        for (sort, _, alone, with_type) in SORTS {
            for (filter, index) in [("", alone), ("&type=image", with_type)] {
                let first = format!("{ADMIN}?display=table&sort={sort}{filter}");
                let second = pager_link(&library(app, &first, &cookies).await, "next")
                    .expect("more than one page");
                let back = pager_link(&library(app, &second, &cookies).await, "prev")
                    .expect("a page before");
                for path in [first, second, back] {
                    let (_, statements) =
                        Box::pin(statements_of(library(app, &path, &cookies))).await;
                    let pages: Vec<&String> = statements
                        .iter()
                        .filter(|s| s.contains("kind = 5") && s.contains("ORDER BY"))
                        .collect();
                    assert_eq!(pages.len(), 1, "{path}: one statement: {statements:#?}");
                    assert!(
                        !statements.iter().any(|s| s.contains("OFFSET")),
                        "{path}: {statements:#?}"
                    );
                    // Unbound: the generic plan is the one a kept statement
                    // settles on.
                    use sqlx::Row;
                    let plan: Value = sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                        "EXPLAIN (GENERIC_PLAN, FORMAT JSON) {}",
                        pages[0]
                    )))
                    .fetch_one(&app.db)
                    .await
                    .expect("explain the statement")
                    .get(0);
                    let mut all = Vec::new();
                    nodes(&plan[0]["Plan"], &mut all);
                    let scans: Vec<&Value> = all
                        .iter()
                        .filter(|n| n["Relation Name"] == "item")
                        .collect();
                    assert_eq!(scans.len(), 1, "{path}: {plan:#}");
                    assert!(
                        matches!(
                            scans[0]["Node Type"].as_str(),
                            Some("Index Scan" | "Index Only Scan")
                        ),
                        "{path}: {plan:#}"
                    );
                    assert_eq!(scans[0]["Index Name"], index, "{path}: {plan:#}");
                    assert!(
                        !all.iter().any(|n| {
                            n["Node Type"]
                                .as_str()
                                .is_some_and(|t| t.contains("Sort") || t == "Seq Scan")
                        }),
                        "{path}: {plan:#}"
                    );
                    println!(
                        "{path}\n  {} / {} {} on {}",
                        plan[0]["Plan"]["Node Type"].as_str().unwrap_or_default(),
                        scans[0]["Node Type"].as_str().unwrap_or_default(),
                        scans[0]["Scan Direction"].as_str().unwrap_or_default(),
                        index
                    );
                }
            }
        }
    });
}
