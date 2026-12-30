#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `trovato import`'s `delete` record (B310): a migration that reruns can
//! remove records its source dropped, through the same path the kernel's own
//! admin delete uses, inside the import's own transaction.
//!
//! These pin: an item delete takes its revisions, comments, alias and search
//! entry with it, exactly as `ItemService::delete` does; a comment, an alias,
//! a tile and a file delete each remove their own row; a user delete is
//! refused while anything still references the account, and writes nothing;
//! an id that names nothing stored counts as unchanged, so a rerun is
//! idempotent; `--dry-run` reports the deletes and keeps nothing; and a
//! delete and a create of the same id in one file are refused, in either
//! order.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use serde_json::json;
use trovato_kernel::import::{ImportFailed, ImportReport, import};
use uuid::Uuid;

const Y2014: i64 = 1_388_534_400;
const Y2015: i64 = 1_420_070_400;

async fn run(
    app: &TestApp,
    lines: &[serde_json::Value],
    dry_run: bool,
) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let _turn = AT_ONCE
        .acquire()
        .await
        .expect("the semaphore is never closed");
    import(&app.state, text.as_bytes(), dry_run).await
}

fn delete_line(kind: &str, id: Uuid) -> serde_json::Value {
    json!({ "type": "delete", "kind": kind, "id": id })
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
        "title": title, "created": created
    })
}

fn comment_line(id: Uuid, item: Uuid, author: Uuid, body: &str, created: i64) -> serde_json::Value {
    json!({
        "type": "comment", "id": id, "item_id": item, "author_id": author,
        "subject": format!("Re: {body}"), "body": format!("<p>{body}</p>"),
        "created": created, "changed": created
    })
}

fn alias_line(id: Uuid, source: &str, alias: &str, created: i64) -> serde_json::Value {
    json!({
        "type": "alias", "id": id, "source": source, "alias": alias,
        "created": created, "changed": created
    })
}

fn tile_line(id: Uuid, machine_name: &str, created: i64) -> serde_json::Value {
    json!({
        "type": "tile", "id": id, "machine_name": machine_name, "label": "B310 tile",
        "region": "sidebar_first",
        "config": {"body": "<p>B310 tile</p>", "format": "filtered_html"},
        "created": created, "changed": created
    })
}

fn user_line(id: Uuid, name: &str, created: i64) -> serde_json::Value {
    json!({ "type": "user", "id": id, "name": name, "mail": format!("{name}@example.com"), "created": created })
}

/// A user to author imported content, removed with what it wrote.
async fn author(app: &TestApp, prefix: &str) -> Uuid {
    let name = common::username(prefix);
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

/// Delete `ids` (items), and whatever still points at them, when the test ends.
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
            let _ = sqlx::query(common::comments::REMOVE_ON)
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{id}"))
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM search_index_queue WHERE item_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        }
    });
}

/// Delete rows named by id in `table` when the test ends.
fn forget_rows(app: &TestApp, table: &'static str, ids: Vec<Uuid>) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for id in ids {
            let sql = match table {
                "tile" => common::tiles::REMOVE.to_string(),
                _ => format!("DELETE FROM {table} WHERE id = $1"),
            };
            let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .execute(&pool)
                .await;
        }
    });
}

async fn request(app: &TestApp, uri: &str) -> (StatusCode, String) {
    let response = app
        .request(Request::get(uri).body(Body::empty()).unwrap())
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn item_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn row_exists(app: &TestApp, table: &str, id: Uuid) -> bool {
    if table == "tile" {
        // The placement and the item it draws, both or neither.
        let placed = common::tiles::by_id(&app.db, id).await.is_some();
        assert_eq!(placed, item_exists(app, id).await);
        return placed;
    }
    sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM {table} WHERE id = $1)"
    )))
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

