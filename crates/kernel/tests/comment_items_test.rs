#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Comments as items (BG11 part 8): `ItemService` creates, edits, deletes and
//! reads a thread of comments stored as items of kind `comment`, with the
//! rules the `comment` table's routes hold today.
//!
//! These tests write through `ItemService` and read rows, keys and counts back
//! with SQL. The routes still use the `comment` table, so no test here goes
//! through a comment route; the ones that serve a page show that a comment
//! item is on none of them. The plans are read on a scratch database of their
//! own, on one comment with 100,000 replies.
//!
//! Every host type here is named `bg11p8_…`; a test removes its hosts when it
//! ends, and their comments, counts and queue rows go with them.

mod common;

use std::collections::BTreeSet;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::aggregate;
use trovato_kernel::auth_scope::{Scope, TokenGrant, effective_rights};
use trovato_kernel::content::comment_kind::{
    self, CommentChange, CommentItem, CommentRefused, NewComment, ThreadCursor, ThreadOrder,
};
use trovato_kernel::models::{Comment, CreateItem, SiteConfig, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Held shared by every test whose comments must be published as posted, and
/// alone by the one that changes the site's default status: the name every
/// suite that changes it takes.
static DEFAULT_STATUS: common::SiteLock = common::SiteLock::new("comment_default_status");

// =============================================================================
// Fixture
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

fn holder(id: Uuid, permissions: &[&str]) -> UserContext {
    UserContext::authenticated(id, permissions.iter().map(|p| p.to_string()).collect())
}

/// A type whose items take comments as `mode` says, removed with its items
/// (and their comments) when the test ends.
async fn host_type(app: &TestApp, mode: &str) -> String {
    let name = format!("bg11p8_{}", suffix());
    app.cleanup_content_type_on_exit(&name);
    let (pool, owned) = (app.db.clone(), name.clone());
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item_aggregate WHERE name = 'comments' AND key IN \
             (SELECT id::text FROM item WHERE type = $1)",
            "DELETE FROM url_alias WHERE source IN \
             (SELECT '/item/' || id::text FROM item WHERE type = $1)",
            "DELETE FROM item WHERE host_id IN (SELECT id FROM item WHERE type = $1)",
            "DELETE FROM item WHERE type = $1",
        ] {
            let _ = sqlx::query(sql).bind(&owned).execute(&pool).await;
        }
    });
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": [] }))
        .await
        .expect("register the host type");
    sqlx::query("UPDATE item_type SET settings = settings || $2 WHERE type = $1")
        .bind(&name)
        .bind(json!({ "comment_mode": mode }))
        .execute(&app.db)
        .await
        .expect("set the type's comment mode");
    name
}

/// A Live item of `item_type` with `status`.
async fn host_of(app: &TestApp, item_type: &str, status: i16) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title: format!("bg11p8 host {}", suffix()),
                author_id: Uuid::nil(),
                status: Some(status),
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
        .expect("create the host")
        .id
}

/// A published item that takes comments, of a type of its own.
async fn host(app: &TestApp) -> Uuid {
    let item_type = host_type(app, "open").await;
    host_of(app, &item_type, 1).await
}

fn said(host: Uuid, parent: Option<Uuid>, body: &str) -> NewComment {
    NewComment {
        host_id: host,
        parent_id: parent,
        subject: None,
        body: Some(body.to_string()),
        body_format: None,
    }
}

/// An account of the test's own, removed when it ends: call it before making the
/// host, whose cleanup then runs first and takes the comments it wrote.
async fn account(app: &TestApp) -> Uuid {
    let (name, _) = common::owned_login(app, "bg11p8", false).await;
    common::user_id_of(app, &name).await
}

async fn post(app: &TestApp, host: Uuid, parent: Option<Uuid>, body: &str) -> CommentItem {
    app.state
        .items()
        .create_comment(said(host, parent, body), &admin())
        .await
        .expect("post a comment")
}

async fn set_status(app: &TestApp, id: Uuid, status: i16) {
    app.state
        .items()
        .update_comment(
            id,
            CommentChange {
                status: Some(status),
                ..Default::default()
            },
            &admin(),
        )
        .await
        .expect("change the status")
        .expect("the comment");
}

/// The refusal `result` carries, by name.
fn refusal<T: std::fmt::Debug>(result: anyhow::Result<T>) -> CommentRefused {
    let e = result.expect_err("refused");
    match e.downcast_ref::<CommentRefused>() {
        Some(refused) => *refused,
        None => panic!("not a comment refusal: {e:#}"),
    }
}

/// The `(public, all)` counts of `host`.
async fn counts(app: &TestApp, host: Uuid) -> (i64, i64) {
    let read = |scope| {
        let (pool, key) = (app.db.clone(), host.to_string());
        async move {
            aggregate::value(&pool, aggregate::COMMENTS, &key, scope)
                .await
                .unwrap()
        }
    };
    (read(aggregate::PUBLIC).await, read(aggregate::ALL).await)
}

/// The bodies of the whole thread as `user` reads it, `limit` a page.
async fn bodies_as(
    app: &TestApp,
    host: Uuid,
    order: ThreadOrder,
    limit: usize,
    user: &UserContext,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut after: Option<ThreadCursor> = None;
    // A thread of these tests is far shorter than this many pages: a cursor
    // that does not move fails here rather than hangs.
    for _ in 0..200 {
        let page = app
            .state
            .items()
            .comment_thread(host, order, after.as_ref(), limit, user)
            .await
            .expect("read a page");
        assert!(page.comments.len() <= limit, "a page holds its limit");
        out.extend(page.comments.into_iter().map(|c| c.comment.body));
        match page.next {
            Some(next) => after = Some(next),
            None => return out,
        }
    }
    panic!("the cursor never reached the end");
}

async fn bodies(app: &TestApp, host: Uuid, order: ThreadOrder, limit: usize) -> Vec<String> {
    bodies_as(app, host, order, limit, &admin()).await
}

// =============================================================================
// Thread keys
// =============================================================================

/// Keys sort into thread order past the point where a segment grows a digit,
/// each reply directly under its parent, and the three orders read them.
#[test]
fn keys_sort_into_thread_order() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        let mut expected = Vec::new();
        let first = post(app, h, None, "r0").await;
        assert_eq!(first.thread, "11");
        assert_eq!(first.comment.depth, 0);
        let mut roots = vec![first];
        for n in 1..40 {
            roots.push(post(app, h, None, &format!("r{n}")).await);
        }
        // Forty replies to the first root, so its children pass `1z` too, and
        // one below the last of them.
        let mut last = None;
        for n in 0..40 {
            last = Some(post(app, h, Some(roots[0].comment.id), &format!("r0.{n}")).await);
        }
        let last = last.unwrap();
        assert_eq!(last.comment.depth, 1);
        let deep = post(app, h, Some(last.comment.id), "r0.39.0").await;
        assert_eq!(deep.comment.depth, 2);
        assert!(deep.thread.starts_with(&format!("{}.", last.thread)));

        expected.push("r0".to_string());
        expected.extend((0..40).map(|n| format!("r0.{n}")));
        expected.push("r0.39.0".to_string());
        expected.extend((1..40).map(|n| format!("r{n}")));
        for limit in [7, 50, 200] {
            assert_eq!(
                bodies(app, h, ThreadOrder::OldestFirst, limit).await,
                expected,
                "oldest first, {limit} a page"
            );
        }

        let mut newest: Vec<String> = (1..40).rev().map(|n| format!("r{n}")).collect();
        newest.push("r0".to_string());
        newest.extend((0..40).map(|n| format!("r0.{n}")));
        newest.push("r0.39.0".to_string());
        for limit in [7, 50, 200] {
            assert_eq!(
                bodies(app, h, ThreadOrder::NewestFirst, limit).await,
                newest,
                "newest first, {limit} a page"
            );
        }

        // Flat is by date and id: the order posted.
        let mut flat: Vec<String> = (0..40).map(|n| format!("r{n}")).collect();
        flat.extend((0..40).map(|n| format!("r0.{n}")));
        flat.push("r0.39.0".to_string());
        let order: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE host_id = $1 AND kind = 1 ORDER BY created, id",
        )
        .bind(h)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(order.len(), flat.len());
        let oldest = bodies(
            app,
            h,
            ThreadOrder::Flat {
                newest_first: false,
            },
            7,
        )
        .await;
        let mut reversed = bodies(app, h, ThreadOrder::Flat { newest_first: true }, 7).await;
        reversed.reverse();
        assert_eq!(oldest, reversed);
        assert_eq!(oldest, flat);
    });
}

