// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The media library's filters and the browse API (BG15 part 8).
//!
//! Each filter of `/admin/content/media` narrows the list: type, status,
//! language, another author, "mine", missing alt text and words. A filter the
//! sort's index does not hold examines at most 5,000 rows a page: one that
//! matches a single row in 6,000 shows "continue searching" from the 5,000th
//! row, which finds it, and a word that matches more than 1,000 rows shows a
//! full page of them and pages on to the rest. "Mine", newest first, is one
//! scan of its own index on the real statistics of 20,000 rows of ten sites.
//!
//! `GET /api/v1/media/browse` keeps every key an entry had, adds the media
//! item's, pages by `after` and refuses `page=2`; another person's
//! unpublished media item that nothing uses is listed to a holder of `access
//! media overview`, `edit any media` or `administer media` alone, and a
//! person without them still gets their own uploads and the media an item
//! they may view uses.
//!
//! The tests share a scratch database of this binary's own, but the 6,000
//! rows one filter matches once and the statistics that are rewritten, which
//! share another: nobody else's media may lead that first page. Both go when
//! the process exits.
//!
//! Requires Postgres + Redis.

mod common;

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, Item};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const ADMIN: &str = "/admin/content/media";
const OVERVIEW: &str = "access media overview";
const BROWSE: &str = "/api/v1/media/browse";

// =============================================================================
// The sites
// =============================================================================

/// The site the small tests share.
fn site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE, "mlfshared")
}

/// The site of the 6,000 media items one filter matches once, newer than any
/// other of its media, and of the statistics that are rewritten.
fn seeded_site() -> &'static TestApp {
    static SITE: OnceLock<TestApp> = OnceLock::new();
    on(&SITE, "mlfseeded")
}

fn on(cell: &'static OnceLock<TestApp>, label: &'static str) -> &'static TestApp {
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
        std::thread::spawn(move || handle.block_on(build_site(label)))
            .join()
            .expect("the site was not built")
    })
}

async fn build_site(label: &str) -> TestApp {
    let db = common::migrated_db::migrated_scratch_db(label).await;
    trovato_kernel::plugin::status::install_plugin(db.pool(), "trovato_media", "1.0.0")
        .await
        .expect("install trovato_media");
    let database_url = db.url();
    db.keep_until_exit().await;
    let app = TestApp::with_config(|config| {
        config.database_url = database_url;
        config.plugins_dirs = vec![common::project_root().join("plugins")];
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
    common::user_holding(app, "bg15i", permissions).await
}

/// The name of the account `id`.
async fn name_of(app: &TestApp, id: Uuid) -> String {
    sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// What a test media item is.
struct Media<'a> {
    author: Uuid,
    item_type: &'a str,
    title: &'a str,
    status: i16,
    language: &'a str,
    at: i64,
    fields: Value,
}

/// A media item written as a row through the item's triggers, and removed
/// when the test ends.
async fn media(app: &'static TestApp, m: Media<'_>) -> Uuid {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: m.item_type.to_string(),
            title: m.title.to_string(),
            author_id: m.author,
            status: Some(m.status),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(m.fields),
            stage_id: None,
            language: Some(m.language.to_string()),
            log: None,
        },
    )
    .await
    .expect("create a media item");
    sqlx::query("UPDATE item SET created = $2, changed = $2 WHERE id = $1")
        .bind(item.id)
        .bind(m.at)
        .execute(&app.db)
        .await
        .expect("date the media item");
    let id = item.id;
    defer_cleanup(move || async move {
        for sql in [
            "UPDATE file_managed SET media_id = NULL WHERE media_id = $1",
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&app.db).await;
        }
    });
    id
}