/// `(op, reason)` queued for `item_id`, if any.
async fn queued_search_op(app: &TestApp, item_id: Uuid) -> Option<(i16, String)> {
    sqlx::query_as("SELECT op, reason FROM search_index_queue WHERE item_id = $1")
        .bind(item_id)
        .fetch_optional(&app.db)
        .await
        .unwrap()
}

/// Deleting an item takes its revisions (`ON DELETE CASCADE`), its comments
/// (the same cascade), its alias (`Item::delete_in`'s own cleanup) and queues
/// its search entry for removal, exactly what `ItemService::delete` (the
/// admin delete button) does, because the import record calls the same
/// `Item::delete_in`.
#[test]
fn a_deleted_item_removes_its_revisions_comments_alias_and_search_entry() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let writer = author(app, "b310_item").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let comment = Uuid::now_v7();
        let alias = Uuid::now_v7();
        let address = format!("/b310/{}", item.simple());

        let setup = vec![
            item_line(item, writer, "B310 deletable", Y2014),
            comment_line(comment, item, writer, "a comment", Y2015),
            alias_line(alias, &format!("/item/{item}"), &address, Y2015),
        ];
        let report = run(app, &setup, false).await.expect("set up the item");
        assert_eq!(report.of("item").created, 1);
        assert_eq!(report.of("comment").created, 1);
        assert_eq!(report.of("alias").created, 1);
        assert_eq!(
            queued_search_op(app, item).await.map(|(op, _)| op),
            Some(1),
            "published on the live stage: queued as an upsert"
        );

        let (status, _) = request(app, &format!("/item/{item}")).await;
        assert_eq!(status, StatusCode::OK, "servable before the delete");

        // Drained before the delete, so the row the delete leaves behind (if
        // any) can only be one the delete itself (or the cascaded comment
        // delete) queued, not the upsert the setup above already queued and
        // this test never drained.
        sqlx::query("DELETE FROM search_index_queue WHERE item_id = $1")
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();
        assert!(
            queued_search_op(app, item).await.is_none(),
            "drained before the delete"
        );

        let report = run(app, &[delete_line("item", item)], false)
            .await
            .expect("delete the item");
        assert_eq!(report.of("item").deleted, 1, "{report:?}");
        assert_eq!(report.changes(), 1);

        assert!(!item_exists(app, item).await, "the item is gone");
        let revisions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item_revision WHERE item_id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(revisions, 0, "its revisions went with it");
        assert!(
            !row_exists(app, "comment", comment).await,
            "its comment went with it"
        );
        assert!(
            !row_exists(app, "url_alias", alias).await,
            "its alias went with it"
        );
        assert!(
            queued_search_op(app, item).await.is_some(),
            "the item was queued for reprocessing, as a direct delete would queue it; the \
             drain above rules out the only other row that could have made this pass \
             regardless of whether the delete queues anything at all"
        );

        // The delete bumped the item cache's generation from a background
        // task; a server (this one included) only drops its cached copy on
        // its next 250 ms poll, so the request right after the delete has to
        // let that land first, or it can still see the cached copy. Polled
        // until it does, rather than a fixed wait, so this holds under
        // however loaded the runner is, the same as `feed_test.rs`'s own
        // wait for a cache bump to reach a request.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            let (status, _) = request(app, &format!("/item/{item}")).await;
            if status == StatusCode::NOT_FOUND || std::time::Instant::now() >= deadline {
                break status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "gone from the running server too"
        );

        // Rerun: the id names nothing now, so it is unchanged, not deleted
        // again, which is what makes a rerun of the same file idempotent.
        let again = run(app, &[delete_line("item", item)], false)
            .await
            .expect("rerun");
        assert_eq!(again.of("item").deleted, 0);
        assert_eq!(again.of("item").unchanged, 1);
        assert_eq!(again.changes(), 0);
    });
}

