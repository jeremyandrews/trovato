#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every comment becomes an item (BG11 part 9): the migration, and what an
//! address, a reader and a writer of a comment find after it.
//!
//! The migration runs on databases of its own, brought to just before it,
//! given comments in the old table, and then migrated and served. Everything
//! else runs on the shared database, but for a test that changes the rules of
//! the type `comment`, which every other test posts by.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::comments::Seed;
use common::{TestApp, defer_cleanup, extract_cookies, run_test, shared_app};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::content::InvalidFieldValues;
use trovato_kernel::import::import;
use trovato_kernel::models::{CreateComment, CreateItem, UpdateComment, UpdateItem};
use trovato_kernel::tap::UserContext;
use trovato_test_utils::ScratchDb;
use uuid::Uuid;

/// The first of the three files of the move.
const MOVE: &str = "incompatible_comments_into_items";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

// =============================================================================
// The migration
// =============================================================================

/// Migrate `pool` to just before the comments move.
async fn migrate_to_before_the_move(pool: &PgPool) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == MOVE)
        .map(|m| m.version)
        .expect("the migration that moves the comments");
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator
        .run(pool)
        .await
        .expect("migrate to before the move");
}

/// The id a test gives its `n`th comment of a kind: they sort by `n`.
fn id(kind: u8, n: u32) -> Uuid {
    Uuid::from_u128((u128::from(kind) << 120) | u128::from(n))
}

/// What a seeded database holds.
struct Old {
    /// The item with threads of every shape.
    host: Uuid,
    /// The item with a thread larger than one batch of the move.
    long: Uuid,
}

/// The comments of a release before the move, in the old table: on one item
/// three levels of replies in all four statuses, a tombstone and votes; on
/// another 10,500 replies to one comment whose id sorts after all of theirs.
async fn seed_old(pool: &PgPool) -> Old {
    let old = Old {
        host: id(1, 1),
        long: id(1, 2),
    };
    let author: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE service_kind = 'deleted' LIMIT 1")
            .fetch_one(pool)
            .await
            .expect("an account");
    sqlx::query(
        "INSERT INTO item_type (type, label, plugin, settings) \
         VALUES ('bg11p9', 'BG11p9', 'core', '{}'::jsonb)",
    )
    .execute(pool)
    .await
    .expect("a type");
    for (item, title) in [(old.host, "Threads"), (old.long, "Long")] {
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
             item_group_id) VALUES ($1, 'bg11p9', $2, $3, 1, '{}', 1, 1, $1)",
        )
        .bind(item)
        .bind(title)
        .bind(author)
        .execute(pool)
        .await
        .expect("an item");
    }
    // Five threads. Under each comment of a level stand two of the next, the
    // later written with the smaller id, so neither the id nor the row order
    // is the thread's.
    let mut n = 1_000_u32;
    let mut level: Vec<Option<Uuid>> = vec![None; 5];
    for depth in 0..4_i64 {
        let mut next = Vec::new();
        for (at, parent) in level.iter().enumerate() {
            for sibling in 0..if depth == 0 { 1 } else { 2 } {
                n -= 1;
                let comment = id(2, n);
                let status = match n % 7 {
                    0 => 0_i16,
                    3 => 2,
                    5 => 3,
                    _ => 1,
                };
                sqlx::query(
                    "INSERT INTO comment (id, item_id, parent_id, author_id, subject, body, \
                     body_format, status, created, changed, tombstone) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9 + 5, $10)",
                )
                .bind(comment)
                .bind(old.host)
                .bind(parent)
                .bind(author)
                .bind(n.is_multiple_of(2).then(|| format!("Subject {n}")))
                .bind(if n % 10 == 4 {
                    String::new()
                } else {
                    format!("<p>Body {n}</p>")
                })
                .bind(if n.is_multiple_of(3) {
                    "plain_text"
                } else {
                    "filtered_html"
                })
                .bind(status)
                .bind(1_000 * (depth + 1) + i64::try_from(at).unwrap() + 100 * sibling)
                .bind(n % 10 == 4 && n % 2 == 1)
                .execute(pool)
                .await
                .expect("a comment");
                next.push(Some(comment));
            }
        }
        level = next;
    }
    let root = Uuid::max();
    sqlx::query(
        "INSERT INTO comment (id, item_id, author_id, body, status, created, changed) \
         VALUES ($1, $2, $3, 'The first', 1, 5, 5)",
    )
    .bind(root)
    .bind(old.long)
    .bind(author)
    .execute(pool)
    .await
    .expect("the root");
    // Without the table's triggers, which fold the whole thread into the item's
    // search vector once for every reply; so `depth` is said here.
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .expect("no triggers");
    sqlx::query(
        "INSERT INTO comment (id, item_id, parent_id, author_id, body, status, created, changed, \
         depth) SELECT ('03' || lpad(to_hex(n), 30, '0'))::uuid, $1, $2, $3, 'Reply ' || n, 1, \
         20000 - n, 20000 - n, 1 FROM generate_series(1, 10500) n",
    )
    .bind(old.long)
    .bind(root)
    .bind(author)
    .execute(&mut *tx)
    .await
    .expect("the replies");
    tx.commit().await.expect("commit the replies");
    sqlx::query("UPDATE comment SET tombstone = true, body = '', subject = NULL WHERE id = $1")
        .bind(id(2, 999))
        .execute(pool)
        .await
        .expect("a tombstone");
    sqlx::query(
        "INSERT INTO vote (id, kind, target_type, target_id, user_id, value, created, changed) \
         SELECT gen_random_uuid(), 'bg11p9', 'comment', c.id, $1, 1, 1, 1 \
         FROM comment c WHERE c.item_id = $2",
    )
    .bind(author)
    .bind(old.host)
    .execute(pool)
    .await
    .expect("votes");
    old
}