/// GET `path` as a browser does: the status and the page.
async fn get(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let request = Request::get(path)
        .header(header::ACCEPT, "text/html")
        .header("x-forwarded-for", test_ip_for(cookies))
        .body(Body::empty())
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A page of the library, which must answer 200.
async fn library(app: &TestApp, path: &str, cookies: &str) -> String {
    let (status, page) = get(app, path, cookies).await;
    assert_eq!(status, StatusCode::OK, "{path}: {page}");
    page
}

/// The media items a page lists, in order: each name carries `row-<id>`.
fn listed(page: &str) -> Vec<Uuid> {
    page.split("id=\"row-")
        .skip(1)
        .map(|rest| Uuid::parse_str(&rest[..36]).expect("a row's id is a media item's"))
        .collect()
}

/// The address of the link whose text is `text`, as a browser reads it.
fn link_named(page: &str, text: &str) -> Option<String> {
    let at = page.find(&format!(">{text}</a>"))?;
    let tag = &page[page[..at].rfind("<a ").expect("the link's start")..at];
    let href = tag.split("href=\"").nth(1).expect("the link's address");
    Some(
        href[..href.find('"').unwrap()]
            .replace("&#x2F;", "/")
            .replace("&amp;", "&"),
    )
}

/// The library's "next" link, as a browser reads it.
fn next_link(page: &str) -> Option<String> {
    let at = page.find("rel=\"next\"")?;
    let tag = &page[page[..at].rfind("<a ").expect("the link's start")..];
    let tag = &tag[..tag.find('>').unwrap()];
    let href = tag.split("href=\"").nth(1).expect("the link's address");
    Some(
        href[..href.find('"').unwrap()]
            .replace("&#x2F;", "/")
            .replace("&amp;", "&"),
    )
}

/// Which of `ids` do not hold `predicate`, a fixed SQL text over the `item`
/// row that reads `$2`.
async fn breaking(app: &TestApp, ids: &[Uuid], predicate: &str, arg: &str) -> Vec<Uuid> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM item WHERE id = ANY($1) AND NOT COALESCE(({predicate}), false) \
         AND $2::text IS NOT DISTINCT FROM $2"
    )))
    .bind(ids)
    .bind(arg)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// A word no English rule changes, and nobody else's.
fn word(what: &str) -> String {
    format!("{what}{}", &Uuid::now_v7().simple().to_string()[20..])
}

// =============================================================================
// The filters
// =============================================================================

