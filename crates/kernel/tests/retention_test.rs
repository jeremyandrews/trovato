#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Retention enforced, the member default and the erasure ledger.
//!
//! The cron task is driven through `ItemService::enforce_retention` with a
//! controlled clock: the test names the Unix time "now" is, so no row has to
//! wait. Every row a test creates is removed by a cleanup registered where it
//! is created.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use trovato_kernel::models::CreateItem;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PASSWORD: &str = "test-password-123";
const DAY: i64 = 86_400;

/// `enforce_retention` deletes every expired row in the shared database, so two
/// tests that run it must not overlap: one would delete what the other is
/// about to assert on. Held in every process on the database.
static ENFORCE: common::SiteLock = common::SiteLock::new("retention");

/// A replay of the erasures deletes every account that is back, also one another
/// test just put back and is about to have replayed itself. `site_audit_test` takes
/// the same name.
static REPLAY: common::SiteLock = common::SiteLock::new("erasure_replay");

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

fn field_value(html: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"name="{name}" value=""#);
    let start = html.find(&pattern)? + pattern.len();
    let end = html[start..].find('"')?;
    Some(html[start..start + end].to_string())
}

/// A fresh account, removed with everything it owns when the test ends.
async fn account(app: &TestApp, label: &str) -> (Uuid, String) {
    let name = common::username(label);
    app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE author_id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM erased_account WHERE user_id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (id, name)
}

fn input(author: Uuid, title: &str) -> CreateItem {
    CreateItem {
        item_type: "conference".to_string(),
        title: title.to_string(),
        author_id: author,
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(
            serde_json::json!({ "field_start_date": "2026-05-01", "field_end_date": "2026-05-02" }),
        ),
        stage_id: None,
        language: Some("en".to_string()),
        log: None,
    }
}

/// An item created through the service, with `created` moved into the past so
/// the controlled clock does not have to move at all.
async fn item_created_at(
    app: &TestApp,
    author: Uuid,
    title: &str,
    retention: Option<i32>,
    created: i64,
) -> Uuid {
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create_retained(
            input(author, title),
            Some(created),
            None,
            retention,
            &common::system_context(&app.db).await,
        )
        .await
        .unwrap();
    let pool = app.db.clone();
    let id = item.id;
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    item.id
}

async fn exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
        == 1
}

#[test]
fn an_expired_item_is_deleted_with_its_alias_and_search_entry_and_others_stay() {
    run_test(async {
        ENFORCE.hold().await;
        let app = shared_app().await;
        let (author, _) = account(app, "retexpire").await;
        let now = chrono::Utc::now().timestamp();
        let needle = common::search_index::unique_word("retained");

        // Created ten days ago with a seven day window: expired.
        let expired = item_created_at(app, author, &needle, Some(7), now - 10 * DAY).await;
        // Created ten days ago with a thirty day window: not yet.
        let unexpired = item_created_at(app, author, "keeps", Some(30), now - 10 * DAY).await;
        // Created ten years ago with no window: never touched.
        let forever = item_created_at(app, author, "forever", None, now - 3650 * DAY).await;
        sqlx::query("INSERT INTO url_alias (id, source, alias, language, created, stage_id) VALUES ($1, $2, $3, 'en', $5, $4)")
            .bind(Uuid::now_v7())
            .bind(format!("/item/{expired}"))
            .bind(format!("/retention-{}", expired.simple()))
            .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
            .bind(now)
            .execute(&app.db)
            .await
            .unwrap();

        // A write on the row is what queues it for the index.
        sqlx::query("UPDATE item SET title = $2 WHERE id = $1")
            .bind(expired)
            .bind(&needle)
            .execute(&app.db)
            .await
            .unwrap();
        // A second page that stays, so deleting the first leaves an incremental update.
        let bystander = common::search_index::unique_word("bystander");
        sqlx::query("UPDATE item SET title = $2 WHERE id = $1")
            .bind(unexpired)
            .bind(&bystander)
            .execute(&app.db)
            .await
            .unwrap();
        let index = common::search_index::Index::new(&app.db, app.state.items()).await;
        index.track(expired);
        index.track(unexpired);
        index.take(&[expired, unexpired]).await;
        index.update().await;
        assert!(
            index
                .search("en", &needle)
                .contains(&format!("/retention-{}", expired.simple())),
            "the item is in the search index, under its alias, before it expires"
        );

        let done = app.state.items().enforce_retention(now).await.unwrap();
        assert!(done.items >= 1, "the expired item is counted: {done:?}");

        assert!(!exists(app, expired).await, "the expired item is deleted");
        assert!(exists(app, unexpired).await, "an unexpired item stays");
        assert!(exists(app, forever).await, "a NULL window is never deleted");
        let aliases: i64 = sqlx::query_scalar("SELECT count(*) FROM url_alias WHERE source = $1")
            .bind(format!("/item/{expired}"))
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(aliases, 0, "the alias goes with the item");
        index.take(&[expired, unexpired]).await;
        index.update().await;
        assert!(
            index.search("en", &bystander).len() == 1,
            "the unexpired page is still indexed"
        );
        assert!(
            index.search("en", &needle).is_empty(),
            "the search entry goes with the item"
        );

        // The same clock a day before the window ends deletes nothing more.
        let again = app.state.items().enforce_retention(now).await.unwrap();
        assert_eq!(again.items, 0);
        assert!(exists(app, unexpired).await);
    });
}