/// Every comment by the columns the table had, as text, by id.
async fn rows(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat_ws('|', id, item_id, COALESCE(parent_id::text, '-'), author_id, body, \
         body_format, status, created, changed, depth, tenant_id, COALESCE(subject, '-'), \
         tombstone) FROM comment ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .expect("read the comments")
}

/// The thread of `item` as the release before the move ordered it: siblings by
/// date and id, each followed by its replies. With whether a visitor sees it:
/// it is published, and so is every comment above it.
async fn old_order(pool: &PgPool, item: Uuid) -> Vec<(Uuid, bool)> {
    sqlx::query_as(
        "WITH RECURSIVE thread AS ( \
           SELECT id, ARRAY[ROW(created, id)] AS path, status = 1 AS seen FROM comment \
           WHERE item_id = $1 AND parent_id IS NULL \
           UNION ALL \
           SELECT c.id, t.path || ROW(c.created, c.id), t.seen AND c.status = 1 \
           FROM comment c JOIN thread t ON c.parent_id = t.id) \
         SELECT id, seen FROM thread ORDER BY path",
    )
    .bind(item)
    .fetch_all(pool)
    .await
    .expect("read the old order")
}

/// The app on a scratch database, which goes when the test ends.
async fn app_on(db: ScratchDb) -> TestApp {
    let url = db.url();
    defer_cleanup(move || async move { drop(db) });
    let app = Box::pin(TestApp::with_config(move |config| {
        config.database_url = url;
    }))
    .await;
    app.ensure_plugin_enabled("trovato_comments").await;
    app
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, Option<String>, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|l| l.to_str().unwrap().to_string());
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// The ids of the comments on a page of a thread, in order.
fn shown(html: &str) -> Vec<Uuid> {
    html.split(r#" id="comment-"#)
        .skip(1)
        .filter_map(|rest| rest.get(..36)?.parse().ok())
        .collect()
}

/// Ids, order, status, counts, votes and addresses are the same after the move
/// as before it, for threads of every shape and one larger than a batch.
#[test]
fn the_move_keeps_every_comment_where_it_was() {
    run_test(async {
        let db = ScratchDb::create("bg11p9_move").await;
        migrate_to_before_the_move(db.pool()).await;
        let old = seed_old(db.pool()).await;
        let before = rows(db.pool()).await;
        let threads = [
            old_order(db.pool(), old.host).await,
            old_order(db.pool(), old.long).await,
        ];
        assert_eq!(threads[0].len(), 5 + 10 + 20 + 40);
        assert_eq!(threads[1].len(), 10_501);

        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("the move");

        assert_eq!(rows(db.pool()).await, before, "every column is as it was");
        for (host, thread) in [old.host, old.long].into_iter().zip(&threads) {
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM item WHERE host_id = $1 AND kind = 1 ORDER BY thread",
            )
            .bind(host)
            .fetch_all(db.pool())
            .await
            .unwrap();
            let expected: Vec<Uuid> = thread.iter().map(|(id, _)| *id).collect();
            assert_eq!(ids, expected, "the thread is in the order it was");
            let counts: Vec<(String, i64)> = sqlx::query_as(
                "SELECT scope, value FROM item_aggregate \
                 WHERE name = 'comments' AND key = $1::text ORDER BY scope",
            )
            .bind(host)
            .fetch_all(db.pool())
            .await
            .unwrap();
            let seen = thread.iter().filter(|(_, seen)| *seen).count();
            assert_eq!(
                counts,
                vec![
                    ("all".to_string(), i64::try_from(thread.len()).unwrap()),
                    ("public".to_string(), i64::try_from(seen).unwrap())
                ]
            );
        }
        let odd: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item i WHERE i.kind = 1 AND (i.type <> 'comment' \
             OR (SELECT count(*) FROM item_revision r WHERE r.item_id = i.id \
                 AND r.id = i.current_revision_id) <> 1)",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(odd, 0, "each is of the type comment and has one revision");
        let votes: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM vote v JOIN comment c ON c.id = v.target_id \
             WHERE v.target_type = 'comment'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(votes, 75, "each vote is on the comment it was on");

        // A site served by the new release on what was moved.
        let app = app_on(db).await;
        let seen: Vec<Uuid> = threads[0]
            .iter()
            .filter(|(_, seen)| *seen)
            .map(|(id, _)| *id)
            .collect();
        let (status, _, html) = get(&app, "", &format!("/item/{}", old.host)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            shown(&html),
            seen,
            "the item page shows the thread it showed"
        );
        for comment in [seen[0], *seen.last().unwrap()] {
            let (status, location, _) = get(&app, "", &format!("/comment/{comment}")).await;
            assert_eq!(status, StatusCode::SEE_OTHER);
            let location = location.unwrap();
            assert!(
                location.ends_with(&format!("#comment-{comment}")),
                "{location}"
            );
            let (_, _, page) = get(&app, "", location.split('#').next().unwrap()).await;
            assert!(shown(&page).contains(&comment), "{location}");
        }
        // The last comment of the long thread is on its last page.
        let last = threads[1].last().unwrap().0;
        let (status, location, _) = get(&app, "", &format!("/comment/{last}")).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let location = location.unwrap();
        let (_, _, page) = get(&app, "", location.split('#').next().unwrap()).await;
        assert!(shown(&page).contains(&last), "{location}");
    });
}

