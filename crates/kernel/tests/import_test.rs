#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato import` (B167): items and revisions with the ids and dates the
//! file gives, through the kernel's checks, in one transaction.
//!
//! A port used to write `item` and `item_revision` with SQL and restart the
//! server. These tests hold the importer to what replaces that: ids and dates
//! kept, a rerun that changes nothing, a changed record that adds exactly one
//! revision, a bad record that writes nothing, and a running server that
//! serves the result at once. The last two tests pin the form create and edit
//! paths, which the importer must not have changed.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::json;
use trovato_kernel::import::{ImportFailed, ImportReport, import};
use uuid::Uuid;

/// 2014-01-01, 2015-01-01, 2016-01-01, 2017-01-01 (UTC).
const Y2014: i64 = 1_388_534_400;
const Y2015: i64 = 1_420_070_400;
const Y2016: i64 = 1_451_606_400;
const Y2017: i64 = 1_483_228_800;

/// The imports that may run at once in this process ([`run`]).
static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(IMPORTS_AT_ONCE);
const IMPORTS_AT_ONCE: usize = 4;

async fn run(
    app: &TestApp,
    lines: &[serde_json::Value],
    dry_run: bool,
) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    // At most four imports at once: each holds its transaction's connection
    // while the field checks take another from the shared pool, and fourteen
    // at once can starve a small one (as `trovato import`, alone in its
    // process, never is).
    let _turn = AT_ONCE
        .acquire()
        .await
        .expect("the semaphore is never closed");
    import(&app.state, text.as_bytes(), dry_run).await
}

/// A user to author imported content, removed with what it wrote.
async fn author(app: &TestApp, prefix: &str) -> Uuid {
    let name = common::username(prefix);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    // Registered before the items it writes, so it runs after them.
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// Delete `ids` (items) when the test ends, whatever it did.
fn forget_items(app: &TestApp, ids: Vec<Uuid>) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for id in ids {
            let _ = sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        }
    });
}

fn item_line(id: Uuid, author: Uuid, title: &str, changed: i64) -> serde_json::Value {
    json!({
        "type": "item", "id": id, "item_type": "page", "title": title,
        "author_id": author, "created": Y2014, "changed": changed,
        "fields": {"body": {"value": format!("<p>{title}</p>"), "format": "filtered_html"}}
    })
}

fn revision_line(
    id: Uuid,
    item: Uuid,
    author: Uuid,
    title: &str,
    created: i64,
) -> serde_json::Value {
    json!({
        "type": "revision", "id": id, "item_id": item, "author_id": author,
        "title": title, "created": created, "log": format!("saved {created}"),
        "fields": {"body": {"value": "<p>old</p>", "format": "filtered_html"}}
    })
}

/// An item with two past revisions: three revisions in all, dated
/// 2014, 2015 and (the current one) 2016.
fn history(item: Uuid, author: Uuid, title: &str) -> (Vec<serde_json::Value>, Uuid, [Uuid; 2]) {
    let current = Uuid::now_v7();
    let past = [Uuid::now_v7(), Uuid::now_v7()];
    let mut line = item_line(item, author, title, Y2016);
    line["revision_id"] = json!(current);
    let lines = vec![
        line,
        revision_line(past[0], item, author, &format!("{title} (first)"), Y2014),
        revision_line(past[1], item, author, &format!("{title} (second)"), Y2015),
    ];
    (lines, current, past)
}

async fn revisions_of(app: &TestApp, item: Uuid) -> Vec<(Uuid, i64)> {
    sqlx::query_as("SELECT id, created FROM item_revision WHERE item_id = $1 ORDER BY created, id")
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

async fn dates_of(app: &TestApp, item: Uuid) -> Option<(i64, i64, String)> {
    sqlx::query_as("SELECT created, changed, title FROM item WHERE id = $1")
        .bind(item)
        .fetch_optional(&app.db)
        .await
        .unwrap()
}

async fn comment_mode_of(app: &TestApp, item: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT comment_mode FROM item WHERE id = $1")
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

#[test]
fn an_imported_item_keeps_its_id_its_dates_and_its_revision_history() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_author").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (lines, current, past) = history(item, writer, "B167 kept dates");

        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("item").created, 1);
        assert_eq!(report.of("revision").created, 2);

        let (created, changed, title) = dates_of(app, item).await.expect("the item, by its id");
        assert_eq!((created, changed), (Y2014, Y2016));
        assert_eq!(title, "B167 kept dates");
        assert_eq!(
            revisions_of(app, item).await,
            vec![(past[0], Y2014), (past[1], Y2015), (current, Y2016)],
            "every revision keeps its id and its date"
        );
        let pointed: Option<Uuid> =
            sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(pointed, Some(current));
        let vector: bool = sqlx::query_scalar(
            "SELECT search_vector @@ plainto_tsquery('simple', 'kept') FROM item WHERE id = $1",
        )
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(vector, "the search trigger indexed the imported title");
    });
}