#[test]
fn a_revision_past_its_window_goes_but_the_current_revision_never_does() {
    run_test(async {
        ENFORCE.hold().await;
        let app = shared_app().await;
        let (author, _) = account(app, "retrev").await;
        let now = chrono::Utc::now().timestamp();
        // The item itself has no window, so only its revisions are in play.
        app.ensure_conference_type().await;
        let item = Uuid::now_v7();
        let current = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
             VALUES ($1, 'conference', 'revisioned', $2, 1, $3, $3, '{}'::jsonb, 'en')",
        )
        .bind(item)
        .bind(author)
        .bind(now - 100 * DAY)
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item)
                .execute(&pool)
                .await;
        });
        // The current revision is itself past its window.
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, retention_days) \
             VALUES ($1, $2, $3, 'current', 1, '{}'::jsonb, $4, 'seed', 1)",
        )
        .bind(current)
        .bind(item)
        .bind(author)
        .bind(now - 50 * DAY)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
            .bind(current)
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();
        let old = Uuid::now_v7();
        let fresh = Uuid::now_v7();
        let no_window = Uuid::now_v7();
        for (id, days, created) in [
            (old, Some(5), now - 20 * DAY),
            (fresh, Some(30), now - 20 * DAY),
            (no_window, None, now - 3000 * DAY),
        ] {
            sqlx::query(
                "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, retention_days) \
                 VALUES ($1, $2, $3, 'older', 1, '{}'::jsonb, $4, 'seed', $5)",
            )
            .bind(id)
            .bind(item)
            .bind(author)
            .bind(created)
            .bind(days)
            .execute(&app.db)
            .await
            .unwrap();
        }

        let done = app.state.items().enforce_retention(now).await.unwrap();
        assert!(done.revisions >= 1, "{done:?}");

        let alive = |id: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_revision WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                    == 1
            }
        };
        assert!(!alive(old).await, "a revision past its window is deleted");
        assert!(alive(fresh).await, "a revision inside its window stays");
        assert!(alive(no_window).await, "a revision with no window stays");
        assert!(
            alive(current).await,
            "the current revision is never deleted, whatever its window"
        );
        assert!(exists(app, item).await, "the item stays");
    });
}