/// A reply names a comment of the same host, and nothing else.
#[test]
fn a_reply_to_another_hosts_comment_is_refused() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let (here, there) = (host(app).await, host(app).await);
        let elsewhere = post(app, there, None, "elsewhere").await;
        let items = app.state.items();
        assert_eq!(
            refusal(
                items
                    .create_comment(said(here, Some(elsewhere.comment.id), "x"), &admin())
                    .await
            ),
            CommentRefused::ParentElsewhere
        );
        for not_a_comment in [Uuid::now_v7(), here] {
            assert_eq!(
                refusal(
                    items
                        .create_comment(said(here, Some(not_a_comment), "x"), &admin())
                        .await
                ),
                CommentRefused::ParentNotFound
            );
        }
        assert_eq!(counts(app, here).await, (0, 0), "nothing was written");
    });
}

/// Twenty concurrent replies to one parent get twenty distinct keys, and the
/// counts lose none.
#[test]
fn twenty_concurrent_replies_get_twenty_keys() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        let parent = post(app, h, None, "parent").await;
        let mut writes = tokio::task::JoinSet::new();
        for n in 0..20 {
            let state = app.state.clone();
            let parent = parent.comment.id;
            writes.spawn(async move {
                state
                    .items()
                    .create_comment(said(h, Some(parent), &format!("reply {n}")), &admin())
                    .await
            });
        }
        let mut keys = BTreeSet::new();
        while let Some(write) = writes.join_next().await {
            keys.insert(write.unwrap().expect("the reply").thread);
        }
        assert_eq!(keys.len(), 20, "{keys:?}");
        assert!(
            keys.iter()
                .all(|k| k.starts_with(&format!("{}.", parent.thread)))
        );
        assert_eq!(counts(app, h).await, (21, 21));
    });
}

// =============================================================================
// Hidden parents
// =============================================================================

/// A hidden parent hides its replies at every level, on whatever page they
/// fall: also on one that starts inside them.
#[test]
fn a_hidden_parent_hides_its_replies() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        post(app, h, None, "before").await;
        let hidden = post(app, h, None, "hidden").await;
        let mut inside = Vec::new();
        for n in 0..6 {
            let reply = post(app, h, Some(hidden.comment.id), &format!("reply {n}")).await;
            inside.push(post(app, h, Some(reply.comment.id), &format!("below {n}")).await);
        }
        let after = post(app, h, None, "after").await;

        for status in [0, 2, 3] {
            set_status(app, hidden.comment.id, status).await;
            for limit in [1, 3, 50] {
                assert_eq!(
                    bodies(app, h, ThreadOrder::OldestFirst, limit).await,
                    ["before", "after"],
                    "status {status}, {limit} a page"
                );
                assert_eq!(
                    bodies(app, h, ThreadOrder::NewestFirst, limit).await,
                    ["after", "before"]
                );
                assert_eq!(
                    bodies(
                        app,
                        h,
                        ThreadOrder::Flat {
                            newest_first: false
                        },
                        limit
                    )
                    .await,
                    ["before", "after"]
                );
            }
            // A page that starts inside the hidden subtree: its cursor is a
            // reply's key, whose hidden ancestor is on no page after it.
            let items = app.state.items();
            for cursor in [
                ThreadCursor::Key(inside[2].thread.clone()),
                ThreadCursor::Key(inside[5].thread.clone()),
            ] {
                let page = items
                    .comment_thread(h, ThreadOrder::OldestFirst, Some(&cursor), 50, &admin())
                    .await
                    .unwrap();
                let shown: Vec<&str> = page
                    .comments
                    .iter()
                    .map(|c| c.comment.body.as_str())
                    .collect();
                assert_eq!(shown, ["after"], "from {cursor:?}");
            }
            let cursor = ThreadCursor::Root {
                root: hidden.thread.clone(),
                last: inside[2].thread.clone(),
            };
            let page = items
                .comment_thread(h, ThreadOrder::NewestFirst, Some(&cursor), 50, &admin())
                .await
                .unwrap();
            let shown: Vec<&str> = page
                .comments
                .iter()
                .map(|c| c.comment.body.as_str())
                .collect();
            assert_eq!(shown, ["before"], "from {cursor:?}");
        }

        // A reply hidden itself hides what is below it and nothing else.
        set_status(app, hidden.comment.id, 1).await;
        let reply = inside[0].comment.parent_id.unwrap();
        set_status(app, reply, 2).await;
        let shown = bodies(app, h, ThreadOrder::OldestFirst, 2).await;
        assert!(!shown.contains(&"reply 0".to_string()));
        assert!(!shown.contains(&"below 0".to_string()));
        assert!(shown.contains(&"below 1".to_string()));
        assert_eq!(shown.len(), 13);
        assert_eq!(shown.last().unwrap(), "after");
        assert_eq!(after.comment.depth, 0);
    });
}

// =============================================================================
// Deletes
// =============================================================================

/// Deleting a comment deletes its replies at every level and moves the counts
/// by exactly that many.
#[test]
fn deleting_a_comment_deletes_its_replies() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        let kept = post(app, h, None, "kept").await;
        let gone = post(app, h, None, "gone").await;
        let reply = post(app, h, Some(gone.comment.id), "reply").await;
        let below = post(app, h, Some(reply.comment.id), "below").await;
        let held = post(app, h, Some(gone.comment.id), "held").await;
        set_status(app, held.comment.id, 2).await;
        // The next root's key follows the deleted one's: a range one key too
        // wide would take it.
        let next = post(app, h, None, "next").await;
        assert_eq!(counts(app, h).await, (5, 6));

        let items = app.state.items();
        assert!(
            items
                .delete_comment(gone.comment.id, &admin())
                .await
                .unwrap()
        );
        let left: BTreeSet<Uuid> =
            sqlx::query_scalar("SELECT id FROM item WHERE host_id = $1 AND kind = 1")
                .bind(h)
                .fetch_all(&app.db)
                .await
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(left, BTreeSet::from([kept.comment.id, next.comment.id]));
        assert_eq!(counts(app, h).await, (2, 2));
        for id in [gone.comment.id, below.comment.id] {
            assert!(!items.delete_comment(id, &admin()).await.unwrap());
            assert!(items.comment(id).await.unwrap().is_none());
        }

        // The generic delete is the same delete.
        assert!(items.delete(next.comment.id, &admin()).await.unwrap());
        assert_eq!(counts(app, h).await, (1, 1));
        // And a deleted host leaves no comment and no count.
        assert!(items.delete(h, &admin()).await.unwrap());
        assert!(items.comment(kept.comment.id).await.unwrap().is_none());
        let rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_aggregate WHERE name = 'comments' AND key = $1",
        )
        .bind(h.to_string())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(rows, 0);
    });
}

/// A reply posted while its parent is deleted is refused or deleted with it,
/// never orphaned, and the counts are the rows either way.
#[test]
fn a_reply_racing_a_delete_is_never_orphaned() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        for round in 0..12 {
            let parent = post(app, h, None, "parent").await.comment.id;
            let nested = post(app, h, Some(parent), "nested").await.comment.id;
            let start = std::sync::Arc::new(tokio::sync::Barrier::new(3));
            let mut replies = Vec::new();
            for target in [parent, nested] {
                let (state, start) = (app.state.clone(), start.clone());
                replies.push(tokio::spawn(async move {
                    start.wait().await;
                    state
                        .items()
                        .create_comment(said(h, Some(target), "late"), &admin())
                        .await
                }));
            }
            let (state, gate) = (app.state.clone(), start.clone());
            let delete = tokio::spawn(async move {
                gate.wait().await;
                state.items().delete_comment(parent, &admin()).await
            });
            assert!(delete.await.unwrap().expect("the delete"));
            for reply in replies {
                if let Err(e) = reply.await.unwrap() {
                    assert_eq!(
                        e.downcast_ref::<CommentRefused>(),
                        Some(&CommentRefused::ParentNotFound),
                        "round {round}: {e:#}"
                    );
                }
            }
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE host_id = $1")
                .bind(h)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(left, 0, "round {round}: no reply outlives its parent");
            assert_eq!(counts(app, h).await, (0, 0), "round {round}");
        }
    });
}

/// Seed `n` replies under `root` with SQL, as `ItemService` would leave them,
/// and the counts with them.
async fn seed_replies(pool: &sqlx::PgPool, host: Uuid, root: &CommentItem, n: u64) {
    let keys: Vec<String> = (1..=n)
        .map(|i| format!("{}.{}", root.thread, comment_kind::segment(i)))
        .collect();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                           sticky, fields, language, tenant_id, host_id, thread, kind) \
         SELECT gen_random_uuid(), 'comment', '', $3, 1, h.created, h.created, 0, 0, \
                jsonb_build_object('body', jsonb_build_object('value', 'seed', 'format', 'filtered_html'), \
                                   'parent', $4::text), \
                'en', h.tenant_id, h.id, k, 1 \
         FROM item h, unnest($2::text[]) k WHERE h.id = $1",
    )
    .bind(host)
    .bind(&keys)
    .bind(Uuid::nil())
    .bind(root.comment.id.to_string())
    .execute(pool)
    .await
    .expect("seed the replies");
}