/// A comment with the id of an item stops the upgrade before anything changed,
/// and the message names it.
#[test]
fn a_comment_with_the_id_of_an_item_stops_the_move() {
    run_test(async {
        let db = ScratchDb::create("bg11p9_clash").await;
        migrate_to_before_the_move(db.pool()).await;
        let old = seed_old(db.pool()).await;
        sqlx::query(
            "INSERT INTO comment (id, item_id, author_id, body, status, created, changed) \
             SELECT i.id, $1, i.author_id, 'The same id', 1, 9, 9 FROM item i WHERE i.id = $2",
        )
        .bind(old.host)
        .bind(old.long)
        .execute(db.pool())
        .await
        .expect("a comment with an item's id");
        let before = rows(db.pool()).await;
        let error = trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect_err("the upgrade stops");
        assert!(
            format!("{error:#}").contains(&old.long.to_string()),
            "{error:#}"
        );
        assert_eq!(rows(db.pool()).await, before, "nothing changed");
        sqlx::query("UPDATE comment SET body = 'still written' WHERE id = $1")
            .bind(id(2, 999))
            .execute(db.pool())
            .await
            .expect("the release before still writes");
    });
}

/// A move that stopped in its second batch keeps the first, and goes on from
/// there when the upgrade is started again.
#[test]
fn a_stopped_move_goes_on_where_it_stopped() {
    run_test(async {
        let db = ScratchDb::create("bg11p9_resume").await;
        let pool = db.pool();
        migrate_to_before_the_move(pool).await;
        let old = seed_old(pool).await;
        let before = rows(pool).await;
        let thread = old_order(pool, old.long).await;
        // Something refuses a row far into the second batch.
        let late = thread[10_300].0;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE FUNCTION bg11p9_stop() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'stopped by the test'; END $$; \
             CREATE TRIGGER bg11p9_stop BEFORE INSERT ON item FOR EACH ROW \
             WHEN (NEW.id = '{late}') EXECUTE FUNCTION bg11p9_stop();"
        )))
        .execute(pool)
        .await
        .unwrap();
        let error = trovato_kernel::db::run_migrations(pool)
            .await
            .expect_err("stopped");
        assert!(
            format!("{error:#}").contains("stopped by the test"),
            "{error:#}"
        );
        let moved: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE kind = 1")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(moved, 10_000, "the first batch stays");

        sqlx::raw_sql("DROP TRIGGER bg11p9_stop ON item; DROP FUNCTION bg11p9_stop();")
            .execute(pool)
            .await
            .unwrap();
        trovato_kernel::db::run_migrations(pool)
            .await
            .expect("started again");
        assert_eq!(rows(pool).await, before);
        let revisions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.kind = 1",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(revisions, i64::try_from(before.len()).unwrap(), "one each");
    });
}

