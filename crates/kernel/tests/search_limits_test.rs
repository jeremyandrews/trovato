#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What a search is not let do: ask for more words than it takes, or run on and on. And
//! the search pages that are cached, which go when cron makes the entries of comments.
//!
//! On an app and a database of its own, because one test holds a table every search
//! reads. Requires Postgres and Redis.

mod common;
#[path = "common/comment_fields.rs"]
mod fields;

use axum::http::StatusCode;
use common::comments::Seed;
use common::{TestApp, run_test};
use fields::{comment_type, get, host_of, host_type, suffix, text};
use serde_json::{Value, json};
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
            // Words too common to be indexed ask for nothing, and count for nothing.
            (format!("the+{}+and+of+is+to", words(most)), false),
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

/// What says something else of its fields in the row of `comment_type`, written as a server
/// of the release before does: it knows nothing of search entries.
async fn write_fields(comment_type: &str, fields: impl Fn(&mut Vec<Value>)) {
    for table in ["site_item_type", "item_type"] {
        let found: Option<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT settings FROM {table} WHERE type = $1"
        )))
        .bind(comment_type)
        .fetch_optional(&app().db)
        .await
        .unwrap();
        let Some(mut settings) = found else {
            continue;
        };
        fields(settings["fields"].as_array_mut().unwrap());
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET settings = $2 WHERE type = $1"
        )))
        .bind(comment_type)
        .bind(settings)
        .execute(&app().db)
        .await
        .unwrap();
        return;
    }
    panic!("there is no type {comment_type}");
}

async fn remove_field(comment_type: &str, name: &str) {
    write_fields(comment_type, |fields| {
        fields.retain(|f| f["field_name"] != name);
    })
    .await;
}

/// A comment of `comment_type` on `host` whose fields hold `values`.
async fn holding(host: Uuid, comment_type: &str, values: &Value) -> Uuid {
    let id = Seed::new(host, Uuid::nil(), "plain").store(&app().db).await;
    sqlx::query("UPDATE item SET type = $2, fields = fields || $3 WHERE id = $1")
        .bind(id)
        .bind(comment_type)
        .bind(values)
        .execute(&app().db)
        .await
        .expect("give the comment its values");
    id
}

/// How many items a search for `word` finds.
async fn total(word: &str) -> i64 {
    let answer = get(app(), "", &format!("/api/v1/search?q={word}")).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.html);
    answer.json()["total"].as_i64().expect("a total")
}

/// How many comments of `comment_type` have `word` in their entry.
async fn entries_with(comment_type: &str, word: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM item WHERE type = $1 \
         AND search_vector @@ plainto_tsquery('english', $2)",
    )
    .bind(comment_type)
    .bind(word)
    .fetch_one(&app().db)
    .await
    .unwrap()
}

/// The names of the fields of `comment_type` whose entries wait.
async fn waiting(comment_type: &str) -> Option<Vec<String>> {
    sqlx::query_scalar(
        "SELECT ARRAY(SELECT unnest(names) ORDER BY 1) FROM comment_search_fields WHERE type = $1",
    )
    .bind(comment_type)
    .fetch_optional(&app().db)
    .await
    .unwrap()
}