/// Each filter lists what holds it and nothing else: of this test's six media
/// items, those it names, and every row on the page holds it. "Missing alt
/// text" lists images with no alternative text that are not decorative,
/// published or not.
#[test]
fn each_filter_narrows_the_library() {
    run_test(async {
        let app = site();
        let (viewer, cookies) = holder(app, &[OVERVIEW]).await;
        let (other, _) = holder(app, &[]).await;
        let other_name = name_of(app, other).await;
        // French is a language of this site alone: the database is this
        // binary's own.
        sqlx::query(
            "INSERT INTO language (id, label) VALUES ('fr', 'French') ON CONFLICT DO NOTHING",
        )
        .execute(&app.db)
        .await
        .expect("add French");
        // Newer than every other test's, so these lead each first page.
        let future = chrono::Utc::now().timestamp() + 5_000_000;
        let (kestrel, caption_word) = (word("zk"), word("zc"));
        let caption = json!({ "value": format!("<p>{caption_word} at dusk</p>"),
                              "format": "filtered_html" });
        let make = |author, item_type, title: String, status, language, at, fields| async move {
            let m = Media {
                author,
                item_type,
                title: &title,
                status,
                language,
                at,
                fields,
            };
            media(app, m).await
        };
        let described = make(
            viewer,
            "image",
            format!("{kestrel} boat"),
            1,
            "en",
            future,
            json!({ "alt": "A red boat" }),
        )
        .await;
        let hidden_bare = make(
            other,
            "image",
            "Heron".into(),
            0,
            "fr",
            future - 1,
            json!({ "alt": "", "decorative": false, "caption": caption }),
        )
        .await;
        let decorative = make(
            other,
            "image",
            "Border".into(),
            1,
            "en",
            future - 2,
            json!({ "decorative": true }),
        )
        .await;
        let paper = make(
            viewer,
            "document",
            "Osprey".into(),
            0,
            "fr",
            future - 3,
            json!({}),
        )
        .await;
        let described_too = make(
            other,
            "image",
            "Dusk".into(),
            1,
            "en",
            future - 4,
            json!({ "alt": { "value": "Evening" } }),
        )
        .await;
        let bare = make(
            other,
            "image",
            "Gull".into(),
            1,
            "en",
            future - 5,
            json!({}),
        )
        .await;
        let ours = [
            described,
            hidden_bare,
            decorative,
            paper,
            described_too,
            bare,
        ];

        let missing_alt = "type = 'image' \
             AND COALESCE(btrim(CASE jsonb_typeof(fields->'alt') WHEN 'object' \
                 THEN fields->'alt'->>'value' ELSE fields->>'alt' END), '') = '' \
             AND COALESCE(fields->>'decorative', 'false') NOT IN ('true', '1')";
        let viewer_id = viewer.to_string();
        let other_id = other.to_string();
        let cases: Vec<(String, Vec<Uuid>, &str, &str)> = vec![
            ("type=document".into(), vec![paper], "type = $2", "document"),
            (
                "status=0".into(),
                vec![hidden_bare, paper],
                "status = 0",
                "",
            ),
            (
                "status=1".into(),
                vec![described, decorative, described_too, bare],
                "status = 1",
                "",
            ),
            (
                "language=fr".into(),
                vec![hidden_bare, paper],
                "language = $2",
                "fr",
            ),
            (
                format!("author={other_name}"),
                vec![hidden_bare, decorative, described_too, bare],
                "author_id = $2::uuid",
                &other_id,
            ),
            (
                "mine=1".into(),
                vec![described, paper],
                "author_id = $2::uuid",
                &viewer_id,
            ),
            (
                "alt=missing".into(),
                vec![hidden_bare, bare],
                missing_alt,
                "",
            ),
            (
                format!("q={kestrel}"),
                vec![described],
                "search_vector @@ plainto_tsquery('english', $2)",
                &kestrel,
            ),
            (
                format!("q={caption_word}"),
                vec![hidden_bare],
                "search_vector @@ plainto_tsquery('english', $2)",
                &caption_word,
            ),
            (
                "type=image&status=0".into(),
                vec![hidden_bare],
                "type = 'image' AND status = 0",
                "",
            ),
            (
                "mine=1&type=document".into(),
                vec![paper],
                "type = 'document' AND author_id = $2::uuid",
                &viewer_id,
            ),
        ];
        for (filter, expected, predicate, arg) in cases {
            let path = format!("{ADMIN}?display=table&{filter}");
            let page = library(app, &path, &cookies).await;
            let rows = listed(&page);
            let mine: Vec<Uuid> = rows
                .iter()
                .copied()
                .filter(|id| ours.contains(id))
                .collect();
            assert_eq!(mine, expected, "{filter}: this test's rows, in order");
            let wrong = breaking(app, &rows, predicate, arg).await;
            assert!(
                wrong.is_empty(),
                "{filter}: rows that do not match: {wrong:?}"
            );
            assert!(!page.contains("No media matches this filter."), "{filter}");
        }

        // A filter keeps itself on the sorts' links and in its form.
        let page = library(
            app,
            &format!("{ADMIN}?display=table&status=0&mine=1"),
            &cookies,
        )
        .await;
        let by_name = link_named(&page, "Name, A to Z").expect("the sort by name");
        assert!(by_name.contains("status=0"), "{by_name}");
        assert!(by_name.contains("mine=1"), "{by_name}");
        // Another author nobody has is nobody's media.
        let page = library(
            app,
            &format!(
                "{ADMIN}?display=table&author=nobody{}",
                Uuid::now_v7().simple()
            ),
            &cookies,
        )
        .await;
        assert!(listed(&page).is_empty());
        assert!(page.contains("No media matches this filter."));
    });
}