#[test]
fn a_deleted_comment_is_removed_and_a_rerun_is_unchanged() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let writer = author(app, "b310_comment").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let comment = Uuid::now_v7();

        let setup = vec![
            item_line(item, writer, "B310 comment host", Y2014),
            comment_line(comment, item, writer, "goes away", Y2015),
        ];
        run(app, &setup, false).await.expect("set up");

        let report = run(app, &[delete_line("comment", comment)], false)
            .await
            .expect("delete the comment");
        assert_eq!(report.of("comment").deleted, 1);
        assert!(!row_exists(app, "comment", comment).await);

        let again = run(app, &[delete_line("comment", comment)], false)
            .await
            .expect("rerun");
        assert_eq!(again.of("comment").unchanged, 1);
        assert_eq!(again.changes(), 0);
    });
}

#[test]
fn a_deleted_alias_is_removed_and_a_rerun_is_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let writer = author(app, "b310_alias").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let alias = Uuid::now_v7();
        let address = format!("/b310-alias/{}", item.simple());

        let setup = vec![
            item_line(item, writer, "B310 aliased", Y2014),
            alias_line(alias, &format!("/item/{item}"), &address, Y2015),
        ];
        run(app, &setup, false).await.expect("set up");
        let (status, _) = request(app, &address).await;
        assert_eq!(status, StatusCode::OK);

        let report = run(app, &[delete_line("alias", alias)], false)
            .await
            .expect("delete the alias");
        assert_eq!(report.of("alias").deleted, 1);
        assert!(!row_exists(app, "url_alias", alias).await);
        let (status, _) = request(app, &address).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the running server dropped it too"
        );

        let again = run(app, &[delete_line("alias", alias)], false)
            .await
            .expect("rerun");
        assert_eq!(again.of("alias").unchanged, 1);
        assert_eq!(again.changes(), 0);
    });
}

#[test]
fn a_deleted_tile_is_removed_and_a_rerun_is_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let tile = Uuid::now_v7();
        forget_rows(app, "tile", vec![tile]);
        let machine = format!("b310_{}", tile.simple());

        run(app, &[tile_line(tile, &machine, Y2014)], false)
            .await
            .expect("set up");

        let report = run(app, &[delete_line("tile", tile)], false)
            .await
            .expect("delete the tile");
        assert_eq!(report.of("tile").deleted, 1);
        assert!(!row_exists(app, "tile", tile).await);

        let again = run(app, &[delete_line("tile", tile)], false)
            .await
            .expect("rerun");
        assert_eq!(again.of("tile").unchanged, 1);
        assert_eq!(again.changes(), 0);
    });
}

/// A fresh relative path under the files directory, in its own scratch
/// subdirectory so parallel tests never collide.
fn scratch_path(name: &str) -> String {
    format!("b310-test/{}/{name}", Uuid::now_v7().simple())
}

/// Write `data` at `rel`, inside the shared app's files directory. Removed
/// when the test ends.
async fn place_file(app: &TestApp, rel: &str, data: &[u8]) {
    let root = app
        .state
        .files()
        .local_dir()
        .expect("tests run against a local files directory");
    let full = root.join(rel);
    let dir = full.parent().expect("a parent directory").to_path_buf();
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("create the scratch subdirectory");
    tokio::fs::write(&full, data)
        .await
        .expect("write the scratch file");
    common::defer_cleanup(move || async move {
        let _ = tokio::fs::remove_dir_all(&dir).await;
    });
}

const FILE_BODY: &[u8] = b"a file a migration already copied onto disk";

fn file_line(id: Uuid, owner: Uuid, path: &str, created: i64) -> serde_json::Value {
    json!({
        "type": "file", "id": id, "owner_id": owner, "path": path,
        "filename": "b310.txt", "mime_type": "text/plain", "created": created,
    })
}