/// A field that a server of the release before removes is noted by the database: the
/// search leaves its words out at once, and cron takes them out of the entries. So it is
/// with the site's own type, the shared one, and the site's that is deleted.
#[test]
fn a_type_that_an_older_server_changes_is_followed() {
    run_test(async {
        let _alone = ALONE.lock().await;
        for which in ["own", "shared", "back"] {
            let comments = comment_type(app(), &[text("note", "Note")]).await;
            let item_type = host_type(app(), Some(&comments)).await;
            let host = host_of(app(), &item_type, "plain").await;
            let own = |sql: &'static str| sqlx::query(sql).bind(comments.clone());
            own("DELETE FROM site_item_type WHERE type = $1")
                .execute(&app().db)
                .await
                .unwrap();
            if which != "shared" {
                own(
                    "INSERT INTO site_item_type (tenant_id, type, label, has_title, plugin, \
                                                 settings, kind) \
                     SELECT (SELECT id FROM tenant ORDER BY created LIMIT 1), type, label, \
                            has_title, plugin, settings, kind FROM item_type WHERE type = $1",
                )
                .execute(&app().db)
                .await
                .expect("the site's own");
            }
            let word = format!("noted{}", suffix());
            if which == "back" {
                // The shipped type is without the field, which the site added.
                let bare = "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', \
                            (SELECT jsonb_agg(f) FROM jsonb_array_elements(settings->'fields') f \
                             WHERE f->>'field_name' <> 'note')) WHERE type = $1";
                own(bare).execute(&app().db).await.unwrap();
            }
            holding(host, &comments, &json!({ "note": word })).await;
            assert_eq!(total(&word).await, 1, "{which}");
            assert_eq!(waiting(&comments).await, None, "{which}");
            if which == "back" {
                own("DELETE FROM site_item_type WHERE type = $1")
                    .execute(&app().db)
                    .await
                    .unwrap();
            } else {
                remove_field(&comments, "note").await;
            }
            // Nobody told the page cache, and the API has none.
            assert_eq!(total(&word).await, 0, "{which}");
            app().state.cron().drain_comment_entries().await.unwrap();
            assert_eq!(waiting(&comments).await, None, "{which}");
            assert_eq!(entries_with(&comments, &word).await, 0, "{which}");
            assert_eq!(total(&word).await, 0, "{which}");
        }
    });
}

/// Only what an entry reads of a field is noted: that it is there, its kind, the labels
/// of its values and its limits.
#[test]
fn a_field_is_noted_when_what_it_says_may_change() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let listed = |label: &str| {
            json!({ "field_name": "listed", "field_type": "List", "label": "Listed",
                    "settings": { "allowed_values": [{ "key": "a", "label": label }] } })
        };
        let extra = [
            text("kept", "Old"),
            text("limited", "Limited"),
            text("gone", "Gone"),
            listed("One"),
        ];
        let comments = comment_type(app(), &extra).await;
        let item_type = host_type(app(), Some(&comments)).await;
        let host = host_of(app(), &item_type, "plain").await;
        write_fields(&comments, |fields| fields.push(text("early", "Early"))).await;
        assert_eq!(waiting(&comments).await, None, "no comment is of the type");
        holding(host, &comments, &json!({ "kept": "harbour" })).await;
        write_fields(&comments, |fields| {
            for f in fields.iter_mut().filter(|f| f["field_name"] == "kept") {
                f["label"] = json!("New");
                f["settings"]["filterable"] = json!(true);
            }
        })
        .await;
        assert_eq!(waiting(&comments).await, None, "the same words");
        write_fields(&comments, |fields| {
            fields.retain(|f| f["field_name"] != "gone" && f["field_name"] != "listed");
            for f in fields.iter_mut().filter(|f| f["field_name"] == "limited") {
                f["settings"]["access"] = json!({ "view": true });
            }
            fields.extend([text("new", "New"), listed("Two")]);
        })
        .await;
        let noted = ["gone", "limited", "listed", "new"].map(str::to_string);
        assert_eq!(waiting(&comments).await, Some(noted.to_vec()));
        app().state.cron().drain_comment_entries().await.unwrap();
        assert_eq!(waiting(&comments).await, None);
    });
}

/// A run that makes entries is stopped part way, and the type changes again: the words of
/// neither field are found at any time, and in the end no entry has them.
#[test]
fn a_type_that_changes_again_while_its_entries_are_made_begins_again() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let two = [text("first", "First"), text("second", "Second")];
        let comments = comment_type(app(), &two).await;
        let item_type = host_type(app(), Some(&comments)).await;
        let host = host_of(app(), &item_type, "plain").await;
        let [first, second] = ["first", "second"].map(|f| format!("{f}{}", suffix()));
        let held = json!({ "first": first, "second": second });
        for _ in 0..5 {
            holding(host, &comments, &held).await;
        }
        let batch = async || -> Option<i64> {
            sqlx::query_scalar("SELECT comment_entries_of_fields(2)")
                .fetch_one(&app().db)
                .await
                .unwrap()
        };
        app().state.cron().drain_comment_entries().await.unwrap();
        remove_field(&comments, "first").await;
        // The comments of other tests may come before these.
        while entries_with(&comments, &first).await == 5 {
            assert!(batch().await.is_some(), "a batch");
        }
        let left = entries_with(&comments, &first).await;
        assert!((1..5).contains(&left), "stopped part way, {left} left");
        assert_eq!(total(&first).await, 0);
        assert_eq!(total(&second).await, 1);

        remove_field(&comments, "second").await;
        let both = ["first", "second"].map(str::to_string).to_vec();
        assert_eq!(waiting(&comments).await, Some(both));
        while waiting(&comments).await.is_some() {
            assert_eq!(total(&first).await, 0);
            assert_eq!(total(&second).await, 0);
            assert!(batch().await.is_some(), "a batch");
        }
        for word in [&first, &second] {
            assert_eq!(entries_with(&comments, word).await, 0);
            assert_eq!(total(word).await, 0);
        }
    });
}