// =============================================================================
// After the move
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A type whose threads show one comment a page, removed when the test ends.
async fn paged_type(app: &TestApp) -> String {
    let name = format!("bg11p9_{}", suffix());
    app.cleanup_content_type_on_exit(&name);
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": [] }))
        .await
        .expect("a type");
    sqlx::query("UPDATE item_type SET settings = settings || $2 WHERE type = $1")
        .bind(&name)
        .bind(json!({ "comment_per_page": 1 }))
        .execute(&app.db)
        .await
        .unwrap();
    name
}

/// A published item of `item_type`, removed with its comments.
async fn item_of(app: &TestApp, item_type: &str) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: format!("bg11p9 {}", suffix()),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: None,
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("an item")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            common::comments::REMOVE_ON,
            "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

/// `?page=N`, the address of a page before the cursors, answers 301 to the
/// address of that page up to 200, and to the first page past it.
#[test]
fn a_page_number_answers_with_the_address_of_its_page() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let name = paged_type(app).await;
        let item = item_of(app, &name).await;
        let mut ids = Vec::new();
        for n in 0..203_i64 {
            ids.push(
                Seed {
                    created: 1_000 + n,
                    ..Seed::new(item, Uuid::nil(), "One a page")
                }
                .store(&app.db)
                .await,
            );
        }
        let first = format!("/item/{item}");
        for asked in [2_usize, 3, 200] {
            let (status, location, _) = get(app, "", &format!("{first}?page={asked}")).await;
            assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "page {asked}");
            let location = location.unwrap();
            assert!(location.contains("after="), "{location}");
            let (status, _, html) = get(app, "", &location).await;
            assert_eq!(status, StatusCode::OK, "{location}");
            assert_eq!(shown(&html), vec![ids[asked - 1]], "page {asked}");
        }
        for past in [201_usize, 5_000] {
            let (status, location, _) = get(app, "", &format!("{first}?page={past}")).await;
            assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "page {past}");
            let location = location.unwrap();
            assert!(!location.contains("after="), "{location}");
            let (_, _, html) = get(app, "", &location).await;
            assert_eq!(shown(&html), vec![ids[0]], "page {past} is the first");
        }
        // Past 200 pages nothing is numbered: the links lead on.
        let (_, _, html) = get(app, "", &first).await;
        let html = html.replace("&#x2F;", "/").replace("&amp;", "&");
        let next = html
            .split("href=\"")
            .filter_map(|h| h.split('"').next())
            .find(|h| h.contains("after="))
            .expect("a link to the next page")
            .to_string();
        let (_, _, html) = get(app, "", next.split('#').next().unwrap()).await;
        assert_eq!(shown(&html), vec![ids[1]], "{next}");
    });
}