/// Deleting a `file` record unregisters the `file_managed` row and removes
/// the bytes behind it, once the import's transaction has committed: a row
/// kept with no bytes still denies access as a managed file would, but bytes
/// left behind with no row are unmanaged and served to anyone, so the bytes
/// are never the ones left outliving the row.
#[test]
fn a_deleted_file_unregisters_the_row_and_removes_the_bytes() {
    run_test(async {
        let app = shared_app().await;
        let owner = author(app, "b310_file").await;
        let id = Uuid::now_v7();
        let path = scratch_path("report.txt");
        place_file(app, &path, FILE_BODY).await;
        forget_rows(app, "file_managed", vec![id]);

        run(app, &[file_line(id, owner, &path, Y2014)], false)
            .await
            .expect("set up");

        let report = run(app, &[delete_line("file", id)], false)
            .await
            .expect("delete the file record");
        assert_eq!(report.of("file").deleted, 1);
        assert!(
            !row_exists(app, "file_managed", id).await,
            "the row is gone"
        );

        let root = app.state.files().local_dir().unwrap();
        assert!(
            tokio::fs::metadata(root.join(&path)).await.is_err(),
            "the bytes are gone too, once the row that gated access to them is"
        );

        let again = run(app, &[delete_line("file", id)], false)
            .await
            .expect("rerun");
        assert_eq!(again.of("file").unchanged, 1);
        assert_eq!(again.changes(), 0);
    });
}

/// `--dry-run` deletes nothing: not the row, and not the bytes behind it
/// either, because the bytes are only removed once the transaction that
/// unregistered the row has actually committed.
#[test]
fn a_dry_run_file_delete_leaves_the_row_and_the_bytes() {
    run_test(async {
        let app = shared_app().await;
        let owner = author(app, "b310_file").await;
        let id = Uuid::now_v7();
        let path = scratch_path("dry.txt");
        place_file(app, &path, FILE_BODY).await;
        forget_rows(app, "file_managed", vec![id]);

        run(app, &[file_line(id, owner, &path, Y2014)], false)
            .await
            .expect("set up");

        let report = run(app, &[delete_line("file", id)], true)
            .await
            .expect("dry run");
        assert_eq!(report.of("file").deleted, 1, "{report:?}");
        assert!(row_exists(app, "file_managed", id).await, "the row stayed");

        let root = app.state.files().local_dir().unwrap();
        let bytes = tokio::fs::read(root.join(&path))
            .await
            .expect("the bytes stayed too");
        assert_eq!(bytes, FILE_BODY);
    });
}

/// A `file` record on a later line of the same import, registering new bytes
/// at the exact path a `delete` just freed, keeps those bytes: the delete's
/// post-commit storage cleanup checks for a new claim on the same path
/// before removing anything, so it never deletes bytes a later line in the
/// same file just put to use.
#[test]
fn a_reclaimed_path_keeps_its_bytes_after_the_delete_that_freed_it() {
    run_test(async {
        let app = shared_app().await;
        let owner = author(app, "b310_file").await;
        let old_id = Uuid::now_v7();
        let new_id = Uuid::now_v7();
        let path = scratch_path("reused.txt");
        place_file(app, &path, FILE_BODY).await;
        forget_rows(app, "file_managed", vec![old_id, new_id]);

        run(app, &[file_line(old_id, owner, &path, Y2014)], false)
            .await
            .expect("set up");

        let report = run(
            app,
            &[
                delete_line("file", old_id),
                file_line(new_id, owner, &path, Y2015),
            ],
            false,
        )
        .await
        .expect("delete and re-register the same path");
        assert_eq!(report.of("file").deleted, 1);
        assert_eq!(report.of("file").created, 1);
        assert!(!row_exists(app, "file_managed", old_id).await);
        assert!(row_exists(app, "file_managed", new_id).await);

        let root = app.state.files().local_dir().unwrap();
        let bytes = tokio::fs::read(root.join(&path))
            .await
            .expect("the bytes the new row points at are still there");
        assert_eq!(bytes, FILE_BODY);
    });
}