/// 6,000 media items, newest first, one of them unpublished and the oldest of
/// all: the first page of "unpublished" examines 5,000 rows, finds none, and
/// says so with "continue searching" from the 5,000th row examined; that link
/// finds the one.
#[test]
fn a_rare_match_continues_past_the_bound() {
    run_test(async {
        let app = seeded_site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        let mut seed = common::triggers::begin_without_triggers(&app.db, &["item"]).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind) \
             SELECT gen_random_uuid(), 'image', 'Shore ' || n, $1, \
                    CASE WHEN n = 0 THEN 0 ELSE 1 END, 1700000000 + n, 1700000000 + n, \
                    0, 0, '{}', 'en', $2, 5 \
             FROM generate_series(0, 5999) n",
        )
        .bind(author)
        .bind(DEFAULT_TENANT_ID)
        .execute(&mut *seed)
        .await
        .expect("seed the media");
        common::triggers::commit_with_triggers(seed, &["item"]).await;
        let seeded = |sql: &'static str| async move {
            sqlx::query_scalar::<_, Uuid>(sql)
                .bind(author)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let target = seeded("SELECT id FROM item WHERE author_id = $1 AND status = 0").await;
        let fifth_thousand =
            seeded("SELECT id FROM item WHERE author_id = $1 AND created = 1700001000").await;
        let app_db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE author_id = $1")
                .bind(author)
                .execute(&app_db)
                .await;
        });

        let first = library(app, &format!("{ADMIN}?display=table&status=0"), &cookies).await;
        assert!(listed(&first).is_empty(), "nothing in the first 5,000");
        assert!(
            !first.contains("No media matches this filter."),
            "the list goes on, so it is not empty"
        );
        let more = link_named(&first, "Continue searching").expect("continue searching");
        assert!(
            more.contains(&format!("after={fifth_thousand}.1700001000")),
            "it continues from the 5,000th row examined: {more}"
        );
        assert!(more.contains("status=0"), "it keeps the filter: {more}");
        let second = library(app, &more, &cookies).await;
        assert_eq!(listed(&second), [target], "the rest of the list holds it");
        assert!(link_named(&second, "Continue searching").is_none());
        assert!(next_link(&second).is_none(), "the list ends there");
    });
}

/// 3,600 media items, a word in the name of every third: its first page by name
/// is a full page of matches, after the 2,400 names before them, and its pages
/// hold all 1,200 once each, in the order of their names.
#[test]
fn a_common_word_pages_through_every_match() {
    run_test(async {
        let app = site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        // Nobody else's, and after "Harbour" by name.
        let beacon = word("zb");
        let mut seed = common::triggers::begin_without_triggers(&app.db, &["item"]).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind, search_vector) \
             SELECT gen_random_uuid(), 'image', t.title, $1, 1, 1600000000 + n, \
                    1600000000 + n, 0, 0, '{}', 'en', $2, 5, to_tsvector('english', t.title) \
             FROM generate_series(1, 3600) n, \
                  LATERAL (SELECT CASE WHEN n % 3 = 0 THEN $3 || ' ' ELSE 'Harbour ' END \
                                  || n AS title) t",
        )
        .bind(author)
        .bind(DEFAULT_TENANT_ID)
        .bind(&beacon)
        .execute(&mut *seed)
        .await
        .expect("seed the media");
        common::triggers::commit_with_triggers(seed, &["item"]).await;
        let app_db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE author_id = $1")
                .bind(author)
                .execute(&app_db)
                .await;
        });
        let expected: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE author_id = $1 AND title LIKE $2 || ' %' \
             ORDER BY lower(title), id",
        )
        .bind(author)
        .bind(&beacon)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(expected.len(), 1200);

        let mut at = format!("{ADMIN}?display=table&sort=name&q={beacon}");
        let mut rows = Vec::new();
        let mut pages = 0;
        loop {
            let page = library(app, &at, &cookies).await;
            let shown = listed(&page);
            pages += 1;
            assert!(pages <= 30, "the pager never ends: {at}");
            match next_link(&page) {
                Some(next) => {
                    assert_eq!(shown.len(), 50, "{at}: a full page of matches");
                    assert!(next.contains(&format!("q={beacon}")), "{next}");
                    at = next;
                }
                None => {
                    rows.extend(shown);
                    break;
                }
            }
            rows.extend(shown);
        }
        let seen: HashSet<Uuid> = rows.iter().copied().collect();
        assert_eq!(seen.len(), rows.len(), "a row came twice");
        assert_eq!(rows, expected, "every match once, by name");
    });
}