/// A subtree over the limit goes in batches from the queue: the comment and
/// all its replies are gone from the page at once, and a run of the queue
/// leaves no row and an exact count.
#[test]
fn a_large_subtree_is_deleted_by_the_queue() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        let kept = post(app, h, None, "kept").await;
        let root = post(app, h, None, "root").await;
        let extra = 5;
        let n = comment_kind::DELETE_AT_ONCE as u64 + extra;
        seed_replies(&app.db, h, &root, n).await;
        aggregate::rebuild_key_with(&app.db, aggregate::COMMENTS, &h.to_string(), |_| async {})
            .await
            .unwrap();
        assert_eq!(counts(app, h).await, (n as i64 + 2, n as i64 + 2));

        let items = app.state.items();
        assert!(
            items
                .delete_comment(root.comment.id, &admin())
                .await
                .unwrap()
        );
        assert!(items.comment(root.comment.id).await.unwrap().is_none());
        assert_eq!(counts(app, h).await.0, 1, "nobody sees a reply any more");
        assert_eq!(
            bodies(app, h, ThreadOrder::NewestFirst, 50).await,
            ["kept"],
            "the replies are hidden at once"
        );
        // A new root never takes the deleted one's key while its replies wait.
        let next = post(app, h, None, "next").await;
        assert!(next.thread > root.thread);

        let left = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE host_id = $1")
                .bind(h)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        // Another process on this database may hold the job: wait for it.
        let mut rows = left().await;
        assert_eq!(rows, n as i64 + 2, "the replies wait for the queue");
        while rows != 2 {
            tokio::task::yield_now().await;
            app.state
                .cron()
                .drain_comment_deletes()
                .await
                .expect("drain the queue");
            rows = left().await;
        }
        assert_eq!(counts(app, h).await, (2, 2));
        assert!(items.comment(kept.comment.id).await.unwrap().is_some());
    });
}

// =============================================================================
// Counts
// =============================================================================

/// `public` counts the published comments no hidden comment is above, `all`
/// every comment, whatever a status change does; the rebuild agrees.
#[test]
fn counts_follow_every_status_change() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        let root = post(app, h, None, "root").await.comment.id;
        let reply = post(app, h, Some(root), "reply").await.comment.id;
        let below = post(app, h, Some(reply), "below").await.comment.id;
        post(app, h, Some(root), "second").await;
        assert_eq!(counts(app, h).await, (4, 4));

        for (id, status, public) in [
            (reply, 2, 2),
            (reply, 3, 2),
            (root, 0, 0),
            (reply, 1, 0),
            (root, 1, 4),
            (below, 3, 3),
            (root, 2, 0),
            (below, 1, 0),
            (root, 1, 4),
        ] {
            set_status(app, id, status).await;
            assert_eq!(counts(app, h).await, (public, 4), "{id} to {status}");
            assert_eq!(
                bodies(app, h, ThreadOrder::OldestFirst, 50).await.len() as i64,
                public,
                "the count is what the page shows"
            );
        }

        // A comment posted under a hidden one is in `all` alone.
        set_status(app, reply, 0).await;
        post(app, h, Some(reply), "unseen").await;
        assert_eq!(counts(app, h).await, (2, 5));

        // The generic update moves them the same way.
        app.state
            .items()
            .update(
                reply,
                UpdateItem {
                    title: None,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(counts(app, h).await, (5, 5));

        // A hand corrupted count is restored from the rows.
        sqlx::query("UPDATE item_aggregate SET value = 99 WHERE name = 'comments' AND key = $1")
            .bind(h.to_string())
            .execute(&app.db)
            .await
            .unwrap();
        set_status(app, below, 2).await;
        aggregate::rebuild_key_with(&app.db, aggregate::COMMENTS, &h.to_string(), |_| async {})
            .await
            .unwrap();
        assert_eq!(counts(app, h).await, (4, 5));
    });
}

// =============================================================================
// Writing: the refusals and the status of a new comment
// =============================================================================

#[test]
fn a_comment_is_refused_where_todays_route_refuses_it() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let items = app.state.items();
        let author = account(app).await;
        let h = host(app).await;
        let poster = holder(author, &["access content", "post comments"]);

        assert_eq!(
            refusal(
                items
                    .create_comment(said(Uuid::now_v7(), None, "x"), &admin())
                    .await
            ),
            CommentRefused::HostNotFound
        );
        // A host the writer may not see is one that is not there.
        let hidden = host_of(app, &host_type(app, "open").await, 0).await;
        assert_eq!(
            refusal(items.create_comment(said(hidden, None, "x"), &poster).await),
            CommentRefused::HostNotFound
        );
        for mode in ["closed", "hidden"] {
            let shut = host_of(app, &host_type(app, mode).await, 1).await;
            assert_eq!(
                refusal(items.create_comment(said(shut, None, "x"), &admin()).await),
                CommentRefused::Closed,
                "{mode}"
            );
        }
        // The item's own mode wins over its type's.
        let shut_here = host(app).await;
        sqlx::query("UPDATE item SET comment_mode = 'closed' WHERE id = $1")
            .bind(shut_here)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(
            refusal(
                items
                    .create_comment(said(shut_here, None, "x"), &admin())
                    .await
            ),
            CommentRefused::Closed
        );
        assert_eq!(
            refusal(
                items
                    .create_comment(
                        said(h, None, "x"),
                        &holder(Uuid::now_v7(), &["access content"])
                    )
                    .await
            ),
            CommentRefused::Denied
        );
        // A comment is not a host.
        let first = post(app, h, None, "first").await.comment.id;
        assert_eq!(
            refusal(items.create_comment(said(first, None, "x"), &admin()).await),
            CommentRefused::HostNotFound
        );
        // Neither a subject nor a body; a subject over the limit.
        for (subject, body) in [
            (None, None),
            (Some("  "), Some(" \n")),
            (Some("s".repeat(256).as_str()), Some("x")),
        ] {
            let refused = items
                .create_comment(
                    NewComment {
                        subject: subject.map(str::to_string),
                        body: body.map(str::to_string),
                        ..said(h, None, "")
                    },
                    &poster,
                )
                .await
                .expect_err("refused");
            assert!(
                refused
                    .downcast_ref::<trovato_kernel::content::InvalidFieldValues>()
                    .is_some(),
                "{refused:#}"
            );
        }
        // Either will do.
        let subject_only = items
            .create_comment(
                NewComment {
                    subject: Some(" Only a subject ".to_string()),
                    body: None,
                    ..said(h, None, "")
                },
                &poster,
            )
            .await
            .expect("a subject alone");
        assert_eq!(
            subject_only.comment.subject.as_deref(),
            Some("Only a subject")
        );
        assert_eq!(subject_only.comment.body, "");
        assert_eq!(counts(app, h).await, (2, 2));

        // The generic create cannot place a comment, so it makes none.
        let generic = items
            .create(
                CreateItem {
                    item_type: "comment".to_string(),
                    title: "x".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(json!({ "body": { "value": "x" } })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin(),
            )
            .await;
        assert_eq!(refusal(generic), CommentRefused::NoHost);
    });
}

/// Comment items are Live only: not on a host in a stage, not saved in one.
#[test]
fn a_comment_in_a_stage_is_refused() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let items = app.state.items();
        let h = host(app).await;
        let comment = post(app, h, None, "live").await.comment.id;
        let stage = common::create_test_stage(app, "bg11p8").await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM url_alias WHERE stage_id = $1",
                "DELETE FROM item WHERE stage_id = $1",
                "DELETE FROM stage_config WHERE tag_id = $1",
                "DELETE FROM category_tag WHERE id = $1",
            ] {
                let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
            }
        });
        let change = UpdateItem {
            title: Some("staged".to_string()),
            status: None,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        assert_eq!(
            refusal(
                items
                    .update_in_stage(comment, change.clone(), stage, &admin())
                    .await
            ),
            CommentRefused::LiveOnly
        );
        assert_eq!(
            refusal(
                items
                    .update(
                        comment,
                        UpdateItem {
                            stage_id: Some(stage),
                            ..change
                        },
                        &admin()
                    )
                    .await
            ),
            CommentRefused::LiveOnly
        );
        let staged = host(app).await;
        sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
            .bind(staged)
            .bind(stage)
            .execute(&app.db)
            .await
            .unwrap();
        items.invalidate(staged);
        assert_eq!(
            refusal(
                items
                    .create_comment(said(staged, None, "x"), &admin())
                    .await
            ),
            CommentRefused::LiveOnly
        );
    });
}

