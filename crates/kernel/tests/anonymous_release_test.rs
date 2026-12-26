#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Releasing a deleted account's content as anonymous (B384b).
//!
//! The default is deletion; the opt in keeps what nothing forbids; a
//! forbidding content type or registered provider always wins.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::Item;
use trovato_kernel::services::anonymous_release::{AnonymousReleasePolicy, Decision, PolicySource};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

struct Fixture {
    user: Uuid,
    name: String,
    open_type: String,
    closed_type: String,
    open_item: Uuid,
    closed_item: Uuid,
    open_comment: Uuid,
    closed_comment: Uuid,
    file: Uuid,
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn make_type(app: &TestApp, allow: Option<bool>) -> String {
    let id = Uuid::now_v7().simple().to_string();
    let name = format!("b384b_{}", &id[id.len() - 16..]);
    let mut settings = serde_json::json!({ "fields": [] });
    if let Some(allow) = allow {
        settings["allow_anonymous_release"] = serde_json::Value::Bool(allow);
    }
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $2, 'Fixture type', true, 'Title', 'core', $3)",
    )
    .bind(&name)
    .bind(format!("Label {name}"))
    .bind(&settings)
    .execute(&app.db)
    .await
    .expect("seed item type");
    app.cleanup_content_type_on_exit(&name);
    app.state
        .content_types()
        .replace(
            &name,
            &format!("Label {name}"),
            Some("Fixture type"),
            settings,
        )
        .await
        .ok();
    name
}

/// An account with an item and a comment in each of two types: the closed
/// one has `allow_anonymous_release` off. A file hangs off the open item.
async fn fixture(app: &TestApp, closed_allows: Option<bool>) -> Fixture {
    let name = format!("rel_{}", Uuid::now_v7().simple());
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET display_name = $2 WHERE id = $1")
        .bind(user)
        .bind(format!("Shown {name}"))
        .execute(&app.db)
        .await
        .unwrap();
    let open_type = make_type(app, None).await;
    let closed_type = make_type(app, Some(closed_allows.unwrap_or(false))).await;
    let now = chrono::Utc::now().timestamp();
    let mut ids = Vec::new();
    for kind in [&open_type, &closed_type] {
        let item = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
             sticky, fields, language) \
             VALUES ($1, $2, 'Released title', $3, 1, $4, $4, 0, 0, '{}'::jsonb, 'en')",
        )
        .bind(item)
        .bind(kind)
        .bind(user)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, title, author_id, status, created, fields, log) \
             VALUES ($1, $2, 'Released title', $3, 1, $4, '{}'::jsonb, 'seed')",
        )
        .bind(Uuid::now_v7())
        .bind(item)
        .bind(user)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        let comment = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO comment (id, item_id, parent_id, author_id, body, body_format, status, \
             created, changed) VALUES ($1, $2, NULL, $3, 'A comment', 'plain_text', 1, $4, $4)",
        )
        .bind(comment)
        .bind(item)
        .bind(user)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        ids.push((item, comment));
    }
    let file = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed) \
         VALUES ($1, $2, 'a.txt', $3, 'text/plain', 1, 1, $4, $4)",
    )
    .bind(file)
    .bind(user)
    .bind(format!("local://b384b/{file}.txt"))
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
    // The open item's text shows it, as a save records it.
    let shown = serde_json::json!({ "body": format!("<a href=\"/files/b384b/{file}.txt\">a</a>") });
    sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
        .bind(ids[0].0)
        .bind(&shown)
        .execute(&app.db)
        .await
        .unwrap();
    let mut conn = app.db.acquire().await.unwrap();
    trovato_kernel::content::media::adopt_files(
        &mut conn,
        trovato_kernel::content::item_write::ItemRow {
            id: ids[0].0,
            item_type: &open_type,
            fields: &shown,
        },
        &[file],
        &[],
        None,
        None,
    )
    .await
    .expect("give the file its media item");
    drop(conn);

    let pool = app.db.clone();
    let all_items: Vec<Uuid> = ids.iter().map(|i| i.0).collect();
    defer_cleanup(move || async move {
        let _ = sqlx::query(
            "DELETE FROM security_audit_log WHERE kind = 'account.deleted' AND subject_hash = $1",
        )
        .bind(trovato_kernel::audit::hash_subject(&user.to_string()))
        .execute(&pool)
        .await;
        let _ = sqlx::query(
            "DELETE FROM item WHERE id = (SELECT media_id FROM file_managed WHERE id = $1)",
        )
        .bind(file)
        .execute(&pool)
        .await;
        let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
            .bind(file)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM comment WHERE item_id = ANY($1)")
            .bind(&all_items)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_revision WHERE item_id = ANY($1)")
            .bind(&all_items)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&all_items)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
            .bind(&all_items)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(&pool)
            .await;
    });
    Fixture {
        user,
        name,
        open_type,
        closed_type,
        open_item: ids[0].0,
        closed_item: ids[1].0,
        open_comment: ids[0].1,
        closed_comment: ids[1].1,
        file,
    }
}