#[test]
fn a_rerun_of_the_same_file_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_rerun").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (lines, _, _) = history(item, writer, "B167 rerun");

        run(app, &lines, false).await.expect("first run");
        let before = revisions_of(app, item).await;
        let again = run(app, &lines, false).await.expect("second run");

        assert_eq!(again.changes(), 0, "{:?}", again.counts);
        assert_eq!(again.of("item").unchanged, 1);
        assert_eq!(again.of("revision").unchanged, 2);
        assert!(
            again.cache_note.is_none(),
            "nothing changed, nothing to tell"
        );
        assert_eq!(revisions_of(app, item).await, before);
        assert_eq!(
            dates_of(app, item).await.unwrap().1,
            Y2016,
            "changed is not bumped"
        );
    });
}

#[test]
fn a_changed_item_gains_one_revision_dated_as_the_record_says() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_change").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (mut lines, _, _) = history(item, writer, "B167 change");
        run(app, &lines, false).await.expect("first run");

        lines[0] = item_line(item, writer, "B167 change, edited", Y2017);
        let report = run(app, &lines, false).await.expect("second run");
        assert_eq!(report.changes(), 1, "{:?}", report.counts);
        assert_eq!(report.of("item").updated, 1);
        assert_eq!(report.of("revision").unchanged, 2);

        let revisions = revisions_of(app, item).await;
        assert_eq!(revisions.len(), 4, "one new revision");
        assert_eq!(revisions[3].1, Y2017, "dated as the record says");
        let (created, changed, title) = dates_of(app, item).await.unwrap();
        assert_eq!((created, changed), (Y2014, Y2017));
        assert_eq!(title, "B167 change, edited");

        let third = run(app, &lines, false).await.expect("third run");
        assert_eq!(third.changes(), 0, "the edit, rerun, is unchanged");

        // A change dated before the current revision would not be the latest.
        let mut backwards = lines.clone();
        backwards[0] = item_line(item, writer, "B167 change, backdated", Y2016);
        let error = run(app, &backwards, false).await.expect_err("refused");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert_eq!(failed.line, 1);
        assert!(
            failed.message.contains("cannot be dated before"),
            "{failed}"
        );
        assert_eq!(revisions_of(app, item).await.len(), 4, "nothing written");
    });
}

/// An item's own comment override (B239): absent is `inherit`, the only
/// value an item held before this, and a value a site migrated from Drupal 6
/// carries over (`node.comment`: 0 `hidden`, 1 `closed`, 2 `open`) through
/// the same field `get-item`/`save-item` read and write.
#[test]
fn an_imported_item_carries_its_comment_mode() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b239_import").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);

        // Absent is inherit: the column stays NULL, as it is for every item
        // that predates B239.
        let mut line = item_line(item, writer, "B239 import", Y2014);
        run(app, &[line.clone()], false).await.expect("first run");
        assert_eq!(comment_mode_of(app, item).await, None);

        // Drupal 6's node.comment 0 maps to hidden.
        line["changed"] = json!(Y2015);
        line["comment_mode"] = json!("hidden");
        let report = run(app, &[line.clone()], false).await.expect("imports");
        assert_eq!(report.of("item").updated, 1);
        assert_eq!(comment_mode_of(app, item).await, Some("hidden".to_string()));

        // Unchanged, including comment_mode, is a no-op.
        let again = run(app, &[line.clone()], false).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{:?}", again.counts);

        // node.comment 1 maps to closed, 2 to open.
        line["changed"] = json!(Y2016);
        line["comment_mode"] = json!("closed");
        run(app, &[line.clone()], false).await.expect("imports");
        assert_eq!(comment_mode_of(app, item).await, Some("closed".to_string()));

        line["changed"] = json!(Y2017);
        line["comment_mode"] = json!("open");
        run(app, &[line.clone()], false).await.expect("imports");
        assert_eq!(comment_mode_of(app, item).await, Some("open".to_string()));

        // inherit clears the override back to NULL.
        line["changed"] = json!(Y2017 + 1);
        line["comment_mode"] = json!("inherit");
        run(app, &[line.clone()], false).await.expect("imports");
        assert_eq!(comment_mode_of(app, item).await, None);
    });
}

#[test]
fn an_item_with_an_unrecognised_comment_mode_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b239_bad_mode").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let mut line = item_line(item, writer, "B239 bad mode", Y2014);
        line["comment_mode"] = json!("sideways");

        let error = run(app, &[line], false).await.expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(failed.message.contains("comment_mode"), "{failed}");
        assert!(dates_of(app, item).await.is_none(), "nothing written");
    });
}