/// The site default, `skip comment approval` and the trust ladder decide a
/// new comment item's status as they decide a comment's.
#[test]
fn the_trust_rules_decide_a_new_comments_status() {
    run_test(async {
        DEFAULT_STATUS.hold().await;
        let app = shared_app().await;
        let key = "comment_default_status";
        let before = SiteConfig::get(&app.db, key).await.unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            match before {
                Some(value) => {
                    let _ = SiteConfig::set(&pool, key, value).await;
                }
                None => {
                    let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                        .bind(key)
                        .execute(&pool)
                        .await;
                }
            }
        });
        SiteConfig::set(&app.db, key, json!("pending"))
            .await
            .unwrap();
        let author = account(app).await;
        let h = host(app).await;
        let items = app.state.items();
        let status = async |user: &UserContext| {
            items
                .create_comment(said(h, None, "x"), user)
                .await
                .expect("post")
                .comment
        };
        let user = holder(author, &["access content", "post comments"]);
        let skipper = holder(
            author,
            &["access content", "post comments", "skip comment approval"],
        );
        let mut held = Vec::new();
        for _ in 0..3 {
            let comment = status(&user).await;
            assert_eq!(comment.status, 2, "held for review");
            held.push(comment.id);
        }
        assert_eq!(status(&skipper).await.status, 1, "may skip approval");
        assert_eq!(counts(app, h).await, (1, 4));
        for (approved, id) in held.iter().enumerate().take(2) {
            assert_eq!(status(&user).await.status, 2, "{approved} approved");
            set_status(app, *id, 1).await;
        }
        assert_eq!(status(&user).await.status, 1, "three are approved");
    });
}

// =============================================================================
// Taps and access: an app of its own with the recording plugin
// =============================================================================

const PLUGIN: &str = "test_comment_taps";

/// An app over the shared database whose only plugin is the recorder.
async fn recording_app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let dir = DIR
            .get_or_init(|| {
                let dir = tempfile::tempdir().unwrap();
                let source = common::project_root().join("plugins").join(PLUGIN);
                let target = dir.path().join(PLUGIN);
                std::fs::create_dir_all(&target).unwrap();
                for file in [format!("{PLUGIN}.info.toml"), format!("{PLUGIN}.wasm")] {
                    std::fs::copy(source.join(&file), target.join(&file)).unwrap_or_else(|e| {
                        panic!("copy {file}: {e} (build it: ./scripts/ci-build-plugins.sh)")
                    });
                }
                dir
            })
            .path()
            .to_path_buf();
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(common::boot_with_plugins_enabled(
                &[PLUGIN],
                move |config| {
                    config.plugins_dirs = vec![dir];
                },
            ))
        })
        .join()
        .expect("app init thread panicked")
    })
}

fn variable(name: &str) -> String {
    format!("plugin.{PLUGIN}.{name}")
}

fn forget_variable(app: &TestApp, name: String) {
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
            .bind(variable(&name))
            .execute(&pool)
            .await;
    });
}

/// What the plugin recorded under `name`, which is removed with the test.
async fn recorded(app: &TestApp, name: &str) -> Vec<Value> {
    match SiteConfig::get(&app.db, &variable(name)).await.unwrap() {
        Some(Value::String(raw)) => serde_json::from_str(&raw).unwrap(),
        Some(Value::Array(calls)) => calls,
        _ => Vec::new(),
    }
}

/// The keys of the JSON a comment of the `comment` table is sent as.
fn todays_keys() -> BTreeSet<String> {
    let old = Comment {
        id: Uuid::nil(),
        item_id: Uuid::nil(),
        parent_id: None,
        author_id: Uuid::nil(),
        subject: None,
        body: String::new(),
        body_format: String::new(),
        status: 1,
        created: 0,
        changed: 0,
        tombstone: false,
        depth: 0,
    };
    let keys: BTreeSet<String> = serde_json::to_value(old)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let expected = [
        "author_id",
        "body",
        "body_format",
        "changed",
        "created",
        "depth",
        "id",
        "item_id",
        "parent_id",
        "status",
        "subject",
        "tombstone",
    ];
    assert_eq!(keys, expected.map(str::to_string).into());
    keys
}

/// A plugin hears a comment item's writes through today's three taps, with
/// today's JSON, and through no item tap.
#[test]
fn a_plugin_gets_todays_taps_with_todays_json() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = recording_app().await;
        let items = app.state.items();
        let h = host(app).await;
        forget_variable(app, format!("i.{}", h.simple()));
        let parent = post(app, h, None, "parent").await.comment;
        let reply = items
            .create_comment(
                NewComment {
                    subject: Some("Re".to_string()),
                    ..said(h, Some(parent.id), "reply")
                },
                &admin(),
            )
            .await
            .unwrap()
            .comment;
        for id in [parent.id, reply.id] {
            forget_variable(app, format!("c.{}", id.simple()));
            forget_variable(app, format!("i.{}", id.simple()));
        }
        items
            .update_comment(
                reply.id,
                CommentChange {
                    body: Some("edited".to_string()),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();
        items.delete_comment(parent.id, &admin()).await.unwrap();

        let calls = recorded(app, &format!("c.{}", reply.id.simple())).await;
        let taps: Vec<&str> = calls.iter().map(|c| c["tap"].as_str().unwrap()).collect();
        // The delete names the comment deleted, not the replies it takes.
        assert_eq!(taps, ["insert", "update"], "{calls:?}");
        let parent_calls = recorded(app, &format!("c.{}", parent.id.simple())).await;
        let taps: Vec<&str> = parent_calls
            .iter()
            .map(|c| c["tap"].as_str().unwrap())
            .collect();
        assert_eq!(taps, ["insert", "delete"], "{parent_calls:?}");
        for call in calls.iter().chain(&parent_calls) {
            let keys: BTreeSet<String> = call["payload"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            assert_eq!(keys, todays_keys(), "{call}");
        }
        assert_eq!(
            calls[0]["payload"],
            json!({
                "id": reply.id, "item_id": h, "parent_id": parent.id, "author_id": Uuid::nil(),
                "subject": "Re", "body": "reply", "body_format": "filtered_html", "status": 1,
                "created": reply.created, "changed": reply.changed, "tombstone": false, "depth": 1
            })
        );
        assert_eq!(calls[1]["payload"]["body"], "edited");
        assert_eq!(parent_calls[0]["payload"]["parent_id"], Value::Null);
        assert_eq!(parent_calls[0]["payload"]["subject"], Value::Null);

        for id in [parent.id, reply.id] {
            assert!(
                recorded(app, &format!("i.{}", id.simple()))
                    .await
                    .is_empty(),
                "a comment item calls no item tap"
            );
        }
        assert_eq!(
            recorded(app, &format!("i.{}", h.simple())).await.len(),
            1,
            "its host does, so the fixture hears them"
        );

        // A plugin is asked about a comment item exactly what the comment
        // service asks it about a comment.
        app.state.init_comments_service();
        let asker = holder(Uuid::now_v7(), &["access content"]);
        let still = post(app, h, None, "asked about").await;
        forget_variable(app, format!("c.{}", still.comment.id.simple()));
        let asked = format!("a.{}", still.comment.id.simple());
        forget_variable(app, asked.clone());
        SiteConfig::set(&app.db, &variable(&asked), json!([]))
            .await
            .unwrap();
        let item = app
            .state
            .items()
            .load(still.comment.id)
            .await
            .unwrap()
            .unwrap();
        for operation in ["edit", "delete"] {
            let _ = app
                .state
                .items()
                .check_access(&item, operation, &asker)
                .await;
            let _ = app
                .state
                .comments()
                .check_access(&still.comment, operation, &asker)
                .await;
        }
        let asked = recorded(app, &asked).await;
        assert_eq!(asked.len(), 4, "{asked:?}");
        assert_eq!(asked[0], asked[1]);
        assert_eq!(asked[2], asked[3]);
        assert_eq!(asked[0]["operation"], "edit");
        assert_eq!(asked[0]["item_id"], json!(h));
    });
}