async fn exists(app: &TestApp, table: &str, id: Uuid) -> bool {
    let sql = match table {
        "item" => "SELECT EXISTS(SELECT 1 FROM item WHERE id = $1)",
        "comment" => "SELECT EXISTS(SELECT 1 FROM comment WHERE id = $1)",
        _ => "SELECT EXISTS(SELECT 1 FROM file_managed WHERE id = $1)",
    };
    sqlx::query_scalar::<_, bool>(sql)
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn author_of(app: &TestApp, table: &str, id: Uuid) -> Uuid {
    let sql = if table == "item" {
        "SELECT author_id FROM item WHERE id = $1"
    } else {
        "SELECT author_id FROM comment WHERE id = $1"
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn delete(app: &TestApp, f: &Fixture, release: bool) {
    let acting = UserContext::authenticated(f.user, Vec::new());
    let users = app.state.users();
    let done = if release {
        users
            .delete_releasing(f.user, &acting, app.state.session_registry())
            .await
    } else {
        users
            .delete(f.user, &acting, app.state.session_registry())
            .await
    };
    assert!(done.expect("deletion must succeed"));
}

async fn event_details(app: &TestApp, f: &Fixture) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT details FROM security_audit_log WHERE kind = 'account.deleted' \
         AND subject_hash = $1 ORDER BY created DESC LIMIT 1",
    )
    .bind(trovato_kernel::audit::hash_subject(&f.user.to_string()))
    .fetch_one(&app.db)
    .await
    .expect("the deletion is audited")
}

#[test]
fn without_the_opt_in_everything_is_deleted() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, None).await;
        delete(app, &f, false).await;
        for id in [f.open_item, f.closed_item] {
            assert!(!exists(app, "item", id).await);
        }
        for id in [f.open_comment, f.closed_comment] {
            assert!(!exists(app, "comment", id).await);
        }
        assert!(!exists(app, "file_managed", f.file).await);
        let details = event_details(app, &f).await;
        assert_eq!(details["anonymous_release_opt_in"], false);
        assert_eq!(details["items_released"], 0);
    });
}

#[test]
fn opting_in_with_every_type_allowing_releases_it_all() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, Some(true)).await;
        let preview = app
            .state
            .users()
            .release_preview(f.user)
            .await
            .unwrap()
            .expect("the fixture account exists");
        assert_eq!((preview.items, preview.comments), (2, 2));
        assert!(preview.refusals.is_empty());
        sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
            .bind(vec![f.open_item, f.closed_item])
            .execute(&app.db)
            .await
            .unwrap();
        delete(app, &f, true).await;
        for id in [f.open_item, f.closed_item] {
            assert_eq!(
                author_of(app, "item", id).await,
                common::deleted_user_id(&app.db).await
            );
        }
        for id in [f.open_comment, f.closed_comment] {
            assert_eq!(
                author_of(app, "comment", id).await,
                common::deleted_user_id(&app.db).await
            );
        }
        let revisions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_revision WHERE item_id = ANY($1) AND author_id = $2",
        )
        .bind(vec![f.open_item, f.closed_item])
        .bind(common::deleted_user_id(&app.db).await)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            revisions, 2,
            "both revisions survive and pass to the anonymous author"
        );
        let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM file_managed WHERE id = $1")
            .bind(f.file)
            .fetch_one(&app.db)
            .await
            .expect("a file on a released item is kept");
        assert_eq!(owner, common::deleted_user_id(&app.db).await);
        let queued: i64 =
            sqlx::query_scalar("SELECT count(*) FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(vec![f.open_item, f.closed_item])
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(queued, 2, "released items are queued for reindexing");
        let details = event_details(app, &f).await;
        assert_eq!(details["anonymous_release_opt_in"], true);
        assert_eq!(details["items_released"], 2);
        assert_eq!(details["comments_released"], 2);
        assert_eq!(details["items_deleted"], 0);

        // Nothing public names the account.
        let page = app
            .request(
                Request::get(format!("/item/{}", f.open_item))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_text(page).await;
        assert!(!html.contains(&f.name), "the username must not show");
        assert!(!html.contains(&format!("Shown {}", f.name)));
    });
}