/// Every node of `plan`, depth first.
fn nodes(plan: &Value, all: &mut Vec<Value>) {
    all.push(plan.clone());
    for child in plan["Plans"].as_array().into_iter().flatten() {
        nodes(child, all);
    }
}

/// "Mine", newest first, is one scan of its own index, on the first page and
/// the next, on the real statistics of 20,000 rows of ten sites and six
/// authors: it sorts nothing and never reads `item` whole.
#[test]
fn mine_newest_is_one_scan_of_its_index() {
    run_test(async {
        let app = seeded_site();
        let (author, cookies) = holder(app, &[OVERVIEW]).await;
        let mut others = Vec::new();
        for _ in 0..5 {
            others.push(holder(app, &[]).await.0);
        }
        sqlx::query(
            "INSERT INTO tenant (id, name, machine_name) \
             SELECT md5('bg15i-site-' || n)::uuid, 'bg15i ' || n, 'bg15i-' || n \
             FROM generate_series(1, 9) n",
        )
        .execute(&app.db)
        .await
        .expect("seed the other sites");
        let mut seed = common::triggers::begin_without_triggers(&app.db, &["item"]).await;
        // One row in ten is this site's, one in two hundred the viewer's, the
        // rest five other people's.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind) \
             SELECT gen_random_uuid(), \
                    CASE WHEN n % 10 = 9 THEN 'page' \
                         ELSE (ARRAY['image','image','image','document','video'])[1 + n / 10 % 5] END, \
                    'Media ' || md5(n::text), \
                    CASE WHEN n % 200 = 0 THEN $1 ELSE ($3::uuid[])[1 + n % 5] END, \
                    1, 1600000000 + (n * 7919 % 20000) * 60, \
                    1600000000 + (n * 104729 % 20000) * 60, 0, 0, '{}', 'en', \
                    CASE WHEN n % 10 = 0 THEN $2 ELSE md5('bg15i-site-' || (n % 10))::uuid END, \
                    CASE WHEN n % 10 = 9 THEN 0 ELSE 5 END \
             FROM generate_series(1, 20000) n",
        )
        .bind(author)
        .bind(DEFAULT_TENANT_ID)
        .bind(&others)
        .execute(&mut *seed)
        .await
        .expect("seed the media");
        common::triggers::commit_with_triggers(seed, &["item"]).await;
        for sql in [
            "ALTER TABLE item SET (autovacuum_enabled = false)",
            "ANALYZE item",
        ] {
            // The site's own field index builds analyze `item` in the
            // background, and Postgres may end either statement to break the
            // deadlock: the test's is asked again.
            let mut attempt = 0;
            loop {
                attempt += 1;
                match sqlx::query(sql).execute(&app.db).await {
                    Ok(_) => break,
                    Err(e) if common::shared_type::ended_a_deadlock(&e) && attempt < 20 => {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    Err(e) => panic!("{sql}: {e}"),
                }
            }
        }

        let first = format!("{ADMIN}?display=table&mine=1");
        let second = next_link(&library(app, &first, &cookies).await).expect("a second page");
        for path in [first, second] {
            let (_, statements) = Box::pin(statements_of(library(app, &path, &cookies))).await;
            let pages: Vec<&String> = statements
                .iter()
                .filter(|s| s.contains("kind = 5") && s.contains("ORDER BY"))
                .collect();
            assert_eq!(pages.len(), 1, "{path}: one statement: {statements:#?}");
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
            assert_eq!(
                scans[0]["Index Name"], "idx_item_media_author_created",
                "{path}: {plan:#}"
            );
            assert!(
                !all.iter().any(|n| {
                    n["Node Type"]
                        .as_str()
                        .is_some_and(|t| t.contains("Sort") || t == "Seq Scan")
                }),
                "{path}: {plan:#}"
            );
        }
    });
}

// =============================================================================
// The browse API
// =============================================================================