/// Every case of today's rule, asked of a comment item: each viewer, each
/// operation, each status and each plugin answer. Editing and deleting are
/// compared with `CommentService::check_access` itself; viewing with what the
/// comment routes ask (the host first, then the status).
#[test]
fn the_access_rule_is_todays() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = recording_app().await;
        // The service the comment routes ask, which the comments plugin starts.
        app.state.init_comments_service();
        let items = app.state.items();
        let author = account(app).await;
        let item_type = host_type(app, "open").await;
        let other = Uuid::now_v7();

        let all_permissions = [
            "access content",
            "edit own comments",
            "delete own comments",
            "administer comments",
            "edit any comment",
            "delete any comment",
            "edit any content",
            "delete any content",
            "view any content",
        ];
        let read_token = TokenGrant::new(&[Scope::ContentRead]);
        let mut viewers = vec![
            ("the administrator".to_string(), admin()),
            ("anonymous, nothing".to_string(), UserContext::anonymous()),
        ];
        for held in std::iter::once(None).chain(all_permissions.iter().map(Some)) {
            let mut permissions: Vec<&str> = vec!["access content"];
            permissions.extend(held.copied());
            for (who, id) in [("the author", author), ("another", other)] {
                viewers.push((format!("{who}, {held:?}"), holder(id, &permissions)));
            }
            let mut visitor = UserContext::anonymous();
            visitor.permissions = permissions.iter().map(|p| p.to_string()).collect();
            viewers.push((format!("anonymous, {held:?}"), visitor));
            // A credential narrower than its owner: a plugin's Grant opens
            // nothing for it.
            let limited = effective_rights(holder(author, &permissions), Some(&read_token));
            viewers.push((format!("a scoped token, {held:?}"), limited));
        }
        viewers.push(("the author, no grant".to_string(), holder(author, &[])));

        // Each comment is asked about in a task of its own.
        let viewers = std::sync::Arc::new(viewers);
        let mut asked = tokio::task::JoinSet::new();
        for vote in [None, Some("Grant"), Some("GrantUnpublished"), Some("Deny")] {
            for host_status in [1, 0] {
                let h = host_of(app, &item_type, host_status).await;
                forget_variable(app, format!("i.{}", h.simple()));
                forget_variable(app, format!("v.{}", h.simple()));
                if let Some(vote) = vote {
                    SiteConfig::set(
                        &app.db,
                        &variable(&format!("v.{}", h.simple())),
                        json!(vote),
                    )
                    .await
                    .unwrap();
                }
                let host_item = items.load(h).await.unwrap().unwrap();
                for (author_id, status) in [(author, 1), (author, 2), (Uuid::nil(), 3)] {
                    let id = post(app, h, None, "asked about").await.comment.id;
                    forget_variable(app, format!("c.{}", id.simple()));
                    sqlx::query("UPDATE item SET author_id = $2, status = $3 WHERE id = $1")
                        .bind(id)
                        .bind(author_id)
                        .bind(status as i16)
                        .execute(&app.db)
                        .await
                        .unwrap();
                    items.invalidate(id);
                    let item = items.load(id).await.unwrap().unwrap();
                    let old = items.comment(id).await.unwrap().unwrap().comment;
                    assert_eq!((old.author_id, old.status), (author_id, status as i16));
                    let (viewers, host_item) = (viewers.clone(), host_item.clone());
                    asked.spawn(async move {
                    let mut compared = 0;
                    for (who, viewer) in viewers.iter() {
                        let case = format!(
                            "{who} on a comment of status {status}, host {host_status}, {vote:?}"
                        );
                        for operation in ["edit", "delete", "nonsense"] {
                            assert_eq!(
                                items.check_access(&item, operation, viewer).await.unwrap(),
                                app.state
                                    .comments()
                                    .check_access(&old, operation, viewer)
                                    .await
                                    .unwrap(),
                                "{operation}: {case}"
                            );
                            compared += 1;
                        }
                        // `routes::comment::viewable_comment`.
                        let routes = items
                            .check_access(&host_item, "view", viewer)
                            .await
                            .unwrap()
                            && (status == 1
                                || viewer.is_author(author_id)
                                || viewer.can("administer comments"));
                        assert_eq!(
                            items.check_access(&item, "view", viewer).await.unwrap(),
                            routes,
                            "view: {case}"
                        );
                        compared += 1;
                    }
                    compared
                    });
                }
            }
        }
        let mut compared = 0;
        while let Some(answers) = asked.join_next().await {
            compared += answers.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
        }
        assert!(compared > 3000, "{compared} answers compared");
    });
}

/// A read of a thread whose host the viewer may not see is empty, and so is
/// one whose comments are hidden.
#[test]
fn a_thread_is_read_only_where_its_host_is() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let item_type = host_type(app, "open").await;
        let h = host_of(app, &item_type, 0).await;
        post(app, h, None, "unseen").await;
        let reader = holder(Uuid::now_v7(), &["access content"]);
        let order = ThreadOrder::OldestFirst;
        assert!(bodies_as(app, h, order, 50, &reader).await.is_empty());
        assert_eq!(bodies(app, h, order, 50).await, ["unseen"]);
        sqlx::query("UPDATE item SET comment_mode = 'hidden' WHERE id = $1")
            .bind(h)
            .execute(&app.db)
            .await
            .unwrap();
        app.state.items().invalidate(h);
        assert!(bodies(app, h, order, 50).await.is_empty());
    });
}

// =============================================================================
// Listings
// =============================================================================

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(uri).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// No comment item, whatever its status, is in a listing, a feed, the search,
/// the sitemap or an API list, for a visitor or for the administrator; and
/// the `comment` type is offered nowhere a content type is.
#[test]
fn a_comment_item_is_in_no_listing() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        let marker = format!("zq{}", suffix());
        let mut ids = Vec::new();
        for status in [0, 1, 2, 3] {
            let comment = app
                .state
                .items()
                .create_comment(
                    NewComment {
                        subject: Some(format!("{marker} subject{status}")),
                        ..said(h, None, &format!("{marker} body{status}"))
                    },
                    &admin(),
                )
                .await
                .unwrap()
                .comment
                .id;
            set_status(app, comment, status).await;
            ids.push(comment.to_string());
        }
        let (_, cookies) = common::owned_login(app, "bg11p8", true).await;
        let (_, sitemap) = get(app, "", "/sitemap.xml").await;
        let mut pages = vec![
            "/".to_string(),
            "/rss.xml".to_string(),
            "/sitemap.xml".to_string(),
            format!("/search?q={marker}"),
            format!("/api/v1/search?q={marker}"),
            "/api/v1/items?per_page=100".to_string(),
            "/api/v1/items?per_page=100&status=2".to_string(),
            "/api/v1/items?per_page=100&status=3".to_string(),
            "/api/v1/items?type=comment&per_page=100".to_string(),
            "/api/v1/items/comment".to_string(),
            format!("/admin/content?q={marker}"),
            "/admin/content?type=comment".to_string(),
            "/admin/content".to_string(),
        ];
        pages.extend(common::sitemap_chunk_paths(&sitemap));
        for viewer in ["", cookies.as_str()] {
            for uri in &pages {
                let (_, body) = get(app, viewer, uri).await;
                for id in &ids {
                    assert!(!body.contains(id.as_str()), "{uri} names a comment item");
                }
                for status in [0, 1, 2, 3] {
                    for part in ["subject", "body"] {
                        assert!(
                            !body.contains(&format!("{marker} {part}{status}")),
                            "{uri} shows a comment item: {body}"
                        );
                    }
                }
            }
        }
        // The type is not one an editor creates, lists or grants on.
        for uri in ["/admin/content/add", "/admin/structure/types"] {
            let (status, body) = get(app, &cookies, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert!(!body.contains("/content/add/comment\""), "{uri}");
            assert!(!body.contains("/admin/structure/types/comment/"), "{uri}");
        }
        let types: Vec<String> = app
            .state
            .content_types()
            .list_all()
            .await
            .into_iter()
            .map(|t| t.machine_name)
            .collect();
        assert!(!types.contains(&"comment".to_string()), "{types:?}");
        let granted: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT permission FROM role_permissions WHERE permission LIKE '%comment content'",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert!(granted.is_empty(), "no role is granted {granted:?}");
    });
}

/// The stored values of a status a kind may not have are refused by the
/// database, whatever writes them.
#[test]
fn only_a_comment_holds_the_statuses_two_and_three() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let h = host(app).await;
        for status in [2_i16, 3] {
            let e = sqlx::query("UPDATE item SET status = $2 WHERE id = $1")
                .bind(h)
                .bind(status)
                .execute(&app.db)
                .await
                .expect_err("content has no such status");
            assert!(e.to_string().contains("item_status_of_kind"), "{e}");
        }
        let comment = post(app, h, None, "x").await.comment.id;
        let e = sqlx::query("UPDATE item SET status = 4 WHERE id = $1")
            .bind(comment)
            .execute(&app.db)
            .await
            .expect_err("nor a comment this one");
        assert!(e.to_string().contains("item_status_of_kind"), "{e}");
    });
}

// =============================================================================
// Plans
// =============================================================================

/// Every node of an `EXPLAIN (FORMAT JSON)` plan.
fn nodes(plan: &Value) -> Vec<Value> {
    let mut all = vec![plan[0]["Plan"].clone()];
    let mut i = 0;
    while i < all.len() {
        if let Some(children) = all[i]["Plans"].as_array().cloned() {
            all.extend(children);
        }
        i += 1;
    }
    all
}

/// The rows a scan node read over all its loops, those it dropped included.
fn rows_read(node: &Value) -> f64 {
    let of = |key: &str| node[key].as_f64().unwrap_or(0.0);
    (of("Actual Rows") + of("Rows Removed by Filter") + of("Rows Removed by Index Recheck"))
        * of("Actual Loops")
}

/// `EXPLAIN (ANALYZE)` of one page's statement, bound as `read_thread` binds it.
async fn explain(
    pool: &sqlx::PgPool,
    host: Uuid,
    order: ThreadOrder,
    after: Option<&ThreadCursor>,
    limit: i64,
) -> Value {
    let statement = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {}",
        comment_kind::thread_sql(order)
    );
    let query = sqlx::query_scalar(sqlx::AssertSqlSafe(statement)).bind(host);
    match comment_kind::start_of(order, after) {
        ThreadCursor::Key(key) => query.bind(key),
        ThreadCursor::Root { root, last } => query.bind(root).bind(last),
        ThreadCursor::Date { created, id } => query.bind(created).bind(id),
    }
    .bind(limit)
    .fetch_one(pool)
    .await
    .expect("explain the read")
}