#[test]
fn a_record_that_fails_validation_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_invalid").await;
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        forget_items(app, vec![first, second]);
        let mut bad = item_line(second, writer, "B167 bad format", Y2016);
        bad["fields"]["body"]["format"] = json!("b167_no_such_format");
        let lines = vec![item_line(first, writer, "B167 good", Y2016), bad];

        let error = run(app, &lines, false).await.expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert_eq!(failed.line, 2, "{failed}");
        assert!(failed.message.contains("format"), "{failed}");
        assert!(
            dates_of(app, first).await.is_none(),
            "the good line was not kept"
        );
        assert!(dates_of(app, second).await.is_none());

        // Each kind of refusal names its line, and writes nothing either.
        let cases = vec![
            (
                json!({"type": "item", "id": Uuid::now_v7(), "item_type": "b167_no_such_type", "title": "x", "author_id": writer, "created": Y2014, "changed": Y2015}),
                "content type",
            ),
            (
                json!({"type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": "x", "author_id": Uuid::now_v7(), "created": Y2014, "changed": Y2015}),
                "not a user",
            ),
            (
                json!({"type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": " ", "author_id": writer, "created": Y2014, "changed": Y2015}),
                "title",
            ),
            (
                json!({"type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": "x", "author_id": writer, "created": Y2015, "changed": Y2014}),
                "before",
            ),
            (
                json!({"type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": "x", "author_id": writer, "created": Y2014, "changed": Y2015, "status": 7}),
                "status",
            ),
            (
                json!({"type": "item", "id": Uuid::now_v7(), "item_type": "page", "title": "x", "author_id": writer, "created": Y2014, "chnaged": Y2015}),
                "chnaged",
            ),
            (
                revision_line(Uuid::now_v7(), Uuid::now_v7(), writer, "orphan", Y2014),
                "does not exist",
            ),
        ];
        for (line, expected) in cases {
            let error = run(
                app,
                &[item_line(first, writer, "B167 good", Y2016), line.clone()],
                false,
            )
            .await
            .expect_err("refused");
            let failed = error
                .downcast_ref::<ImportFailed>()
                .expect("an ImportFailed");
            assert_eq!(failed.line, 2, "{line}: {failed}");
            assert!(failed.message.contains(expected), "{line}: {failed}");
            assert!(
                dates_of(app, first).await.is_none(),
                "{line}: nothing written"
            );
        }
    });
}

/// A new item whose id names another stored item's logical item
/// (`item_group_id`) is refused and writes nothing: the two rows would be one
/// logical item, and a stage publish could put both on Live. Config import
/// gave items groups other than their ids before, and those are still stored.
#[test]
fn a_new_item_whose_id_names_another_items_group_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b441d_group").await;
        let (stored, its_group) = (Uuid::now_v7(), Uuid::now_v7());
        forget_items(app, vec![stored, its_group]);
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, fields, created, changed, \
             promote, sticky, stage_id, language, item_group_id) \
             VALUES ($1, 'page', 'B441d earlier', $2, 1, '{}', $3, $3, 0, 0, $4, 'en', $5)",
        )
        .bind(stored)
        .bind(writer)
        .bind(Y2014)
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .bind(its_group)
        .execute(&app.db)
        .await
        .expect("seed an item with a group other than its id");

        let error = run(
            app,
            &[item_line(its_group, writer, "B441d joiner", Y2015)],
            false,
        )
        .await
        .expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(failed.message.contains("logical item"), "{failed}");
        assert!(dates_of(app, its_group).await.is_none(), "nothing written");
    });
}

#[test]
fn a_stored_revision_is_never_rewritten_and_never_newer_than_the_item() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_immutable").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (mut lines, _, past) = history(item, writer, "B167 immutable");
        run(app, &lines, false).await.expect("first run");

        lines[1] = revision_line(past[0], item, writer, "rewritten", Y2014);
        let error = run(app, &lines, false).await.expect_err("refused");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert_eq!(failed.line, 2);
        assert!(failed.message.contains("never rewritten"), "{failed}");

        let newer = revision_line(Uuid::now_v7(), item, writer, "from the future", Y2017);
        let error = run(app, &[newer], false).await.expect_err("refused");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert!(failed.message.contains("newer"), "{failed}");
        assert_eq!(revisions_of(app, item).await.len(), 3);
    });
}

#[test]
fn a_dry_run_reports_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_dry").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (lines, _, _) = history(item, writer, "B167 dry run");

        let report = run(app, &lines, true).await.expect("checks");
        assert!(report.dry_run);
        assert_eq!(report.of("item").created, 1);
        assert_eq!(report.of("revision").created, 2);
        assert!(report.cache_note.is_none());
        assert!(dates_of(app, item).await.is_none(), "nothing kept");
    });
}

#[test]
fn the_running_server_serves_imported_content_without_a_restart() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_serve").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (lines, _, _) = history(item, writer, "B167 served at once");

        let (status, _) = get(app, "", &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        run(app, &lines, false).await.expect("imports");
        let (status, html) = get(app, "", &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("B167 served at once"));

        // The item is now in this server's item cache; a changed record must
        // reach the page all the same.
        let mut edited = lines.clone();
        edited[0] = item_line(item, writer, "B167 served at once, edited", Y2017);
        run(app, &edited, false).await.expect("imports the change");
        let (status, html) = get(app, "", &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("B167 served at once, edited"),
            "the cached copy was dropped"
        );
    });
}

// =============================================================================
// Comments, aliases and redirects (part 2)
// =============================================================================

fn forget_rows(app: &TestApp, table: &'static str, ids: Vec<Uuid>) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for id in ids {
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE id = $1"
            )))
            .bind(id)
            .execute(&pool)
            .await;
        }
    });
}