#[test]
fn a_new_revision_copies_the_items_window() {
    run_test(async {
        let app = shared_app().await;
        let (author, _) = account(app, "retcopy").await;
        let now = chrono::Utc::now().timestamp();
        let item = item_created_at(app, author, "copies", Some(40), now).await;
        let admin = common::system_context(&app.db).await;
        app.state
            .items()
            .update(
                item,
                trovato_kernel::models::UpdateItem {
                    title: Some("copies again".to_string()),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin,
            )
            .await
            .unwrap();
        app.state
            .items()
            .set_retention(item, Some(12), &admin)
            .await
            .unwrap();
        app.state
            .items()
            .update(
                item,
                trovato_kernel::models::UpdateItem {
                    title: Some("copies a third time".to_string()),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin,
            )
            .await
            .unwrap();
        let windows: Vec<Option<i32>> = sqlx::query_scalar(
            "SELECT retention_days FROM item_revision WHERE item_id = $1 ORDER BY id",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(windows, vec![Some(40), Some(40), Some(12)]);
    });
}

#[test]
fn retention_needs_its_permission_and_a_sane_number() {
    run_test(async {
        let app = shared_app().await;
        let (author, _) = account(app, "retperm").await;
        let editor = UserContext::authenticated(
            author,
            vec!["create content".to_string(), "edit own content".to_string()],
        );
        let holder = UserContext::authenticated(
            author,
            vec![
                "create content".to_string(),
                "edit own content".to_string(),
                trovato_kernel::content::SET_ITEM_RETENTION.to_string(),
            ],
        );
        let unpublished = |title: &str| CreateItem {
            status: Some(0),
            ..input(author, title)
        };
        app.ensure_conference_type().await;
        let refused = app
            .state
            .items()
            .create_retained(unpublished("no"), None, None, Some(5), &editor)
            .await;
        let error = refused.expect_err("an editor may not set a window");
        assert!(
            error
                .downcast_ref::<trovato_kernel::content::WriteDenied>()
                .is_some(),
            "{error:#}"
        );
        let too_long = app
            .state
            .items()
            .create_retained(unpublished("no"), None, None, Some(0), &holder)
            .await;
        assert!(too_long.is_err(), "zero days is refused");
        let item = app
            .state
            .items()
            .create_retained(unpublished("yes"), None, None, Some(5), &holder)
            .await
            .unwrap();
        let id = item.id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        assert_eq!(item.retention_days, Some(5));
        let cleared = app.state.items().set_retention(id, None, &editor).await;
        assert!(cleared.is_err(), "an editor may not clear a window");
    });
}

#[test]
fn a_member_default_lands_on_new_items_and_not_on_existing_ones() {
    run_test(async {
        let app = shared_app().await;
        let (author, name) = account(app, "retdefault").await;
        let now = chrono::Utc::now().timestamp();
        let before = item_created_at(app, author, "before the default", None, now).await;

        // Set through the account page, as a member does.
        let cookies = app.login(&name, PASSWORD).await;
        let page = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &cookies,
            )
            .await;
        let html = body_text(page).await;
        assert!(
            html.contains("data_retention_days"),
            "the account page offers the default"
        );
        assert!(
            html.contains("does not change items you have already posted")
                || html.contains("Changing it does not change"),
            "the page says it does not rewrite existing items"
        );
        let token = field_value(&html, "_token").expect("token");
        let build = field_value(&html, "_form_build_id").unwrap_or_default();
        let body = format!(
            "_token={token}&_form_build_id={build}&name={name}&mail={name}%40example.com\
             &timezone=&data_retention_days=21"
        );
        let response = app
            .request_with_cookies(
                Request::post("/user/profile")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let saved: Option<i32> =
            sqlx::query_scalar("SELECT data_retention_days FROM users WHERE id = $1")
                .bind(author)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(saved, Some(21));

        let after = item_created_at(app, author, "after the default", None, now).await;
        let own = item_created_at(app, author, "sets its own", Some(3), now).await;
        let window = |id: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, Option<i32>>(
                    "SELECT retention_days FROM item WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            window(after).await,
            Some(21),
            "the default lands on a new item"
        );
        assert_eq!(window(own).await, Some(3), "an item's own window wins");
        assert_eq!(
            window(before).await,
            None,
            "an existing item is not rewritten"
        );
        let revision: Option<i32> =
            sqlx::query_scalar("SELECT retention_days FROM item_revision WHERE item_id = $1")
                .bind(after)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(revision, Some(21), "and on its first revision");

        // Clearing it keeps what is posted from then on.
        sqlx::query("UPDATE users SET data_retention_days = NULL WHERE id = $1")
            .bind(author)
            .execute(&app.db)
            .await
            .unwrap();
        let later = item_created_at(app, author, "after clearing", None, now).await;
        assert_eq!(window(later).await, None);
        assert_eq!(
            window(after).await,
            Some(21),
            "changing it does not rewrite"
        );
    });
}

#[test]
fn the_item_form_offers_the_window_to_a_holder_of_the_permission() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_conference_type().await;
        let admin = common::username("retform");
        let cookies = app
            .create_and_login_admin(&admin, PASSWORD, &format!("{admin}@example.com"))
            .await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&admin)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE author_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        let response = app
            .request_with_cookies(
                Request::get("/admin/content/add/conference")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_text(response).await;
        assert!(html.contains(r#"name="retention_days""#), "{html}");
        assert!(html.contains("Delete after (days)"));
    });
}

#[test]
fn deleting_an_account_writes_the_ledger_and_a_restore_is_erased_again() {
    run_test(async {
        REPLAY.hold().await;
        let app = shared_app().await;
        let (id, name) = account(app, "retledger").await;
        let now = chrono::Utc::now().timestamp();
        item_created_at(app, id, "to be erased", None, now).await;

        assert!(
            app.state
                .users()
                .delete(
                    id,
                    &common::system_context(&app.db).await,
                    app.state.session_registry()
                )
                .await
                .unwrap()
        );
        let ledger: Vec<(Uuid,)> =
            sqlx::query_as("SELECT user_id FROM erased_account WHERE user_id = $1")
                .bind(id)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(ledger, vec![(id,)], "the ledger holds the bare id");
        let columns: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns WHERE table_name = 'erased_account'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            columns, 3,
            "the id, the time and the account's site, nothing else"
        );

        // A restore from a backup taken before the deletion: the account and
        // one of its items are back.
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail, status) \
             VALUES ($1, $2, '', $3, 1)",
        )
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.com"))
        .execute(&app.db)
        .await
        .unwrap();
        let restored = Uuid::now_v7();
        let back: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(back, "the restore brought the account back");
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
             VALUES ($1, 'conference', 'restored', $2, 1, $3, $3, '{}'::jsonb, 'en')",
        )
        .bind(restored)
        .bind(id)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();

        let mut deleted = Vec::new();
        trovato_kernel::services::user_erasure::replay_erasures(
            &app.db,
            app.state.users(),
            app.state.session_registry(),
            |id| deleted.push(id),
        )
        .await
        .unwrap();
        assert!(
            deleted.contains(&id),
            "the replay names the account: {deleted:?}"
        );
        assert!(!exists(app, restored).await, "its restored item is gone");
        let still: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE id = $1)")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(!still, "the restored account is deleted again");
    });
}