/// `comment` can be read under its old columns, and written by nobody.
#[test]
fn a_write_through_the_old_name_is_refused() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let name = paged_type(app).await;
        let item = item_of(app, &name).await;
        let comment = Seed::new(item, Uuid::nil(), "Read me").store(&app.db).await;
        for sql in [
            "UPDATE comment SET status = 3 WHERE id = $1",
            "DELETE FROM comment WHERE id = $1",
            "INSERT INTO comment (id, item_id, author_id, body, status, created, changed) \
             SELECT gen_random_uuid(), item_id, author_id, 'x', 1, 1, 1 FROM comment WHERE id = $1",
        ] {
            let error = sqlx::query(sql)
                .bind(comment)
                .execute(&app.db)
                .await
                .expect_err(sql);
            assert!(error.to_string().contains("comments are items"), "{error}");
        }
        let left: (Uuid, String, i16) =
            sqlx::query_as("SELECT item_id, body, status FROM comment WHERE id = $1")
                .bind(comment)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(left, (item, "Read me".to_string(), 1));
    });
}

/// Sign a member in on `app` who may post and edit, and return the cookies.
async fn member(app: &TestApp) -> (String, Uuid) {
    let (name, cookies) = common::owned_login(app, "bg11p9", false).await;
    let user = common::user_id_of(app, &name).await;
    common::grant_via_role(
        app,
        user,
        &[
            "access content",
            "post comments",
            "edit own comments",
            "skip comment approval",
        ],
    )
    .await;
    app.state.permissions().invalidate_all();
    (cookies, user)
}