/// A comment that is being published while its type changes wrote its entry by what the
/// type said before. Cron does not pass it by: it waits for the write to end.
#[test]
fn a_comment_published_while_cron_follows_its_type_keeps_no_word_of_it() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let comments = comment_type(app(), &[text("note", "Note")]).await;
        let item_type = host_type(app(), Some(&comments)).await;
        let host = host_of(app(), &item_type, "plain").await;
        let word = format!("noted{}", suffix());
        let id = holding(host, &comments, &json!({ "note": word })).await;
        let status = async |to: i16| {
            sqlx::query("UPDATE item SET status = $2 WHERE id = $1")
                .bind(id)
                .bind(to)
                .execute(&app().db)
                .await
                .unwrap();
        };
        status(2).await;
        let mut publishes = app().db.begin().await.unwrap();
        sqlx::query("UPDATE item SET status = 1 WHERE id = $1")
            .bind(id)
            .execute(&mut *publishes)
            .await
            .unwrap();
        // As an older server does, which waits for no comment.
        remove_field(&comments, "note").await;
        app().state.cron().drain_comment_entries().await.unwrap();
        publishes.commit().await.unwrap();
        assert_eq!(
            entries_with(&comments, &word).await,
            1,
            "by the type before"
        );
        assert_eq!(total(&word).await, 0);
        app().state.cron().drain_comment_entries().await.unwrap();
        assert_eq!(waiting(&comments).await, None);
        assert_eq!(entries_with(&comments, &word).await, 0);
        assert_eq!(total(&word).await, 0);
    });
}

/// A run begins no batch once its time is spent, and the next one goes on.
#[test]
fn a_run_that_makes_entries_ends_with_its_time() {
    run_test(async {
        let _alone = ALONE.lock().await;
        let comments = comment_type(app(), &[text("note", "Note")]).await;
        let item_type = host_type(app(), Some(&comments)).await;
        let host = host_of(app(), &item_type, "plain").await;
        let word = format!("noted{}", suffix());
        for _ in 0..3 {
            holding(host, &comments, &json!({ "note": word })).await;
        }
        let wait = "INSERT INTO comment_search_fields (tenant_id, type, names) \
                    SELECT tenant_id, type, ARRAY['note'] FROM item WHERE host_id = $1 LIMIT 1";
        sqlx::query(wait)
            .bind(host)
            .execute(&app().db)
            .await
            .unwrap();
        let mut cron =
            trovato_kernel::cron::CronService::new(app().state.redis().clone(), app().db.clone());
        cron.set_drain_budget(std::time::Duration::ZERO);
        assert_eq!(cron.drain_comment_entries().await.unwrap(), 0);
        assert!(waiting(&comments).await.is_some(), "its time was spent");
        cron.set_drain_budget(std::time::Duration::from_secs(60));

        cron.set_comment_entry_batch(1);
        let ends = tokio_util::sync::CancellationToken::new();
        ends.cancel();
        assert_eq!(cron.drain_comment_entries_until(&ends).await.unwrap(), 0);
        assert!(waiting(&comments).await.is_some(), "the server was ending");

        assert!(cron.drain_comment_entries().await.unwrap() >= 3);
        assert_eq!(waiting(&comments).await, None);
    });
}