fn comment_line(
    id: Uuid,
    item: Uuid,
    parent: Option<Uuid>,
    author: Uuid,
    body: &str,
    created: i64,
) -> serde_json::Value {
    json!({
        "type": "comment", "id": id, "item_id": item, "parent_id": parent,
        "author_id": author, "subject": format!("Re: {body}"), "body": format!("<p>{body}</p>"),
        "created": created, "changed": created
    })
}

#[test]
fn imported_comments_keep_their_ids_dates_and_threads() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let writer = author(app, "b167_comment").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let (top, reply) = (Uuid::now_v7(), Uuid::now_v7());
        forget_rows(app, "comment", vec![reply, top]);
        let (mut lines, _, _) = history(item, writer, "B167 comments");
        lines.push(comment_line(
            top,
            item,
            None,
            writer,
            "B167 first comment",
            Y2015,
        ));
        lines.push(comment_line(
            reply,
            item,
            Some(top),
            writer,
            "B167 a reply",
            Y2016,
        ));

        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("comment").created, 2);
        let rows: Vec<(Uuid, Option<Uuid>, i64, i64, i16)> = sqlx::query_as(
            "SELECT id, parent_id, created, changed, depth FROM comment WHERE item_id = $1 ORDER BY created",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                (top, None, Y2015, Y2015, 0),
                (reply, Some(top), Y2016, Y2016, 1)
            ],
            "ids, dates and the thread kept; the depth follows the thread"
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT value FROM item_aggregate \
             WHERE name = 'comments' AND key = $1::text AND scope = 'public'",
        )
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(count, 2, "they are counted");

        let again = run(app, &lines, false).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{:?}", again.counts);
        assert_eq!(again.of("comment").unchanged, 2);

        let mut edited = lines.clone();
        edited[4]["body"] = json!("<p>B167 a reply, edited</p>");
        edited[4]["changed"] = json!(Y2017);
        let changed = run(app, &edited, false).await.expect("the edit");
        assert_eq!(changed.changes(), 1, "{:?}", changed.counts);
        assert_eq!(changed.of("comment").updated, 1);
        let (body, stamp): (String, i64) =
            sqlx::query_as("SELECT body, changed FROM comment WHERE id = $1")
                .bind(reply)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            (body.as_str(), stamp),
            ("<p>B167 a reply, edited</p>", Y2017)
        );

        let (status, html) = get(app, "", &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains("B167 a reply, edited"),
            "the page shows the imported comment"
        );
    });
}

#[test]
fn a_comment_that_fails_validation_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_badcomment").await;
        let (one, two) = (Uuid::now_v7(), Uuid::now_v7());
        forget_items(app, vec![one, two]);
        let elsewhere = Uuid::now_v7();
        let base = vec![
            item_line(one, writer, "B167 comment one", Y2016),
            item_line(two, writer, "B167 comment two", Y2016),
            comment_line(elsewhere, two, None, writer, "on two", Y2015),
        ];
        let cases = vec![
            (
                comment_line(Uuid::now_v7(), one, Some(elsewhere), writer, "x", Y2015),
                "another item",
            ),
            (
                comment_line(
                    Uuid::now_v7(),
                    one,
                    Some(Uuid::now_v7()),
                    writer,
                    "x",
                    Y2015,
                ),
                "does not exist",
            ),
            (
                comment_line(Uuid::now_v7(), Uuid::now_v7(), None, writer, "x", Y2015),
                "does not exist",
            ),
            (
                {
                    // A subject alone is a comment (B348); neither is not.
                    let mut c = comment_line(Uuid::now_v7(), one, None, writer, "x", Y2015);
                    c["subject"] = json!(" ");
                    c["body"] = json!("  ");
                    c
                },
                "Enter at least one of Subject or Comment.",
            ),
            (
                {
                    let mut c = comment_line(Uuid::now_v7(), one, None, writer, "x", Y2015);
                    c["subject"] = json!("s".repeat(300));
                    c
                },
                "Subject must be at most 255 characters.",
            ),
            (
                {
                    let mut c = comment_line(Uuid::now_v7(), one, None, writer, "x", Y2015);
                    c["status"] = json!(9);
                    c
                },
                "status",
            ),
            (
                {
                    let mut c = comment_line(Uuid::now_v7(), one, None, writer, "x", Y2015);
                    c["body_format"] = json!("b167_nope");
                    c
                },
                "text format",
            ),
        ];
        for (line, expected) in cases {
            let mut lines = base.clone();
            lines.push(line.clone());
            let error = run(app, &lines, false).await.expect_err("refused");
            let failed = error
                .downcast_ref::<ImportFailed>()
                .expect("an ImportFailed");
            assert_eq!(failed.line, 4, "{line}: {failed}");
            assert!(failed.message.contains(expected), "{line}: {failed}");
            assert!(
                dates_of(app, one).await.is_none(),
                "{line}: nothing written"
            );
        }
    });
}