/// The JSON API's answer to `body`, with the token of a page just read.
async fn send(
    app: &TestApp,
    cookies: &str,
    method: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), cookies)
        .await;
    let fresh = extract_cookies(&response);
    let cookies = if fresh.is_empty() {
        cookies.to_string()
    } else {
        fresh
    };
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("a token") + marker.len();
    let token = html[start..].split('"').next().unwrap();
    let response = app
        .request_with_cookies(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("X-CSRF-Token", token)
                .body(Body::from(body.to_string()))
                .unwrap(),
            &cookies,
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A rule a site gives the type `comment` holds on every way in: the form, the
/// JSON API, an edit, the service, a plugin's save and an import. On a
/// database of its own, because every test posts by the type's rules.
#[test]
fn a_minimum_length_holds_on_every_way_in() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p9_rules").await;
        let app = &app_on(db).await;
        let mut settings: Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'comment'")
                .fetch_one(&app.db)
                .await
                .unwrap();
        let body = settings["fields"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["field_name"] == "body")
            .expect("the body field");
        body["settings"]["constraints"]["min_length"] = json!(10);
        sqlx::query("UPDATE item_type SET settings = $1 WHERE type = 'comment'")
            .bind(&settings)
            .execute(&app.db)
            .await
            .unwrap();
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload the types");

        let name = paged_type(app).await;
        let item = item_of(app, &name).await;
        let (cookies, user) = member(app).await;
        let uri = format!("/api/v1/item/{item}/comments");
        let (status, answer) =
            send(app, &cookies, "POST", &uri, json!({ "body": "Too short" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert!(answer.contains("min_length"), "{answer}");
        let (status, answer) = send(
            app,
            &cookies,
            "POST",
            &uri,
            json!({ "body": "Long enough to stay" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let made: Value = serde_json::from_str(&answer).unwrap();
        let comment: Uuid = made["id"].as_str().unwrap().parse().unwrap();
        let edit = format!("/api/v1/comment/{comment}");
        let (status, answer) = send(app, &cookies, "PUT", &edit, json!({ "body": "Short" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");

        // The form.
        let response = app
            .request_with_cookies(
                Request::get(format!("/item/{item}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let fresh = extract_cookies(&response);
        let form_cookies = if fresh.is_empty() {
            cookies.clone()
        } else {
            fresh
        };
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let page = String::from_utf8_lossy(&bytes).into_owned();
        let response = app
            .request_with_cookies(
                Request::post(format!("/api/v1/item/{item}/comments"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "subject=&body=Tiny&parent_id=&{}",
                        common::form_fields(&page, "comment_form")
                    )))
                    .unwrap(),
                &form_cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);

        // The service, and the update a plugin's `save-item` is.
        let refused = |e: anyhow::Error| {
            let e = e.downcast::<InvalidFieldValues>().expect("a refused value");
            assert_eq!(e.0[0].code, "min_length");
        };
        refused(
            app.state
                .comments()
                .create(
                    CreateComment {
                        item_id: item,
                        parent_id: None,
                        author_id: user,
                        subject: None,
                        body: "Brief".to_string(),
                        body_format: None,
                        status: Some(1),
                    },
                    &admin(),
                )
                .await
                .expect_err("the service"),
        );
        refused(
            app.state
                .comments()
                .update(
                    comment,
                    UpdateComment {
                        body: Some("Brief".to_string()),
                        ..UpdateComment::default()
                    },
                    &admin(),
                )
                .await
                .expect_err("the service's update"),
        );
        let save: UpdateItem = serde_json::from_value(json!({
            "fields": { "body": { "value": "Brief", "format": "plain_text" } }
        }))
        .unwrap();
        refused(
            app.state
                .items()
                .update(comment, save, &admin())
                .await
                .expect_err("an item save"),
        );

        let line = json!({
            "type": "comment", "id": Uuid::now_v7(), "item_id": item, "author_id": user,
            "body": "Brief", "created": 1_400_000_000, "changed": 1_400_000_000
        });
        import(&app.state, format!("{line}\n").as_bytes(), false)
            .await
            .expect_err("an import");

        let stored: Vec<String> = sqlx::query_scalar("SELECT body FROM comment WHERE item_id = $1")
            .bind(item)
            .fetch_all(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, vec!["Long enough to stay".to_string()]);
    });
}

/// Erasing an account leaves its comment with a reply as a tombstone, with no
/// earlier revision that still says what it said, and deletes the others; the
/// reply stays, and the counts are what a visitor sees.
#[test]
fn an_erased_comment_keeps_no_earlier_revision() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        // No account is deleted from a site with no active administrator.
        common::owned_login(app, "bg11p9adm", true).await;
        let name = paged_type(app).await;
        let item = item_of(app, &name).await;
        let (_, writer) = member(app).await;
        let (_, other) = member(app).await;
        let answered = Seed {
            subject: "A secret subject",
            ..Seed::new(item, writer, "A secret body")
        }
        .store(&app.db)
        .await;
        let alone = Seed::new(item, writer, "Another secret")
            .store(&app.db)
            .await;
        let reply = Seed {
            parent: Some(answered),
            ..Seed::new(item, other, "An answer that stays")
        }
        .store(&app.db)
        .await;
        app.state
            .comments()
            .update(
                answered,
                UpdateComment {
                    body: Some("A secret second body".to_string()),
                    ..UpdateComment::default()
                },
                &admin(),
            )
            .await
            .expect("an edit")
            .expect("the comment");

        Box::pin(trovato_kernel::models::User::delete(&app.db, writer))
            .await
            .expect("erase the account");

        let kept: Vec<(Uuid, String, bool, Uuid)> = sqlx::query_as(
            "SELECT id, body, tombstone, author_id FROM comment WHERE item_id = $1 ORDER BY depth",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let nobody = common::deleted_user_id(&app.db).await;
        assert_eq!(
            kept,
            vec![
                (answered, String::new(), true, nobody),
                (reply, "An answer that stays".to_string(), false, other)
            ]
        );
        let secret: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_revision WHERE item_id = ANY($1) \
             AND (fields::text LIKE '%secret%' OR title LIKE '%secret%' OR author_id = $2)",
        )
        .bind(vec![answered, alone])
        .bind(writer)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(secret, 0, "no revision still says it");
        assert_eq!(app.state.comments().count(item).await.unwrap(), 2);
    });
}