/// A user delete is refused while an item, a revision, a comment or a file
/// still has it as author or owner: unlike every other delete path
/// (`UserService::delete` reattributes to the anonymous author), an import
/// `delete` names the record and writes nothing, so a migration never
/// reattributes content without the operator choosing to.
#[test]
fn a_referenced_user_refuses_the_delete_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let author_id = Uuid::now_v7();
        forget_rows(app, "users", vec![author_id]);
        let name = common::username("b310_referenced");

        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let comment = Uuid::now_v7();

        let setup = vec![
            user_line(author_id, &name, Y2014),
            item_line(item, author_id, "B310 authored", Y2014),
            comment_line(comment, item, author_id, "by the same author", Y2015),
        ];
        run(app, &setup, false).await.expect("set up");

        let error = run(app, &[delete_line("user", author_id)], false)
            .await
            .expect_err("refused: the item and comment still name this author");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(failed.message.contains(&author_id.to_string()), "{failed}");
        assert!(
            row_exists(app, "users", author_id).await,
            "nothing was written"
        );

        // A good record on another line does not sneak through either: the
        // whole file rolls back together.
        let other_user = Uuid::now_v7();
        forget_rows(app, "users", vec![other_user]);
        let other_name = common::username("b310_other");
        let error = run(
            app,
            &[
                user_line(other_user, &other_name, Y2014),
                delete_line("user", author_id),
            ],
            false,
        )
        .await
        .expect_err("still refused");
        error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(
            !row_exists(app, "users", other_user).await,
            "the whole import rolled back, including the earlier good line"
        );
    });
}

/// A user named by nothing but a past revision, or by nothing but a file it
/// owns, is refused too: the reference check covers every table a stored
/// account might still sit in, not only the ones a current item or a comment
/// touches.
#[test]
fn a_user_referenced_only_by_a_past_revision_or_only_by_a_file_is_also_refused() {
    run_test(async {
        let app = shared_app().await;

        // Referenced only through item_revision.author_id: the item's own
        // current author is someone else entirely.
        let revision_author = Uuid::now_v7();
        forget_rows(app, "users", vec![revision_author]);
        let other_writer = author(app, "b310_other_writer").await;
        let item = Uuid::now_v7();
        forget_items(app, vec![item]);
        let past_revision = Uuid::now_v7();
        let setup = vec![
            user_line(revision_author, &common::username("b310_rev_author"), Y2014),
            item_line(item, other_writer, "B310 current revision", Y2015),
            revision_line(
                past_revision,
                item,
                revision_author,
                "B310 past revision",
                Y2014,
            ),
        ];
        run(app, &setup, false).await.expect("set up");

        let error = run(app, &[delete_line("user", revision_author)], false)
            .await
            .expect_err("refused: a past revision still names this author");
        error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(
            row_exists(app, "users", revision_author).await,
            "nothing was written"
        );

        // Referenced only through file_managed.owner_id.
        let file_owner = Uuid::now_v7();
        forget_rows(app, "users", vec![file_owner]);
        let file_id = Uuid::now_v7();
        forget_rows(app, "file_managed", vec![file_id]);
        let path = scratch_path("b310-owned.txt");
        place_file(app, &path, FILE_BODY).await;
        run(
            app,
            &[
                user_line(file_owner, &common::username("b310_file_owner"), Y2014),
                file_line(file_id, file_owner, &path, Y2014),
            ],
            false,
        )
        .await
        .expect("set up the file owner");

        let error = run(app, &[delete_line("user", file_owner)], false)
            .await
            .expect_err("refused: a file it owns still names this author");
        error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(
            row_exists(app, "users", file_owner).await,
            "nothing was written"
        );
    });
}