#[test]
fn the_ledger_prunes_after_its_window() {
    run_test(async {
        let app = shared_app().await;
        let old = Uuid::now_v7();
        let recent = Uuid::now_v7();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM erased_account WHERE user_id = ANY($1)")
                .bind(&[old, recent][..])
                .execute(&pool)
                .await;
        });
        let now = chrono::Utc::now();
        for (id, age) in [(old, 401), (recent, 399)] {
            sqlx::query("INSERT INTO erased_account (user_id, erased_at) VALUES ($1, $2)")
                .bind(id)
                .bind(now - chrono::Duration::days(age))
                .execute(&app.db)
                .await
                .unwrap();
        }
        trovato_kernel::services::user_erasure::prune_ledger(&app.db, 400, now)
            .await
            .unwrap();
        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT user_id FROM erased_account WHERE user_id = ANY($1)")
                .bind(&[old, recent][..])
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(left, vec![recent], "only the entry past its window goes");
    });
}

#[test]
fn the_expiry_is_read_again_and_a_failed_id_is_left_out_of_the_next_batch() {
    run_test(async {
        ENFORCE.hold().await;
        let app = shared_app().await;
        let (author, _) = account(app, "retrecheck").await;
        let now = chrono::Utc::now().timestamp();
        let id = item_created_at(app, author, "expiring", Some(7), now - 10 * DAY).await;

        let listed = trovato_kernel::models::Item::expired_ids(&app.db, now, 1000, &[])
            .await
            .unwrap();
        assert!(listed.iter().any(|(listed_id, _)| *listed_id == id));
        let skipped = trovato_kernel::models::Item::expired_ids(&app.db, now, 1000, &[id])
            .await
            .unwrap();
        assert!(
            skipped.iter().all(|(listed_id, _)| *listed_id != id),
            "an id named in skip is not listed again"
        );
        assert!(
            trovato_kernel::models::Item::is_expired(&app.db, id, now)
                .await
                .unwrap()
        );

        // An editor clears the window after the batch was chosen.
        sqlx::query("UPDATE item SET retention_days = NULL WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        assert!(
            !trovato_kernel::models::Item::is_expired(&app.db, id, now)
                .await
                .unwrap(),
            "a cleared window is not expired"
        );
        app.state.items().enforce_retention(now).await.unwrap();
        assert!(exists(app, id).await, "a cleared window keeps the item");
    });
}