#[test]
fn an_imported_alias_serves_its_item_and_reruns_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b167_alias").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let alias = Uuid::now_v7();
        forget_rows(app, "url_alias", vec![alias]);
        let address = format!("/b167/{}", item.simple());
        let mut lines = vec![item_line(item, writer, "B167 aliased", Y2016)];
        lines.push(json!({
            "type": "alias", "id": alias, "source": format!("/item/{item}"),
            "alias": address, "created": Y2015, "changed": Y2016
        }));

        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("alias").created, 1);
        let (created, changed): (i64, i64) =
            sqlx::query_as("SELECT created, changed FROM url_alias WHERE id = $1")
                .bind(alias)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((created, changed), (Y2015, Y2016));
        let (status, html) = get(app, "", &address).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("B167 aliased"));

        assert_eq!(run(app, &lines, false).await.unwrap().changes(), 0);

        let moved = format!("{address}-moved");
        lines[1]["alias"] = json!(moved);
        let report = run(app, &lines, false).await.expect("the change");
        assert_eq!(report.of("alias").updated, 1);
        let (status, _) = get(app, "", &moved).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the running server serves the new address"
        );

        // An address another alias holds is refused, naming the line.
        let mut clash = lines.clone();
        clash.push(json!({
            "type": "alias", "id": Uuid::now_v7(), "source": "/b167-elsewhere",
            "alias": moved, "created": Y2015, "changed": Y2016
        }));
        let error = run(app, &clash, false).await.expect_err("refused");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert_eq!(failed.line, 3);
        assert!(failed.message.contains("already alias"), "{failed}");
    });
}

#[test]
fn an_imported_redirect_redirects_and_reruns_unchanged() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_redirects").await;
        common::ensure_plugin_tables(app, "trovato_redirects");
        let redirect = Uuid::now_v7();
        forget_rows(app, "redirect", vec![redirect]);
        let source = format!("/b167-old/{}", redirect.simple());
        let mut lines = vec![json!({
            "type": "redirect", "id": redirect, "source": source,
            "destination": "/b167-new", "created": Y2015
        })];

        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("redirect").created, 1);
        let (status_code, language, created): (i16, String, i64) =
            sqlx::query_as("SELECT status_code, language, created FROM redirect WHERE id = $1")
                .bind(redirect)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((status_code, language.as_str(), created), (301, "", Y2015));
        let response = through_redirects(app, &source).await;
        assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(response.headers()["location"], "/b167-new");

        assert_eq!(run(app, &lines, false).await.unwrap().changes(), 0);

        lines[0]["destination"] = json!("javascript:alert(1)");
        let error = run(app, &lines, false).await.expect_err("refused");
        let failed = error.downcast_ref::<ImportFailed>().unwrap();
        assert!(failed.message.contains("destination"), "{failed}");

        lines[0]["destination"] = json!("/b167-newer");
        lines[0]["status_code"] = json!(302);
        let report = run(app, &lines, false).await.expect("the change");
        assert_eq!(report.of("redirect").updated, 1);
        let response = through_redirects(app, &source).await;
        assert_eq!(
            response.status(),
            StatusCode::FOUND,
            "the running server's cache dropped"
        );
        assert_eq!(response.headers()["location"], "/b167-newer");
    });
}

/// Importing several redirects at once bumps `CacheKind::Redirects` once for
/// the whole run, the same as any other kind the import touches (B266):
/// `import_redirect` writes its rows with raw SQL inside the run's own
/// transaction, not through `RedirectService`, and the run bumps every kind
/// once at commit (`clear_everywhere`) rather than once per record.
///
/// `CacheKind::Redirects` is a counter every import bumps (`clear_everywhere`
/// bumps every kind, not only the one the test changed). This process's other
/// imports wait while this one runs; another process on the same Redis does
/// not. So the count this asserts is not an exact
/// before-plus-one, which would be flaky under that sharing; it asserts the
/// one proportion a per-record bump could not produce: the bump from twenty
/// records lands far below twenty, not anywhere near it.
#[test]
fn an_import_of_several_redirects_bumps_the_cache_once() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_redirects").await;
        common::ensure_plugin_tables(app, "trovato_redirects");
        const RECORDS: usize = 20;
        let ids: Vec<Uuid> = (0..RECORDS).map(|_| Uuid::now_v7()).collect();
        forget_rows(app, "redirect", ids.clone());
        let lines: Vec<serde_json::Value> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                json!({
                    "type": "redirect", "id": id,
                    "source": format!("/b266-import-{}/{}", i, id.simple()),
                    "destination": "/b266-import-dest", "created": Y2015
                })
            })
            .collect();

        let _alone = AT_ONCE
            .acquire_many(IMPORTS_AT_ONCE as u32)
            .await
            .expect("the semaphore is never closed");
        let before = trovato_kernel::cache::generation::current(
            app.state.redis(),
            trovato_kernel::cache::generation::CacheKind::Redirects,
        )
        .await
        .unwrap_or(0);

        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let report = import(&app.state, text.as_bytes(), false)
            .await
            .expect("imports");
        assert_eq!(report.of("redirect").created, RECORDS);

        let after = trovato_kernel::cache::generation::current(
            app.state.redis(),
            trovato_kernel::cache::generation::CacheKind::Redirects,
        )
        .await
        .unwrap_or(0);
        let bumps = after - before;
        assert!(
            (1..RECORDS as i64 / 2).contains(&bumps),
            "{RECORDS} new redirects in one import should bump the generation \
             a handful of times at most (this run and whatever else shares \
             the counter), not once per record: before {before}, after {after}"
        );
    });
}