#[test]
fn a_forbidding_type_deletes_its_items_and_the_rest_is_released() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, None).await;
        let preview = app
            .state
            .users()
            .release_preview(f.user)
            .await
            .unwrap()
            .expect("the fixture account exists");
        assert_eq!((preview.items, preview.comments), (1, 1));
        assert_eq!((preview.items_refused, preview.comments_refused), (1, 1));
        assert_eq!(
            preview.refusals[0].label,
            format!("Label {}", f.closed_type)
        );
        delete(app, &f, true).await;
        assert_eq!(
            author_of(app, "item", f.open_item).await,
            common::deleted_user_id(&app.db).await
        );
        assert_eq!(
            author_of(app, "comment", f.open_comment).await,
            common::deleted_user_id(&app.db).await
        );
        assert!(!exists(app, "item", f.closed_item).await);
        assert!(!exists(app, "comment", f.closed_comment).await);
        let details = event_details(app, &f).await;
        assert_eq!(details["items_released"], 1);
        assert_eq!(details["items_deleted"], 1);
        let _ = &f.open_type;
    });
}

struct ForbidOne(Uuid);

#[async_trait::async_trait]
impl AnonymousReleasePolicy for ForbidOne {
    fn name(&self) -> &str {
        "test provider"
    }
    async fn assess(&self, item: &Item) -> Decision {
        if item.id == self.0 {
            Decision::Forbidden {
                by: PolicySource::Provider("test provider".into()),
                reason: "a group says no".into(),
            }
        } else {
            Decision::Allowed
        }
    }
}

#[test]
fn a_forbidding_provider_beats_an_allowing_type() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, Some(true)).await;
        // Registered for the life of the process, and only ever forbids this
        // fixture's item, which no other test has.
        app.state
            .users()
            .release_policies()
            .register(Arc::new(ForbidOne(f.open_item)));
        delete(app, &f, true).await;
        assert!(!exists(app, "item", f.open_item).await, "provider wins");
        assert!(!exists(app, "comment", f.open_comment).await);
        assert_eq!(
            author_of(app, "item", f.closed_item).await,
            common::deleted_user_id(&app.db).await
        );
    });
}

#[test]
fn a_comment_on_someone_elses_item_is_released_or_deleted_by_its_type() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, None).await;
        let other = fixture(app, None).await;
        // The first account comments on the second account's two items, one
        // of an allowing type and one of a forbidding type.
        let now = chrono::Utc::now().timestamp();
        let mut comments = Vec::new();
        for item in [other.open_item, other.closed_item] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO comment (id, item_id, parent_id, author_id, body, body_format, \
                 status, created, changed) VALUES ($1, $2, NULL, $3, 'Visiting', 'plain_text', 1, $4, $4)",
            )
            .bind(id)
            .bind(item)
            .bind(f.user)
            .bind(now)
            .execute(&app.db)
            .await
            .unwrap();
            comments.push(id);
        }
        let preview = app
            .state
            .users()
            .release_preview(f.user)
            .await
            .unwrap()
            .expect("the fixture account exists");
        assert_eq!((preview.items, preview.comments), (1, 2));
        assert_eq!((preview.items_refused, preview.comments_refused), (1, 2));
        delete(app, &f, true).await;
        assert_eq!(
            author_of(app, "comment", comments[0]).await,
            common::deleted_user_id(&app.db).await
        );
        assert!(!exists(app, "comment", comments[1]).await);
        assert!(exists(app, "item", other.open_item).await);
        assert!(exists(app, "item", other.closed_item).await);
        assert_eq!(
            author_of(app, "item", other.open_item).await,
            other.user,
            "someone else's item keeps its author"
        );
    });
}