#[test]
fn a_ledger_window_too_long_for_a_date_prunes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let id = Uuid::now_v7();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM erased_account WHERE user_id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        sqlx::query("INSERT INTO erased_account (user_id) VALUES ($1)")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        let pruned = trovato_kernel::services::user_erasure::prune_ledger(
            &app.db,
            i64::MAX,
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(pruned, 0);
        let kept: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM erased_account WHERE user_id = $1)")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(kept);
    });
}

/// A site's expired revisions go only as its own `system` role allows:
/// without `delete revisions` they stay, and granting it deletes them.
#[test]
fn a_sites_revisions_expire_only_as_its_system_role_allows() {
    run_test(async {
        ENFORCE.hold().await;
        let app = shared_app().await;
        app.ensure_conference_type().await;
        let machine = format!("bg95-ret-{}", &Uuid::now_v7().simple().to_string()[20..]);
        let tenant = trovato_kernel::models::tenant::Tenant::create(&app.db, &machine, &machine)
            .await
            .expect("a site")
            .id;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE tenant_id = $1")
                .bind(tenant)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(tenant)
                .execute(&pool)
                .await;
        });
        let author: Uuid = sqlx::query_scalar(
            "SELECT id FROM users WHERE tenant_id = $1 AND service_kind = 'deleted'",
        )
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let now = chrono::Utc::now().timestamp();
        let item = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
             language, stage_id, item_group_id, tenant_id) \
             VALUES ($1, 'conference', 'bg95 site revisions', $2, 1, $3, $3, '{}'::jsonb, 'en', $4, $1, $5)",
        )
        .bind(item)
        .bind(author)
        .bind(now - 100 * DAY)
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let old = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, \
             retention_days, tenant_id) \
             VALUES ($1, $2, $3, 'older', 1, '{}'::jsonb, $4, 'seed', 5, $5)",
        )
        .bind(old)
        .bind(item)
        .bind(author)
        .bind(now - 20 * DAY)
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let alive = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_revision WHERE id = $1")
                .bind(old)
                .fetch_one(&app.db)
                .await
                .unwrap()
                == 1
        };

        sqlx::query(
            "DELETE FROM role_permissions WHERE permission = 'delete revisions' \
             AND role_id = (SELECT id FROM roles WHERE tenant_id = $1 AND local_name = 'system')",
        )
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        trovato_kernel::services::system_account::clear_cached_tenant(tenant);
        app.state.items().enforce_retention(now).await.unwrap();
        assert!(alive().await, "the site's role does not grant it: it stays");

        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT id, 'delete revisions' FROM roles WHERE tenant_id = $1 AND local_name = 'system'",
        )
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        trovato_kernel::services::system_account::clear_cached_tenant(tenant);
        common::ensure_plugin_tables(app, "trovato_audit_log");
        app.ensure_plugin_enabled("trovato_audit_log").await;
        app.state.items().enforce_retention(now).await.unwrap();
        assert!(!alive().await, "granted, the revision goes");
        let sites: Vec<Option<uuid::Uuid>> = sqlx::query_scalar(
            "SELECT tenant_id FROM audit_log \
             WHERE action = 'delete_revision' AND entity_id = $1",
        )
        .bind(item.to_string())
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(sites, [Some(tenant)], "in the item's site's own trail");
    });
}