/// The three reads on a comment with 100,000 replies: each uses its partial
/// index, sorts nothing and reads one page of comment rows, a newest first
/// page one root key more per root it starts; and the next page resumes
/// inside the comment the first stopped in.
#[test]
fn a_page_of_a_hundred_thousand_replies_reads_one_page() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p8_plans").await;
        let pool = db.pool();
        for sql in [
            "ALTER TABLE item DISABLE TRIGGER USER",
            "ALTER TABLE item SET (autovacuum_enabled = false)",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
        let tenant: Uuid = sqlx::query_scalar("SELECT id FROM tenant ORDER BY created LIMIT 1")
            .fetch_one(pool)
            .await
            .unwrap();
        let (busy, quiet) = (Uuid::now_v7(), Uuid::now_v7());
        // Two hosts, so an index led by anything but the host reads too much.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, tenant_id, kind) \
             SELECT id, 'page', 'host', $2, 1, 1, 1, 0, 0, '{}', 'en', $3, 0 \
             FROM unnest($1::uuid[]) id",
        )
        .bind(vec![busy, quiet])
        .bind(Uuid::nil())
        .bind(tenant)
        .execute(pool)
        .await
        .expect("seed the hosts");
        // Three roots; the newest has the replies.
        let mut keys: Vec<String> = (1..=3).map(comment_kind::segment).collect();
        let replied = keys[2].clone();
        keys.extend((1..=100_000).map(|n| format!("{replied}.{}", comment_kind::segment(n))));
        let quiet_keys: Vec<String> = (1..=20_000).map(comment_kind::segment).collect();
        for (host, keys) in [(busy, &keys), (quiet, &quiet_keys)] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, \
                                   promote, sticky, fields, language, tenant_id, host_id, \
                                   thread, kind) \
                 SELECT md5($1::text || k)::uuid, 'comment', '', $3, 1, n, n, 0, 0, \
                        '{\"body\": {\"value\": \"seed\", \"format\": \"filtered_html\"}}', \
                        'en', $4, $1, k, 1 \
                 FROM unnest($2::text[]) WITH ORDINALITY AS t(k, n)",
            )
            .bind(host)
            .bind(keys)
            .bind(Uuid::nil())
            .bind(tenant)
            .execute(pool)
            .await
            .expect("seed the thread");
        }
        sqlx::query("ANALYZE item").execute(pool).await.unwrap();

        const PAGE: usize = 50;
        let deep = format!("{replied}.{}", comment_kind::segment(90_000));
        let newest = ThreadOrder::NewestFirst;
        for (what, order, cursor, index, extra) in [
            (
                "oldest first",
                ThreadOrder::OldestFirst,
                Some(ThreadCursor::Key(deep.clone())),
                "idx_item_comment_thread",
                0.0,
            ),
            ("newest first", newest, None, "idx_item_comment_thread", 1.0),
            (
                "newest first, inside a root",
                newest,
                Some(ThreadCursor::Root {
                    root: replied.clone(),
                    last: deep.clone(),
                }),
                "idx_item_comment_thread",
                0.0,
            ),
            (
                "flat",
                ThreadOrder::Flat { newest_first: true },
                Some(ThreadCursor::Date {
                    created: 90_000,
                    id: Uuid::max(),
                }),
                "idx_item_comment_flat",
                0.0,
            ),
        ] {
            let plan = explain(pool, busy, order, cursor.as_ref(), PAGE as i64).await;
            let all = nodes(&plan);
            println!("{what}: {plan:#}");
            assert!(
                !all.iter()
                    .any(|n| n["Node Type"] == "Seq Scan" || n["Node Type"] == "Bitmap Heap Scan"),
                "{what}: {plan:#}"
            );
            assert!(
                all.iter()
                    .filter(|n| n["Node Type"] == "Sort")
                    .all(|n| n["Actual Rows"].as_f64().unwrap() <= PAGE as f64),
                "{what} sorts no more than the page: {plan:#}"
            );
            let scans: Vec<&Value> = all
                .iter()
                .filter(|n| n["Relation Name"] == "item")
                .collect();
            assert!(
                scans.iter().any(|n| n["Index Name"] == index),
                "{what} reads {index}: {plan:#}"
            );
            let read: f64 = scans.iter().map(|n| rows_read(n)).sum();
            assert!(
                read <= PAGE as f64 + extra,
                "{what} read {read} rows: {plan:#}"
            );
        }
        // The walk to the next root uses the roots' own index.
        let end = ThreadCursor::Root {
            root: replied.clone(),
            last: format!("{replied}/"),
        };
        let plan = explain(pool, busy, newest, Some(&end), PAGE as i64).await;
        println!("newest first, the next roots: {plan:#}");
        assert!(
            nodes(&plan)
                .iter()
                .any(|n| n["Index Name"] == "idx_item_comment_roots"),
            "{plan:#}"
        );

        // The pages themselves: the root, then its replies, and on.
        let first = comment_kind::read_thread(pool, busy, newest, None, PAGE)
            .await
            .unwrap();
        assert_eq!(first.comments.len(), PAGE);
        assert_eq!(first.comments[0].thread, replied);
        assert_eq!(
            first.comments[49].thread,
            format!("{replied}.{}", comment_kind::segment(49))
        );
        let second = comment_kind::read_thread(pool, busy, newest, first.next.as_ref(), PAGE)
            .await
            .unwrap();
        assert_eq!(
            second.comments[0].thread,
            format!("{replied}.{}", comment_kind::segment(50))
        );
        assert_eq!(second.comments.len(), PAGE);
    });
}

// =============================================================================
// The lock
// =============================================================================

/// The waits and holds the kernel reported on `trovato::comment_lock`, in
/// microseconds.
#[derive(Clone, Default)]
struct LockTimes(std::sync::Arc<std::sync::Mutex<Vec<(u64, u64)>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LockTimes {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        #[derive(Default)]
        struct Read(u64, u64);
        impl tracing::field::Visit for Read {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                match field.name() {
                    "wait_us" => self.0 = value,
                    "hold_us" => self.1 = value,
                    _ => {}
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        if event.metadata().target() == "trovato::comment_lock" {
            let mut read = Read::default();
            event.record(&mut read);
            self.0.lock().unwrap().push((read.0, read.1));
        }
    }
}

/// Twenty concurrent comments on one host, five times: how long each waited
/// for and held the host's `comments` row. The figures are printed, for the
/// design document; what is asserted is what must always hold.
#[test]
fn the_lock_cost_of_twenty_concurrent_comments() {
    run_test(async {
        use tracing::instrument::WithSubscriber;
        use tracing_subscriber::layer::SubscriberExt;

        DEFAULT_STATUS.hold_shared().await;
        common::scoped_subscribers_see_every_callsite();
        let app = shared_app().await;
        let h = host(app).await;
        let times = LockTimes::default();
        for _ in 0..5 {
            let mut writes = tokio::task::JoinSet::new();
            for _ in 0..20 {
                let state = app.state.clone();
                let subscriber = tracing_subscriber::registry().with(times.clone());
                writes.spawn(
                    async move {
                        state
                            .items()
                            .create_comment(said(h, None, "timed"), &admin())
                            .await
                    }
                    .with_subscriber(subscriber),
                );
            }
            while let Some(write) = writes.join_next().await {
                write.unwrap().expect("post");
            }
        }
        assert_eq!(counts(app, h).await, (100, 100));
        let times = times.0.lock().unwrap().clone();
        assert_eq!(times.len(), 100, "each comment reports its lock");
        let figures = |mut all: Vec<u64>| {
            all.sort_unstable();
            format!(
                "median {} us, 95th {} us, greatest {} us",
                all[50], all[94], all[99]
            )
        };
        println!("wait: {}", figures(times.iter().map(|t| t.0).collect()));
        println!("hold: {}", figures(times.iter().map(|t| t.1).collect()));
    });
}

// =============================================================================
// The other writers
// =============================================================================

/// Config import cannot name a comment's host, so it writes no comment: not a
/// new one, and not over a stored one.
#[test]
fn a_config_item_is_no_comment() {
    use trovato_kernel::config_storage::{ConfigEntity, ConfigItem, ConfigStorage};
    run_test(async {
        let app = shared_app().await;
        DEFAULT_STATUS.hold_shared().await;
        let h = host(app).await;
        let stored = post(app, h, None, "stored").await;
        let host_type = app.state.items().load(h).await.unwrap().unwrap().item_type;
        let storage = trovato_kernel::config_storage::DirectConfigStorage::new(app.db.clone());
        for (id, item_type) in [
            (Uuid::now_v7(), "comment"),
            (stored.comment.id, "comment"),
            (stored.comment.id, host_type.as_str()),
        ] {
            let item = ConfigItem {
                id,
                item_type: item_type.to_string(),
                title: "imported".to_string(),
                language: "en".to_string(),
                status: 1,
                fields: json!({}),
                promote: false,
                sticky: false,
                created: 0,
                changed: 0,
                comment_mode: None,
            };
            assert!(
                storage.save(&ConfigEntity::Item(item)).await.is_err(),
                "{item_type} over {id}"
            );
        }
        let kept = app.state.items().comment(stored.comment.id).await.unwrap();
        assert_eq!(kept.expect("kept").comment.body, "stored");
        assert_eq!(counts(app, h).await, (1, 1));
        let exported = storage.list("item", None).await.expect("list the items");
        let id = stored.comment.id;
        assert!(
            !exported
                .iter()
                .any(|e| matches!(e, ConfigEntity::Item(i) if i.id == id)),
            "an export has the comment"
        );
    });
}

/// Deleting the host takes its comments and their counts, and erasing an
/// account takes its comment items and counts their hosts again.
#[test]
fn the_counts_follow_a_deleted_host_and_an_erased_account() {
    run_test(async {
        let app = shared_app().await;
        // No account is deleted from a site with no active administrator.
        common::owned_login(app, "bg11p8adm", true).await;
        DEFAULT_STATUS.hold_shared().await;
        let poster = account(app).await;
        let h = host(app).await;
        let items = app.state.items();
        let mine = items
            .create_comment(
                said(h, None, "mine"),
                &holder(poster, &["access content", "post comments"]),
            )
            .await
            .expect("post");
        post(app, h, Some(mine.comment.id), "an answer").await;
        post(app, h, None, "another").await;
        assert_eq!(counts(app, h).await, (3, 3));

        assert!(
            Box::pin(trovato_kernel::models::User::delete(&app.db, poster))
                .await
                .expect("erase the account")
        );
        assert!(items.comment(mine.comment.id).await.unwrap().is_none());
        // The answer is still stored, under a comment that is gone: unseen.
        assert_eq!(counts(app, h).await, (1, 2));
        assert_eq!(
            bodies(app, h, ThreadOrder::OldestFirst, 10).await,
            ["another"]
        );

        assert!(items.delete(h, &admin()).await.expect("delete the host"));
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE host_id = $1) \
             + (SELECT count(*) FROM item_aggregate WHERE name = 'comments' AND key = $1::text)",
        )
        .bind(h)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(left, 0, "the comments and their counts go with the host");
    });
}