/// A user nothing references deletes cleanly, and a rerun of the same delete
/// is unchanged.
#[test]
fn an_unreferenced_user_is_deleted_and_a_rerun_is_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let id = Uuid::now_v7();
        forget_rows(app, "users", vec![id]);
        let name = common::username("b310_unreferenced");

        run(app, &[user_line(id, &name, Y2014)], false)
            .await
            .expect("set up");

        let report = run(app, &[delete_line("user", id)], false)
            .await
            .expect("delete the user");
        assert_eq!(report.of("user").deleted, 1);
        assert!(!row_exists(app, "users", id).await);

        let again = run(app, &[delete_line("user", id)], false)
            .await
            .expect("rerun");
        assert_eq!(again.of("user").unchanged, 1);
        assert_eq!(again.changes(), 0);
    });
}

/// A user named by nothing but `config_revision.author_id`, or by nothing
/// but `stage_deletion.deleted_by`, is refused too: every other way of
/// deleting an account clears these two administrative provenance columns
/// rather than blocking on them, but an import `delete` must not erase who
/// made a config change or who deleted something in a stage as a side effect
/// of a line in a file.
#[test]
fn a_user_referenced_only_by_a_config_revision_or_a_stage_deletion_is_also_refused() {
    run_test(async {
        let app = shared_app().await;

        let config_author = Uuid::now_v7();
        forget_rows(app, "users", vec![config_author]);
        let revision_id = Uuid::now_v7();
        forget_rows(app, "config_revision", vec![revision_id]);
        run(
            app,
            &[user_line(
                config_author,
                &common::username("b310_config_author"),
                Y2014,
            )],
            false,
        )
        .await
        .expect("set up");
        sqlx::query(
            "INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id) \
             VALUES ($1, 'item_type', 'b310_test_type', '{}'::jsonb, $2, $3)",
        )
        .bind(revision_id)
        .bind(Y2014)
        .bind(config_author)
        .execute(&app.db)
        .await
        .expect("insert the config revision");

        let error = run(app, &[delete_line("user", config_author)], false)
            .await
            .expect_err("refused: a config revision still names this author");
        error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(
            row_exists(app, "users", config_author).await,
            "nothing was written"
        );

        let deleter = Uuid::now_v7();
        forget_rows(app, "users", vec![deleter]);
        let entity_id = Uuid::now_v7().to_string();
        run(
            app,
            &[user_line(deleter, &common::username("b310_deleter"), Y2014)],
            false,
        )
        .await
        .expect("set up");
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, \
             deleted_by) VALUES ($1, 'item', $2, $3, $4)",
        )
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .bind(&entity_id)
        .bind(Y2014)
        .bind(deleter)
        .execute(&app.db)
        .await
        .expect("insert the stage deletion");
        common::defer_cleanup({
            let pool = app.db.clone();
            let entity_id = entity_id.clone();
            move || async move {
                let _ = sqlx::query(
                    "DELETE FROM stage_deletion WHERE entity_type = 'item' AND entity_id = $1",
                )
                .bind(&entity_id)
                .execute(&pool)
                .await;
            }
        });

        let error = run(app, &[delete_line("user", deleter)], false)
            .await
            .expect_err("refused: a stage deletion still names this actor");
        error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(
            row_exists(app, "users", deleter).await,
            "nothing was written"
        );
    });
}

/// A user's delete ends its sessions and writes `account.deleted`, both only
/// once the import has committed: the two consequences `UserService::delete`
/// has, that a bare `User::delete_in` does not.
#[test]
fn a_deleted_user_s_sessions_end_and_its_deletion_is_audited() {
    run_test(async {
        let app = shared_app().await;
        let id = Uuid::now_v7();
        forget_rows(app, "users", vec![id]);
        let name = common::username("b310_session_ender");

        run(app, &[user_line(id, &name, Y2014)], false)
            .await
            .expect("set up");

        app.state
            .session_registry()
            .observe(
                id,
                Uuid::now_v7(),
                &format!("session-{}", Uuid::now_v7().simple()),
                "203.0.113.9",
                "Mozilla/5.0",
                false,
                chrono::Utc::now().timestamp(),
            )
            .await
            .expect("index a session");
        assert_eq!(
            app.state.session_registry().list(id).await.unwrap().len(),
            1,
            "the session is indexed before the delete"
        );

        let report = run(app, &[delete_line("user", id)], false)
            .await
            .expect("delete the user");
        assert_eq!(report.of("user").deleted, 1);

        assert_eq!(
            app.state.session_registry().list(id).await.unwrap().len(),
            0,
            "its session ended once the import committed"
        );

        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_audit_log WHERE kind = 'account.deleted' \
             AND subject_hash = $1",
        )
        .bind(trovato_kernel::audit::hash_subject(&id.to_string()))
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            audited, 1,
            "the deletion is audited, as every other path's is"
        );
    });
}

