#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a search is not let do: ask for more words than it takes, or run on and on. And
//! the search pages that are cached, which go when cron makes the entries of comments.
//!
//! On an app and a database of its own, because one test holds a table every search
//! reads. Requires Postgres and Redis.

mod common;
#[path = "common/comment_fields.rs"]
#[allow(dead_code)]
mod fields;

use axum::http::StatusCode;
use common::comments::Seed;
use common::{TestApp, run_test};
use fields::{get, host_of, host_type, suffix};
use serde_json::json;
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// One test holds a table that every search reads, so each has the app to itself.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg11p11_limits").await;
                let url = db.url();
                db.drop_at_exit();
                TestApp::for_site(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 10;
                    config.runtime.page_cache.ttl_secs = 300;
                })
                .await
            })
        })
        .join()
        .expect("the app's thread panicked")
    })
}

async fn token() -> String {
    let (name, _) = common::owned_login(app(), "bg11p11-limits", true).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app().db)
        .await
        .unwrap();
    common::tool_token(app(), id).await
}

/// More words than a search takes are refused with a sentence that says so, on the page,
/// in the API and by the tool. As many as it takes, or one typed often, are not.
#[test]
fn too_many_words_are_refused_and_the_person_is_told() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let most = trovato_kernel::search::MAX_WORDS;
        let words = |count: usize| -> String {
            let words: Vec<String> = (0..count).map(|n| format!("w{n}")).collect();
            words.join("+")
        };
        let told = format!("at most {most} different words or phrases");
        let token = token().await;
        for (query, refused) in [
            (words(most + 1), true),
            (words(most), false),
            (vec!["harbour"; most * 2].join("+"), false),
        ] {
            let page = get(app(), "", &format!("/search?engine=server&q={query}")).await;
            let said = page.html.contains(&told);
            assert_eq!(said, refused, "{query}: {}", page.html);
            assert_eq!(page.status == StatusCode::BAD_REQUEST, refused, "{query}");
            assert_eq!(
                page.html.contains("search-summary"),
                !refused,
                "{query}: {} {}",
                page.status,
                page.html
            );

            let api = get(app(), "", &format!("/api/v1/search?q={query}")).await;
            assert_eq!(api.status == StatusCode::BAD_REQUEST, refused, "{query}");
            assert_eq!(api.html.contains(&told), refused, "{}", api.html);

            let input = json!({ "query": query.replace('+', " ") });
            let (status, body) = common::call_tool(app(), &token, "search_query", input).await;
            assert_eq!(status.is_success(), !refused, "{query}: {body}");
            assert_eq!(body.to_string().contains(&told), refused, "{body}");
        }
    });
}

/// A search that takes too long is given up, and the answer is a page or an error a
/// person can read: 503, not a bare failure. The next search is answered.
#[test]
fn a_search_that_takes_too_long_is_given_up() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let token = token().await;
        get(app(), "", "/search?engine=server&q=warm").await;
        // What a search waits for counts as its time.
        let mut gate = app().db.begin().await.unwrap();
        sqlx::query("LOCK TABLE comment_search_fields IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *gate)
            .await
            .unwrap();
        let (page, api, (status, tool)) = tokio::join!(
            get(app(), "", "/search?engine=server&q=harbour&type=page"),
            get(app(), "", "/api/v1/search?q=harbour"),
            common::call_tool(app(), &token, "search_query", json!({ "query": "harbour" })),
        );
        gate.rollback().await.unwrap();
        let tool = tool.to_string();
        for (status, body) in [
            (page.status, &page.html),
            (api.status, &api.html),
            (status, &tool),
        ] {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
            assert!(body.contains("took too long"), "{body}");
        }
        // The page is whole, and the words are there to change.
        assert!(page.html.contains("value=\"harbour\""), "{}", page.html);
        assert!(!page.html.contains("search-summary"), "{}", page.html);
        let after = get(app(), "", "/search?engine=server&q=harbour").await;
        assert_eq!(after.status, StatusCode::OK, "{}", after.html);
    });
}

/// How often the cached search pages of the site were purged.
async fn search_purges() -> i64 {
    trovato_kernel::edge_cache::drain_now(&app().state).await;
    let mut redis = app()
        .state
        .redis()
        .get_multiplexed_async_connection()
        .await
        .expect("connect to Redis");
    let site = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
    let count: Option<i64> = redis::cmd("HGET")
        .arg(trovato_kernel::cache::page::TAGS_KEY)
        .arg(trovato_kernel::edge_cache::tags::search_tag(site))
        .query_async(&mut redis)
        .await
        .expect("read the purges");
    count.unwrap_or(0)
}

/// The run that makes the entries that wait purges the cached search pages, which were
/// drawn without them.
#[test]
fn making_the_entries_that_wait_purges_the_search_pages() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let item_type = host_type(app(), None).await;
        let host = host_of(app(), &item_type, "plain").await;
        let word = format!("top{}", suffix());
        let top = Seed::new(host, Uuid::nil(), &word).store(&app().db).await;
        for waits in [
            "INSERT INTO comment_search_pending (host_id, thread, after) \
             SELECT host_id, thread, thread FROM item WHERE id = $1",
            "INSERT INTO comment_search_fields (tenant_id, type, names) \
             SELECT tenant_id, type, ARRAY['note'] FROM item WHERE id = $1",
        ] {
            sqlx::query(waits)
                .bind(top)
                .execute(&app().db)
                .await
                .unwrap();
            let before = search_purges().await;
            app().state.cron().drain_comment_entries().await.unwrap();
            assert!(search_purges().await > before, "no search page was purged");
        }
    });
}