/// A recount whose row is deleted under it, as the deletion of the item does,
/// counts all the same: finding the row and locking it is one step.
#[test]
fn a_recount_survives_the_deletion_of_its_row() {
    run_test(async {
        let app = shared_app().await;
        DEFAULT_STATUS.hold_shared().await;
        let h = host(app).await;
        post(app, h, None, "counted").await;
        // Another transaction holds the row until the recount waits for it, and
        // then deletes it.
        let mut other = app.db.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM item_aggregate \
             WHERE name = 'comments' AND key = $1 AND scope = 'public' FOR UPDATE",
        )
        .bind(h.to_string())
        .fetch_one(&mut *other)
        .await
        .unwrap();
        let db = app.db.clone();
        let recount = tokio::spawn(async move {
            aggregate::rebuild_key_with(&db, aggregate::COMMENTS, &h.to_string(), |_| async {})
                .await
        });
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
            assert!(!recount.is_finished(), "the recount waits for the row");
            tokio::task::yield_now().await;
        }
        sqlx::query(
            "DELETE FROM item_aggregate \
             WHERE name = 'comments' AND key = $1 AND scope = 'public'",
        )
        .bind(h.to_string())
        .execute(&mut *other)
        .await
        .unwrap();
        other.commit().await.unwrap();
        recount.await.unwrap().expect("the recount");
        assert_eq!(counts(app, h).await, (1, 1));
    });
}

/// `trovato aggregates rebuild comments` puts back every wrong count and
/// removes one of an item that is gone.
#[test]
fn a_rebuild_counts_every_host_again() {
    run_test(async {
        let app = shared_app().await;
        DEFAULT_STATUS.hold_shared().await;
        let (counted, forgotten, empty) = (host(app).await, host(app).await, host(app).await);
        let gone = Uuid::now_v7();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_aggregate WHERE name = 'comments' AND key = $1")
                .bind(gone.to_string())
                .execute(&db)
                .await
                .expect("remove the orphan");
        });
        for h in [counted, forgotten] {
            let root = post(app, h, None, "root").await;
            let hidden = post(app, h, Some(root.comment.id), "hidden").await;
            set_status(app, hidden.comment.id, 0).await;
        }
        for sql in [
            "UPDATE item_aggregate SET value = 40 WHERE name = 'comments' AND key = $1::text",
            "DELETE FROM item_aggregate WHERE name = 'comments' AND key = $2::text",
            "INSERT INTO item_aggregate (name, key, scope, value) \
             VALUES ('comments', $3::text, 'all', 7), ('comments', $4::text, 'all', 7)",
        ] {
            // Every statement is given the four hosts, whichever it names.
            let sql = format!("WITH h AS (SELECT $1::uuid, $2::uuid, $3::uuid, $4::uuid) {sql}");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(counted)
                .bind(forgotten)
                .bind(empty)
                .bind(gone)
                .execute(&app.db)
                .await
                .expect("break the counts");
        }
        aggregate::rebuild(&app.db, Some(aggregate::COMMENTS), None)
            .await
            .expect("rebuild");
        assert_eq!(counts(app, counted).await, (1, 2));
        assert_eq!(counts(app, forgotten).await, (1, 2));
        assert_eq!(counts(app, empty).await, (0, 0));
        let orphans: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_aggregate WHERE name = 'comments' AND key = $1",
        )
        .bind(gone.to_string())
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(orphans, 0);
    });
}

// =============================================================================
// Found in review
// =============================================================================

/// A stage of the test's own, removed with what is on it when the test ends.
async fn stage_of_its_own(app: &TestApp) -> Uuid {
    let stage = common::create_test_stage(app, "bg11p8").await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(stage).execute(&pool).await;
        }
    });
    stage
}

fn no_change() -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

/// An erasure, the moderation of the same account's comments, that account's
/// own last comment and other people's answers all take the locks in one order:
/// none is a deadlock, and the counts are exact after.
#[test]
fn an_erasure_racing_moderation_never_deadlocks() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        // No account is deleted from a site with no active administrator, and the
        // one another test made goes when that test ends.
        common::owned_login(app, "bg11p8adm", true).await;
        let h = host(app).await;
        for round in 0..15u64 {
            let poster = account(app).await;
            let user = holder(poster, &["access content", "post comments"]);
            let mut mine = Vec::new();
            for _ in 0..4 {
                let made = app
                    .state
                    .items()
                    .create_comment(said(h, None, "mine"), &user)
                    .await
                    .expect("post");
                mine.push(made.comment.id);
            }
            let mut writes = tokio::task::JoinSet::new();
            let db = app.db.clone();
            writes.spawn(async move {
                Box::pin(trovato_kernel::models::User::delete(&db, poster))
                    .await
                    .map(|_| ())
            });
            for (n, id) in mine.into_iter().enumerate() {
                let (state, user) = (app.state.clone(), user.clone());
                writes.spawn(async move {
                    // Spread over the erasure, whatever its speed.
                    tokio::time::sleep(std::time::Duration::from_millis(round)).await;
                    let spam = CommentChange {
                        status: Some(3),
                        ..Default::default()
                    };
                    let items = state.items();
                    match n {
                        0 | 1 => items.update_comment(id, spam, &admin()).await.map(|_| ()),
                        2 => items
                            .create_comment(said(h, Some(id), "answer"), &admin())
                            .await
                            .map(|_| ()),
                        _ => items
                            .create_comment(said(h, None, "last"), &user)
                            .await
                            .map(|_| ()),
                    }
                });
            }
            while let Some(write) = writes.join_next().await {
                // What was written to may be gone; nothing else is an error.
                if let Err(e) = write.unwrap() {
                    let refused = e.downcast_ref::<CommentRefused>();
                    assert!(
                        matches!(
                            refused,
                            Some(CommentRefused::ParentNotFound | CommentRefused::Denied)
                        ),
                        "round {round}: {e:#}"
                    );
                }
            }
        }
        let kept = counts(app, h).await;
        aggregate::rebuild_key_with(&app.db, aggregate::COMMENTS, &h.to_string(), |_| async {})
            .await
            .unwrap();
        assert_eq!(counts(app, h).await, kept, "the counts were exact");
    });
}