/// `uri` through the redirect middleware alone, as the redirect tests drive
/// it: the shared app's router is built before this test enables the plugin.
async fn through_redirects(app: &TestApp, uri: &str) -> axum::response::Response {
    use tower::ServiceExt;
    let router = axum::Router::new()
        .fallback(|| async { "no redirect" })
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ));
    router
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

// =============================================================================
// Users and tiles (part 3)
// =============================================================================

/// An Argon2id PHC string for "imported-password-1", made the way the kernel
/// makes one.
fn argon2_hash(password: &str) -> String {
    use argon2::password_hash::{PasswordHasher, SaltString, rand_core::OsRng};
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string()
}

fn user_line(id: Uuid, name: &str) -> serde_json::Value {
    json!({
        "type": "user", "id": id, "name": name, "mail": format!("{name}@example.com"),
        "created": "2012-05-06T07:08:09Z"
    })
}

#[test]
fn an_imported_user_keeps_its_id_and_date_and_signs_in_with_its_hash() {
    run_test(async {
        let app = shared_app().await;
        let (with_hash, without) = (Uuid::now_v7(), Uuid::now_v7());
        forget_rows(app, "users", vec![with_hash, without]);
        let (a, b) = (
            common::username("b167_hash"),
            common::username("b167_nohash"),
        );
        let mut first = user_line(with_hash, &a);
        first["password_hash"] = json!(argon2_hash("imported-password-1"));
        let role = format!("b167_role_{}", with_hash.simple());
        let role_id = common::create_test_role(app, &role).await;
        first["roles"] = json!([role]);
        let lines = vec![first, user_line(without, &b)];

        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("user").created, 2);
        let created: i64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM created)::bigint FROM users WHERE id = $1",
        )
        .bind(with_hash)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(created, 1_336_288_089, "2012-05-06T07:08:09Z kept");

        let user = trovato_kernel::models::User::find_by_id(&app.db, with_hash)
            .await
            .unwrap()
            .unwrap();
        assert!(
            user.verify_password("imported-password-1"),
            "the imported hash verifies"
        );
        assert!(!user.verify_password("another-password-1"));
        let held: Vec<Uuid> =
            sqlx::query_scalar("SELECT role_id FROM user_roles WHERE user_id = $1")
                .bind(with_hash)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(held, vec![role_id], "the role was granted");
        let pass: String = sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
            .bind(without)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(pass.is_empty(), "no hash, no password: it cannot sign in");

        let again = run(app, &lines, false).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{:?}", again.counts);

        // A password set after the import is not wiped by the next run.
        sqlx::query("UPDATE users SET pass = 'set-later' WHERE id = $1")
            .bind(without)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(run(app, &lines, false).await.unwrap().changes(), 0);

        let mut edited = lines.clone();
        edited[1]["status"] = json!(0);
        let report = run(app, &edited, false).await.expect("the change");
        assert_eq!(report.of("user").updated, 1);
        assert_eq!(report.changes(), 1);
    });
}

#[test]
fn a_user_that_fails_validation_writes_nothing_and_no_hash_is_echoed() {
    run_test(async {
        let app = shared_app().await;
        let first = Uuid::now_v7();
        forget_rows(app, "users", vec![first]);
        let name = common::username("b167_baduser");
        let taken = common::username("b167_taken");
        app.create_test_user(&taken, "test-password-123", &format!("{taken}@example.com"))
            .await;
        let taken_id = common::user_id_of(app, &taken).await;
        forget_rows(app, "users", vec![taken_id]);

        let secret = "$S$Dsecret-drupal-hash-b167";
        let cases = vec![
            (
                {
                    let mut u = user_line(Uuid::now_v7(), "b167x");
                    u["password_hash"] = json!(secret);
                    u
                },
                "Argon2",
            ),
            (
                {
                    let mut u = user_line(Uuid::now_v7(), "b167x");
                    u["password_hash"] = json!("plain-password-b167");
                    u
                },
                "Argon2",
            ),
            (
                user_line(Uuid::now_v7(), &taken.to_uppercase()),
                "already taken",
            ),
            (
                {
                    let mut u = user_line(Uuid::now_v7(), "b167y");
                    u["mail"] = json!(format!("{taken}@EXAMPLE.com"));
                    u
                },
                "already in use",
            ),
            (
                {
                    let mut u = user_line(Uuid::now_v7(), "b167z");
                    u["roles"] = json!(["b167 no such role"]);
                    u
                },
                "not found",
            ),
            (
                {
                    let mut u = user_line(Uuid::now_v7(), " ");
                    u["name"] = json!(" ");
                    u
                },
                "required",
            ),
            (
                {
                    let mut u = user_line(Uuid::now_v7(), "b167w");
                    u["is_admin"] = json!(true);
                    u
                },
                "is_admin",
            ),
        ];
        for (line, expected) in cases {
            let error = run(app, &[user_line(first, &name), line.clone()], false)
                .await
                .expect_err("refused");
            let failed = error
                .downcast_ref::<ImportFailed>()
                .expect("an ImportFailed");
            assert_eq!(failed.line, 2, "{line}: {failed}");
            assert!(failed.message.contains(expected), "{line}: {failed}");
            assert!(
                !failed.message.contains("secret-drupal")
                    && !failed.message.contains("plain-password"),
                "a credential is never repeated: {failed}"
            );
            let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE id = $1")
                .bind(first)
                .fetch_optional(&app.db)
                .await
                .unwrap();
            assert!(found.is_none(), "{line}: nothing written");
        }
    });
}