/// The media item that owns `file`.
async fn media_of(app: &TestApp, file: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT media_id FROM file_managed WHERE id = $1")
        .bind(file)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A comment on someone else's media item is released; the media item is still
/// its author's.
#[test]
fn a_commented_media_item_keeps_its_author() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, None).await;
        let other = fixture(app, None).await;
        let media = media_of(app, other.file).await;
        assert_eq!(author_of(app, "item", media).await, other.user);
        let comment = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO comment (id, item_id, parent_id, author_id, body, body_format, \
             status, created, changed) VALUES ($1, $2, NULL, $3, 'Nice', 'plain_text', 1, 1, 1)",
        )
        .bind(comment)
        .bind(media)
        .bind(f.user)
        .execute(&app.db)
        .await
        .unwrap();
        let preview = app.state.users().release_preview(f.user).await.unwrap();
        let preview = preview.expect("the fixture account exists");
        assert_eq!((preview.items, preview.comments), (1, 2));
        delete(app, &f, true).await;
        assert_eq!(author_of(app, "item", media).await, other.user);
        assert_eq!(
            author_of(app, "comment", comment).await,
            common::deleted_user_id(&app.db).await
        );
    });
}

/// A media item something forbids releasing goes, with its file, though a
/// released post shows it: the post stays without it, and the preview says so.
#[test]
fn a_forbidden_media_item_goes_even_when_a_released_post_shows_it() {
    run_test(async {
        let app = shared_app().await;
        let f = fixture(app, Some(true)).await;
        let media = media_of(app, f.file).await;
        app.state
            .users()
            .release_policies()
            .register(Arc::new(ForbidOne(media)));
        let preview = app.state.users().release_preview(f.user).await.unwrap();
        let preview = preview.expect("the fixture account exists");
        assert_eq!((preview.items, preview.items_refused), (2, 1));
        delete(app, &f, true).await;
        assert!(!exists(app, "item", media).await, "the media item goes");
        assert!(!exists(app, "file_managed", f.file).await, "and its file");
        assert_eq!(
            author_of(app, "item", f.open_item).await,
            common::deleted_user_id(&app.db).await
        );
        let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(f.open_item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(
            !fields.to_string().contains(&f.file.to_string()),
            "{fields}"
        );
    });
}

/// An account made, loaded, and its row removed again: the id of an account
/// that no longer exists, as a page that loaded it sees it once another
/// administrator (or another test) has deleted it.
async fn vanished_account(app: &TestApp) -> Uuid {
    let name = common::username("b575au_gone");
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let (db, owned) = (app.db.clone(), name.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&owned)
            .execute(&db)
            .await;
    });
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    // This process's own writes (accounts made, a sign in) clear the account
    // cache on the next poll: wait for that first, so the load below stays
    // cached. A write from another process can still clear it; the page then
    // finds the account missing at its first load, and answers the same.
    assert!(
        trovato_kernel::cache::generation::settled(std::time::Duration::from_secs(120)).await,
        "the cache generation watcher did not act on this process's writes"
    );
    // Loaded first, so the account cache still holds it once its row is gone:
    // the page finds it as it did a moment before the deletion, and only the
    // steps after that load see it missing.
    assert!(
        app.state.users().find_by_id(id).await.unwrap().is_some(),
        "the account loads before its row is removed"
    );
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    id
}

#[test]
fn the_preview_of_an_account_that_is_gone_says_so_and_is_not_an_error() {
    run_test(async {
        let app = shared_app().await;
        let gone = vanished_account(app).await;
        let preview = app.state.users().release_preview(gone).await;
        assert!(
            preview.is_ok(),
            "a missing account is an answer, not a database error: {preview:?}"
        );
        assert!(
            preview.unwrap().is_none(),
            "a missing account has no release counts"
        );
    });
}

#[test]
fn the_admin_delete_page_of_an_account_that_is_gone_is_not_found() {
    run_test(async {
        let app = shared_app().await;
        // Not an administrator: an administrator account this test removed
        // could be the one another test's deletion counted on, and the
        // last administrator guard would refuse that deletion.
        let (manager, cookies) =
            common::user_holding(app, "b575au_manager", &["administer users"]).await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(manager)
                .execute(&db)
                .await;
        });
        let gone = vanished_account(app).await;
        let response = app
            .request_with_cookies(
                Request::get(format!("/admin/people/{gone}/delete"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let body = body_text(response).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    });
}