/// A picture of four pixels.
fn png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(4, 4, |x, y| image::Rgb([x as u8 * 60, y as u8 * 60, 0]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Upload `name` for `owner`, marked permanent, removed when the test ends:
/// its id and uri.
async fn upload(
    app: &'static TestApp,
    owner: Uuid,
    name: &str,
    mime: &str,
    body: &[u8],
) -> (Uuid, String) {
    let up = app
        .state
        .files()
        .upload(owner, name, mime, body)
        .await
        .expect("upload");
    let files = app.state.files().clone();
    let id = up.id;
    defer_cleanup(move || async move {
        let _ = files.delete(id).await;
    });
    app.state
        .files()
        .mark_permanent(up.id)
        .await
        .expect("mark permanent");
    (up.id, up.uri)
}

/// GET the browse API as `cookies`: the status and the answer.
async fn browse(app: &TestApp, cookies: &str, query: &str) -> (StatusCode, Value) {
    let response = app
        .request_with_cookies(
            Request::get(format!("{BROWSE}?{query}"))
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Every file name the browse API lists `cookies` for `q`, by following
/// `next` one entry at a time.
async fn browsed_by_after(app: &TestApp, cookies: &str, q: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut query = format!("q={q}&per_page=1&sort=name");
        if let Some(token) = &after {
            query.push_str("&after=");
            query.push_str(
                &url::form_urlencoded::byte_serialize(token.as_bytes()).collect::<String>(),
            );
        }
        let (status, answer) = browse(app, cookies, &query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {answer}");
        let data = answer["data"].as_array().expect("data");
        assert!(data.len() <= 1, "{query}: one a page");
        names.extend(
            data.iter()
                .map(|e| e["filename"].as_str().unwrap().to_string()),
        );
        assert!(names.len() <= 10, "the pages never end");
        match answer["next"].as_str() {
            Some(token) => after = Some(token.to_string()),
            None => {
                assert!(
                    answer.get("next").is_some(),
                    "`next` is always there: {answer}"
                );
                return names;
            }
        }
    }
}

/// The browse API: today's keys and the media item's, `after` and `next`,
/// `page=2` refused, and who is listed what.
#[test]
fn the_browse_api_lists_media_by_cursor() {
    run_test(async {
        let app = site();
        let marker = word("bgbrowse");
        let (uploader, _) = holder(app, &[]).await;
        let (plain, plain_cookies) = holder(app, &[]).await;
        let mut seers = Vec::new();
        for permission in [OVERVIEW, "edit any media", "administer media"] {
            seers.push((permission, holder(app, &[permission]).await.1));
        }
        let now = chrono::Utc::now().timestamp();

        // Another person's unpublished image that nothing uses.
        let hidden_name = format!("{marker}-hidden.png");
        let (hidden_file, hidden_uri) =
            upload(app, uploader, &hidden_name, "image/png", &png()).await;
        let hidden = media(
            app,
            Media {
                author: uploader,
                item_type: "image",
                title: "A quiet harbour",
                status: 0,
                language: "en",
                at: now,
                fields: json!({ "file": hidden_file.to_string(), "alt": "A quiet harbour at dawn",
                                "decorative": false }),
            },
        )
        .await;
        sqlx::query("UPDATE file_managed SET media_id = $2 WHERE id = $1")
            .bind(hidden_file)
            .bind(hidden)
            .execute(&app.db)
            .await
            .unwrap();
        // The plain person's own upload.
        let own_name = format!("{marker}-own.txt");
        upload(app, plain, &own_name, "text/plain", b"own").await;
        // Another person's file that a published item anyone may view uses.
        let used_name = format!("{marker}-used.txt");
        let (_, used_uri) = upload(app, uploader, &used_name, "text/plain", b"used").await;
        let doc = format!("bg15idoc{}", &Uuid::now_v7().simple().to_string()[20..]);
        app.state
            .content_types()
            .create(&doc, "BG15i doc", None, json!({ "fields": [] }))
            .await
            .expect("create a content type");
        let user = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: doc.clone(),
                    title: format!("{marker} page"),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({ "note": { "value": used_uri } })),
                    stage_id: None,
                    language: Some("en".to_string()),
                    log: None,
                },
                &UserContext::administrator(Uuid::nil(), vec![]),
            )
            .await
            .expect("create the item that uses the file")
            .id;
        let (app_db, doc_type) = (app.db.clone(), doc.clone());
        defer_cleanup(move || async move {
            let adopted: Vec<Uuid> = sqlx::query_scalar(
                "SELECT media_id FROM file_managed WHERE uri = $1 AND media_id IS NOT NULL",
            )
            .bind(&used_uri)
            .fetch_all(&app_db)
            .await
            .unwrap_or_default();
            let _ = sqlx::query("UPDATE file_managed SET media_id = NULL WHERE uri = $1")
                .bind(&used_uri)
                .execute(&app_db)
                .await;
            let ids: Vec<Uuid> = adopted.into_iter().chain([user]).collect();
            for sql in [
                "DELETE FROM item_reference WHERE source_id = ANY($1) OR target_id = ANY($1)",
                "UPDATE item SET current_revision_id = NULL WHERE id = ANY($1)",
                "DELETE FROM item_revision WHERE item_id = ANY($1)",
                "DELETE FROM item WHERE id = ANY($1)",
            ] {
                let _ = sqlx::query(sql).bind(&ids).execute(&app_db).await;
            }
            let _ = common::remove_type(&app_db, &doc_type).await;
        });
        let _ = hidden_uri;

        // Every key an entry had, and the media item's.
        let (status, answer) = browse(app, &seers[0].1, &format!("q={marker}&per_page=100")).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        for key in ["data", "total", "page", "per_page", "next"] {
            assert!(
                answer.get(key).is_some(),
                "the answer has `{key}`: {answer}"
            );
        }
        let entry = answer["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["filename"] == hidden_name.as_str())
            .unwrap_or_else(|| panic!("the hidden image is listed: {answer}"))
            .clone();
        for key in [
            "id",
            "filename",
            "mime_type",
            "size",
            "url",
            "thumbnail_url",
            "created",
            "media_id",
            "type",
            "alt",
            "decorative",
        ] {
            assert!(entry.get(key).is_some(), "an entry has `{key}`: {entry}");
        }
        assert_eq!(entry["id"], hidden_file.to_string(), "`id` is the file's");
        assert_eq!(entry["mime_type"], "image/png");
        let path = hidden_uri_path(&hidden_uri);
        assert!(
            entry["url"].as_str().unwrap().ends_with(&path),
            "`url` is the file's: {entry}"
        );
        assert_eq!(entry["media_id"], hidden.to_string());
        assert_eq!(entry["type"], "image");
        assert_eq!(entry["alt"], "A quiet harbour at dawn");
        assert_eq!(entry["decorative"], false);

        // Numbered pages are gone past the first.
        let (status, _) = browse(app, &seers[0].1, &format!("q={marker}&page=2")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "page=2");
        let (status, _) = browse(app, &seers[0].1, &format!("q={marker}&page=1")).await;
        assert_eq!(status, StatusCode::OK, "page=1");

        // Who is listed what, page by page through `after`.
        let set = |names: &[&String]| names.iter().map(|n| (*n).clone()).collect::<BTreeSet<_>>();
        for (permission, cookies) in &seers {
            let names = browsed_by_after(app, cookies, &marker).await;
            let unique: BTreeSet<String> = names.iter().cloned().collect();
            assert_eq!(
                unique.len(),
                names.len(),
                "{permission}: an entry came twice"
            );
            assert!(
                unique.is_superset(&set(&[&hidden_name, &used_name])),
                "{permission}: {names:?}"
            );
        }
        let names = browsed_by_after(app, &plain_cookies, &marker).await;
        assert_eq!(
            names.iter().cloned().collect::<BTreeSet<_>>(),
            set(&[&own_name, &used_name]),
            "a person without the media permissions: their own and what they may view uses"
        );
    });
}

/// The path of a `local://` uri, as its address ends.
fn hidden_uri_path(uri: &str) -> String {
    uri.strip_prefix("local://").unwrap_or(uri).to_string()
}