#[test]
fn an_imported_tile_keeps_its_id_and_dates_and_reruns_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let tile = Uuid::now_v7();
        forget_rows(app, "tile", vec![tile]);
        let machine = format!("b167_{}", tile.simple());
        let mut lines = vec![json!({
            "type": "tile", "id": tile, "machine_name": machine, "label": "B167 tile",
            "region": "sidebar_first", "status": 0,
            "config": {"body": "<p>Imported tile</p>", "format": "filtered_html"},
            "created": Y2014, "changed": Y2015
        })];

        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("tile").created, 1);
        let (created, changed, body): (i64, i64, serde_json::Value) =
            sqlx::query_as("SELECT created, changed, config FROM tile WHERE id = $1")
                .bind(tile)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((created, changed), (Y2014, Y2015));
        assert_eq!(body["body"], "<p>Imported tile</p>");
        assert_eq!(run(app, &lines, false).await.unwrap().changes(), 0);

        lines[0]["label"] = json!("B167 tile, renamed");
        lines[0]["changed"] = json!(Y2016);
        let report = run(app, &lines, false).await.expect("the change");
        assert_eq!(report.of("tile").updated, 1);

        for (key, value, expected) in [
            ("machine_name", json!("Not-Valid"), "machine_name"),
            ("tile_type", json!("b167_kind"), "tile_type"),
            ("visibility", json!({"audience": "robots"}), "audience"),
            (
                "config",
                json!({"body": "x", "format": "b167_nope"}),
                "text format",
            ),
        ] {
            let mut bad = lines.clone();
            bad[0]["id"] = json!(Uuid::now_v7());
            bad[0]["machine_name"] = json!(format!("{machine}_2"));
            bad[0][key] = value;
            let error = run(app, &bad, false).await.expect_err("refused");
            let failed = error.downcast_ref::<ImportFailed>().unwrap();
            assert!(failed.message.contains(expected), "{key}: {failed}");
        }
        let mut clash = lines.clone();
        clash[0]["id"] = json!(Uuid::now_v7());
        let error = run(app, &clash, false).await.expect_err("refused");
        assert!(
            error
                .downcast_ref::<ImportFailed>()
                .unwrap()
                .message
                .contains("already tile")
        );
    });
}

/// A `trovato import` tile record keeps a language switcher's `languages`, and
/// one whose list is malformed is refused.
#[test]
fn an_imported_language_switcher_keeps_its_languages() {
    run_test(async {
        let app = shared_app().await;
        let tile = Uuid::now_v7();
        forget_rows(app, "tile", vec![tile]);
        let line = |languages: serde_json::Value| {
            json!({
                "type": "tile", "id": tile, "machine_name": format!("bg132_{}", tile.simple()),
                "label": "BG132 languages", "region": "sidebar_first", "status": 0,
                "tile_type": "language_switcher", "config": {"languages": languages},
                "created": Y2014, "changed": Y2015
            })
        };
        for malformed in [json!("en"), json!(["en", 3]), json!(["English"])] {
            let error = run(app, &[line(malformed.clone())], false)
                .await
                .expect_err("refused");
            let failed = error.downcast_ref::<ImportFailed>().unwrap();
            assert!(
                failed.message.contains("languages must be a list"),
                "{malformed}: {failed}"
            );
        }
        let lines = [line(json!(["en", "it"]))];
        let report = run(app, &lines, false).await.expect("imports");
        assert_eq!(report.of("tile").created, 1);
        let config: serde_json::Value = sqlx::query_scalar("SELECT config FROM tile WHERE id = $1")
            .bind(tile)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(config, json!({"languages": ["en", "it"]}));
        assert_eq!(run(app, &lines, false).await.unwrap().changes(), 0);
    });
}

// =============================================================================
// Drupal password hashes (B296d)
// =============================================================================

/// A sign in over `/user/login/json`; the status code.
async fn login_status(app: &TestApp, username: &str, password: &str) -> StatusCode {
    let ip = test_ip_for(username);
    app.state.lockout().clear_all(username).await.ok();
    app.state.rate_limiter().reset("login", &ip).await.ok();
    app.request(
        Request::post("/user/login/json")
            .header("content-type", "application/json")
            .header("x-forwarded-for", ip)
            .body(Body::from(
                json!({"username": username, "password": password}).to_string(),
            ))
            .unwrap(),
    )
    .await
    .status()
}