/// A host moved off Live keeps its comments, which can still be moderated and
/// deleted, and a delete that waits for the queue still finishes.
#[test]
fn a_host_moved_off_live_keeps_its_comments_in_hand() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let items = app.state.items();
        let stage = stage_of_its_own(app).await;
        let h = host(app).await;
        let first = post(app, h, None, "first").await.comment.id;
        let second = post(app, h, None, "second").await.comment.id;
        let root = post(app, h, None, "root").await;
        seed_replies(&app.db, h, &root, comment_kind::DELETE_AT_ONCE as u64 + 5).await;
        aggregate::rebuild_key_with(&app.db, aggregate::COMMENTS, &h.to_string(), |_| async {})
            .await
            .unwrap();
        assert!(
            items
                .delete_comment(root.comment.id, &admin())
                .await
                .unwrap()
        );
        let moved = UpdateItem {
            stage_id: Some(stage),
            ..no_change()
        };
        let moved = items.update(h, moved, &admin()).await.unwrap().unwrap();
        assert_eq!(moved.stage_id, stage);

        set_status(app, first, 3).await;
        assert!(items.delete_comment(second, &admin()).await.unwrap());
        for _ in 0..200 {
            app.state.cron().drain_comment_deletes().await.unwrap();
            if counts(app, h).await == (0, 1) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE host_id = $1")
            .bind(h)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!((left, counts(app, h).await), (1, (0, 1)));
    });
}

/// A reply whose comment is gone, waiting for the queue, is gone too: nobody
/// reads it by its id and nobody edits it.
#[test]
fn a_reply_under_a_deleted_comment_is_gone_with_it() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let items = app.state.items();
        let h = host(app).await;
        let root = post(app, h, None, "root").await.comment.id;
        let middle = post(app, h, Some(root), "middle").await.comment.id;
        let reply = post(app, h, Some(middle), "reply").await.comment.id;
        let reader = holder(Uuid::now_v7(), &["access content"]);
        let item = items.load(reply).await.unwrap().unwrap();
        assert!(items.check_access(&item, "view", &reader).await.unwrap());
        // As a delete over the limit leaves them.
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(root)
            .execute(&app.db)
            .await
            .unwrap();
        for id in [middle, reply] {
            let item = items.load(id).await.unwrap().unwrap();
            assert!(!items.check_access(&item, "view", &reader).await.unwrap());
            let edit = CommentChange {
                body: Some("edited".to_string()),
                ..Default::default()
            };
            assert!(
                items
                    .update_comment(id, edit, &admin())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(!items.delete_comment(id, &admin()).await.unwrap());
            assert_eq!(
                refusal(
                    items
                        .create_comment(said(h, Some(id), "late"), &admin())
                        .await
                ),
                CommentRefused::ParentNotFound
            );
        }
    });
}

/// A revision from before statuses 2 and 3 were a comment's alone, when the
/// API stored any number, is reverted to and published as what it was shown
/// as: unpublished.
#[test]
fn an_old_revision_with_a_comments_status_is_unpublished() {
    run_test(async {
        let app = shared_app().await;
        let items = app.state.items();
        let stage = stage_of_its_own(app).await;
        let h = host(app).await;
        let old = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, tenant_id) \
             SELECT $1, id, author_id, title, 2, fields, created, tenant_id FROM item WHERE id = $2",
        )
        .bind(old)
        .bind(h)
        .execute(&app.db)
        .await
        .unwrap();
        let reverted = items.revert_to_revision(h, old, &admin()).await.unwrap();
        assert_eq!(reverted.status, 0);

        let publish = UpdateItem {
            status: Some(1),
            ..no_change()
        };
        items.update(h, publish, &admin()).await.unwrap().unwrap();
        let staged = UpdateItem {
            title: Some("staged".to_string()),
            ..no_change()
        };
        items
            .update_in_stage(h, staged, stage, &admin())
            .await
            .unwrap()
            .unwrap();
        // A revision is never changed: the stage is given one like it.
        let old = sqlx::query(
            "WITH old AS (INSERT INTO item_revision (id, item_id, author_id, title, status, \
                              fields, created, tenant_id, stage_id) \
                 SELECT gen_random_uuid(), r.item_id, r.author_id, r.title, 3, r.fields, \
                        r.created, r.tenant_id, r.stage_id \
                 FROM item_revision r JOIN stage_item_revision p ON p.revision_id = r.id \
                 WHERE p.item_id = $1 AND p.stage_id = $2 RETURNING id) \
             UPDATE stage_item_revision p SET revision_id = old.id FROM old \
             WHERE p.item_id = $1 AND p.stage_id = $2",
        )
        .bind(h)
        .bind(stage)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(old.rows_affected(), 1);
        let published = app.stage().publish(stage).await.expect("publish");
        assert!(published.success, "{published:?}");
        items.invalidate(h);
        let live = items.load(h).await.unwrap().unwrap();
        assert_eq!((live.title.as_str(), live.status), ("staged", 0));
    });
}

/// What an item can do and a comment cannot: be translated, by its author or
/// by anyone, and be written by a visitor who is not signed in, whatever they
/// were granted.
#[test]
fn a_comment_is_not_translated_nor_posted_by_a_visitor() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let items = app.state.items();
        let h = host(app).await;
        let comment = post(app, h, None, "said").await.comment.id;
        let fields = json!({ "body": { "value": "detto", "format": "filtered_html" } });
        let refused = items
            .translate(comment, "it", "", &fields, &admin())
            .await
            .expect_err("refused");
        assert!(format!("{refused:#}").contains("access denied"));
        assert!(
            items
                .save_translation(comment, "it", "", &fields, &admin())
                .await
                .is_err()
        );

        let mut visitor = UserContext::anonymous();
        visitor.permissions = vec!["access content".to_string(), "post comments".to_string()];
        assert_eq!(
            refusal(items.create_comment(said(h, None, "x"), &visitor).await),
            CommentRefused::Denied
        );
    });
}

/// A generic write the comment kind refuses is the client's error, not the
/// server's; and the dashboard's "your content" lists no comment.
#[test]
fn the_generic_routes_refuse_a_comment_and_do_not_list_it() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let (name, cookies) = common::owned_login(app, "bg11p8", true).await;
        let me = common::user_id_of(app, &name).await;
        let h = host(app).await;
        let marker = format!("bg11p8mine{}", suffix());
        let mine = NewComment {
            subject: Some(marker.clone()),
            ..said(h, None, "mine")
        };
        let writer = UserContext::administrator(me, vec!["administer site".to_string()]);
        let comment = app
            .state
            .items()
            .create_comment(mine, &writer)
            .await
            .expect("post")
            .comment
            .id;
        let (status, page) = get(app, &cookies, "/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!page.contains(&marker), "the dashboard lists a comment");

        for (uri, body) in [
            (format!("/item/{comment}/edit"), json!({ "status": 7 })),
            ("/item/add/comment".to_string(), json!({ "title": "x" })),
        ] {
            let page = app
                .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), &cookies)
                .await;
            let fresh = common::extract_cookies(&page);
            let cookies = if fresh.is_empty() { &cookies } else { &fresh };
            let page = to_bytes(page.into_body(), 16 * 1024 * 1024).await.unwrap();
            let page = String::from_utf8_lossy(&page).into_owned();
            let token = page
                .split_once("name=\"csrf-token\" content=\"")
                .and_then(|(_, rest)| rest.split('"').next())
                .expect("a CSRF token");
            let request = Request::post(&uri)
                .header("content-type", "application/json")
                .header("X-CSRF-Token", token)
                .body(Body::from(body.to_string()))
                .unwrap();
            let answer = app.request_with_cookies(request, cookies).await;
            assert_eq!(answer.status(), StatusCode::CONFLICT, "{uri}");
        }
    });
}

// =============================================================================
// A verdict reached some time ago (BG11 part 9)
// =============================================================================

/// A status decided on one revision of a comment is stored while the comment
/// is still that revision, counts and all, and not once it was edited or
/// moderated: the save a classifier makes.
#[test]
fn a_status_expecting_a_revision_is_stored_over_that_revision_alone() {
    run_test(async {
        DEFAULT_STATUS.hold_shared().await;
        let app = shared_app().await;
        let items = app.state.items();
        let h = host(app).await;
        let hide = || UpdateItem {
            title: None,
            status: Some(3),
            promote: None,
            sticky: None,
            fields: None,
            log: None,
            stage_id: None,
            author_id: None,
            created: None,
        };
        let revision = |id: Uuid| async move {
            items
                .load(id)
                .await
                .unwrap()
                .unwrap()
                .current_revision_id
                .expect("a revision")
        };

        let edited = post(app, h, None, "as it was judged").await.comment.id;
        let judged = revision(edited).await;
        items
            .update_comment(
                edited,
                CommentChange {
                    body: Some("as it is now".to_string()),
                    ..Default::default()
                },
                &admin(),
            )
            .await
            .unwrap();
        let refused = items
            .update_expecting(edited, hide(), judged, &admin())
            .await
            .expect_err("edited since");
        assert!(
            refused.is::<trovato_kernel::models::item::RevisionChanged>(),
            "{refused:#}"
        );
        assert_eq!(counts(app, h).await, (1, 1), "nothing moved");

        let now = revision(edited).await;
        let saved = items
            .update_expecting(edited, hide(), now, &admin())
            .await
            .unwrap()
            .expect("the comment");
        assert_eq!(saved.status, 3);
        assert_eq!(counts(app, h).await, (0, 1));
    });
}