/// Deleting an id that was never stored counts as unchanged: a rerun of the
/// same delete changes nothing, every time.
#[test]
fn deleting_an_id_that_was_never_stored_is_unchanged() {
    run_test(async {
        let app = shared_app().await;
        for kind in ["item", "comment", "alias", "tile", "file", "user"] {
            let id = Uuid::now_v7();
            let report = run(app, &[delete_line(kind, id)], false)
                .await
                .unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert_eq!(report.of(kind).unchanged, 1, "{kind}");
            assert_eq!(report.of(kind).deleted, 0, "{kind}");
            assert_eq!(report.changes(), 0, "{kind}");
        }
    });
}

/// `--dry-run` reports the deletes it would make, and keeps nothing: the
/// record is still there afterward.
#[test]
fn a_dry_run_reports_deletes_and_keeps_nothing() {
    run_test(async {
        let app = shared_app().await;
        let tile = Uuid::now_v7();
        forget_rows(app, "tile", vec![tile]);
        let machine = format!("b310_dry_{}", tile.simple());
        run(app, &[tile_line(tile, &machine, Y2014)], false)
            .await
            .expect("set up");

        let report = run(app, &[delete_line("tile", tile)], true)
            .await
            .expect("dry run");
        assert!(report.dry_run);
        assert_eq!(report.of("tile").deleted, 1, "{report:?}");
        assert_eq!(report.changes(), 1, "the dry run saw the delete");
        assert!(
            row_exists(app, "tile", tile).await,
            "nothing was actually removed"
        );
    });
}

/// A delete and a create of the same id in one file are refused, in either
/// order, and nothing from that file is written.
#[test]
fn a_delete_and_a_create_of_the_same_id_in_one_file_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let tile = Uuid::now_v7();
        forget_rows(app, "tile", vec![tile]);
        let machine = format!("b310_conflict_{}", tile.simple());

        // Create, then delete, the same id, in one file: nothing is written,
        // not even the create on the earlier line.
        let error = run(
            app,
            &[tile_line(tile, &machine, Y2014), delete_line("tile", tile)],
            false,
        )
        .await
        .expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert_eq!(failed.line, 2, "{failed}");
        assert!(failed.message.contains("deleted"), "{failed}");
        assert!(!row_exists(app, "tile", tile).await, "nothing was written");

        // Delete, then create, the same id: refused the other way around too.
        let error = run(
            app,
            &[delete_line("tile", tile), tile_line(tile, &machine, Y2014)],
            false,
        )
        .await
        .expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert_eq!(failed.line, 2, "{failed}");
        assert!(!row_exists(app, "tile", tile).await, "nothing was written");
    });
}

/// A `delete` naming a kind the importer does not know fails that line by
/// name, and writes nothing.
#[test]
fn a_delete_naming_an_unknown_kind_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let error = run(app, &[delete_line("redirect", Uuid::now_v7())], false)
            .await
            .expect_err("refused");
        let failed = error
            .downcast_ref::<ImportFailed>()
            .expect("an ImportFailed");
        assert!(failed.message.contains("redirect"), "{failed}");
    });
}