async fn stored_pass(app: &TestApp, id: Uuid) -> String {
    sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn an_account_imported_with_a_drupal_hash_signs_in_and_is_upgraded() {
    run_test(async {
        let app = shared_app().await;
        // PHP 8.4 `password_hash` and a port of Drupal 10.3.x's phpass
        // `crypt`; see `models::legacy_password`.
        let cases = [
            (
                "$2y$05$XDmb0DlTuoaOuNS5WJL22e20PVe4OEoqrUBGtR9L/WJI63ZOacHh6",
                "pw1",
            ),
            (
                "$S$7abcdefghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja",
                "correct horse",
            ),
            ("$P$712345678fCTPDEK5pWc9v/SzXbiP60", "phpass-pw"),
            ("$H$6saltsaltS6PsuTt5wlCGAro3AVVcD/", "phpbb-pw"),
            (
                "U$S$9abcdefghZG.oWloBvzyWdnp4x.SdsGO0Xd27zN4aCkoQ//FM87x",
                "oldsite6",
            ),
            ("U$P$9abcdefgha8SFJQbGAZsLtB1EE.84h0", "oldsite6"),
        ];
        for (hash, password) in cases {
            let id = Uuid::now_v7();
            forget_rows(app, "users", vec![id]);
            let name = common::username("b296d_legacy");
            let mut line = user_line(id, &name);
            line["password_hash"] = json!(hash);
            run(app, &[line], false).await.expect("imports");
            assert_eq!(stored_pass(app, id).await, hash, "stored as given");

            // A wrong password fails and leaves the hash alone.
            assert_eq!(
                login_status(app, &name, "not-the-password").await,
                StatusCode::UNAUTHORIZED,
                "{hash}"
            );
            assert_eq!(stored_pass(app, id).await, hash);

            // The right one signs in, and the hash is now Argon2id.
            assert_eq!(
                login_status(app, &name, password).await,
                StatusCode::OK,
                "{hash}"
            );
            let upgraded = stored_pass(app, id).await;
            assert!(upgraded.starts_with("$argon2id$"), "{hash}");

            // The same password still signs in, now against Argon2id, and the
            // hash is not rewritten again.
            assert_eq!(login_status(app, &name, password).await, StatusCode::OK);
            assert_eq!(stored_pass(app, id).await, upgraded);
            assert_eq!(
                login_status(app, &name, "not-the-password").await,
                StatusCode::UNAUTHORIZED
            );
        }
    });
}

#[test]
fn a_hash_in_an_unknown_format_is_refused_and_not_echoed() {
    run_test(async {
        let app = shared_app().await;
        let id = Uuid::now_v7();
        forget_rows(app, "users", vec![id]);
        for secret in [
            "$2a$05$XDmb0DlTuoaOuNS5WJL22e20PVe4OEoqrUBGtR9L/WJI63ZOacHh6",
            "$Q$7abcdefghVlN8QUJsB/yphZcPoBD0ZQWAjUbSR75Cm7eZ4DAs9Ja",
            "5f4dcc3b5aa765d61d8327deb882cf99",
        ] {
            let mut line = user_line(id, &common::username("b296d_bad"));
            line["password_hash"] = json!(secret);
            let err = run(app, &[line], false).await.expect_err("refused");
            let text = format!("{err:#}");
            assert!(text.contains("Drupal"), "{text}");
            assert!(!text.contains(secret), "the hash is never echoed: {text}");
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(n, 0, "nothing was written");
        }
    });
}

/// An import that changes a comment waits for its thread before it locks the
/// comment, as a moderator's save does: in the other order the two would each
/// hold what the other needs.
#[test]
fn an_import_waits_for_the_thread_before_it_locks_a_comment() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let writer = author(app, "bg11p9_locks").await;
        let (item, comment) = (Uuid::now_v7(), Uuid::now_v7());
        forget_items(app, vec![item]);
        let line = |body: &str| comment_line(comment, item, None, writer, body, Y2015);
        let page = item_line(item, writer, "BG11p9 locks", Y2016);
        run(app, &[page.clone(), line("before")], false)
            .await
            .expect("imports");

        // A write to the thread is under way.
        let mut other = app.db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM item_aggregate \
             WHERE name = 'comments' AND key = $1 AND scope = 'all' FOR UPDATE",
        )
        .bind(item.to_string())
        .fetch_one(&mut *other)
        .await
        .unwrap();
        let changed = [page, line("after")];
        let importing = run(app, &changed, false);
        let writing = async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(holder)
                .fetch_one(&app.db)
                .await
                .unwrap();
                if waiting {
                    break;
                }
                tokio::task::yield_now().await;
            }
            let free = sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(comment)
                .execute(&mut *other)
                .await;
            let _ = other.rollback().await;
            free.map(|_| ())
        };
        let (report, free) = tokio::join!(importing, writing);
        free.expect("the import has not locked the comment");
        assert_eq!(report.expect("imports").of("comment").updated, 1);
    });
}
