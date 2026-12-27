#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The edges of stage review, publish and discard: a Live edit racing a
//! publish, a staged menu link edited after its review, a site's host, a
//! staged menu link with a child on Live, a stage holding only an alias or a
//! menu link, the record of a publish through `publish_with_resolution`, who
//! a conflict names, the API's permission gate on its own, a publish record
//! read after its stage is gone, and what a failed publish tells its caller.
//!
//! Every row a test makes is removed by a cleanup registered when it is
//! made, so a failing assertion leaves nothing behind.
//!
//! Named to sort after every other kernel test target, so adding it does not
//! move any existing kernel target to a different CI shard.
//!
//! Requires Postgres and Redis; runs in CI.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use sqlx::PgPool;
use tokio::process::Command;
use uuid::Uuid;

mod common;
use common::{defer_cleanup, run_test, shared_app};

use trovato_kernel::models::api_token::ApiToken;
use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};
use trovato_kernel::stage::ConflictResolution;
use trovato_kernel::stage::review::{
    ConflictCode, StageRequestError, StaleReview, resolution_from,
};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};

// =============================================================================
// Rows, each removed when the test ends
// =============================================================================

async fn create_stage(pool: &PgPool, prefix: &str) -> Uuid {
    let id = Uuid::now_v7().simple().to_string();
    let suffix = &id[24..];
    let stage = Stage::create(
        pool,
        CreateStage {
            label: format!("{prefix} {suffix}"),
            machine_name: format!("{prefix}_{suffix}"),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("create stage");
    let (pool, id) = (pool.clone(), stage.id);
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
        ] {
            sqlx::query(sql).bind(id).execute(&pool).await.ok();
        }
    });
    stage.id
}

async fn create_user(pool: &PgPool, prefix: &str) -> (Uuid, String) {
    let id = Uuid::now_v7();
    let name = format!("{prefix}_{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, 'test', $3, 1)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.com"))
        .execute(pool)
        .await
        .expect("create user");
    let pool = pool.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    (id, name)
}

/// An item row on `stage`, with a first revision by `author` when
/// `revised`, made at `at`.
async fn insert_item(
    pool: &PgPool,
    stage: Uuid,
    author: Uuid,
    title: &str,
    at: i64,
    revised: bool,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, \
         promote, sticky, fields, stage_id, item_group_id) \
         VALUES ($1, NULL, 'page', $2, $3, 1, $4, $4, 0, 0, '{}', $5, $6)",
    )
    .bind(id)
    .bind(title)
    .bind(author)
    .bind(at)
    .bind(stage)
    .bind(id)
    .execute(pool)
    .await
    .expect("create item");
    let cleanup_pool = pool.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&cleanup_pool)
            .await
            .ok();
    });
    if revised {
        let revision = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
             VALUES ($1, $2, $3, $4, 1, '{}', $5)",
        )
        .bind(revision)
        .bind(id)
        .bind(author)
        .bind(title)
        .bind(at)
        .execute(pool)
        .await
        .expect("create revision");
        sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
            .bind(revision)
            .bind(id)
            .execute(pool)
            .await
            .expect("set current revision");
    }
    id
}

async fn insert_alias(pool: &PgPool, stage: Uuid, source: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created) VALUES ($1, $2, $3, 'en', $4, $5)",
    )
    .bind(id)
    .bind(source)
    .bind(format!("/b429-edge-{}", id.simple()))
    .bind(stage)
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await
    .expect("create alias");
    let pool = pool.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM url_alias WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    id
}

async fn insert_link(pool: &PgPool, stage: Uuid, path: &str, parent: Option<Uuid>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO menu_link (id, menu_name, path, title, parent_id, stage_id, created, changed) \
         VALUES ($1, 'main', $2, 'B429 edge link', $3, $4, 1000, 1000)",
    )
    .bind(id)
    .bind(path)
    .bind(parent)
    .bind(stage)
    .execute(pool)
    .await
    .expect("create menu link");
    let pool = pool.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM menu_link WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    id
}

async fn stage_of(pool: &PgPool, table: &str, id: Uuid) -> Option<Uuid> {
    // `table` is one of three constant table names, never a value.
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT stage_id FROM {table} WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

fn operator() -> UserContext {
    UserContext::administrator(Uuid::nil(), Vec::new())
}

fn skip_default() -> ConflictResolution {
    resolution_from(&[], false)
}

/// A stage holding a pending revision of a Live item, based on the Live
/// item's current revision, so there is no conflict yet.
struct Pending {
    stage: Uuid,
    author: Uuid,
    live: Uuid,
    /// The Live item's current revision, the pending revision's base.
    base: Uuid,
    /// The pending revision.
    revision: Uuid,
}

async fn current_revision(pool: &PgPool, item: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
        .bind(item)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The stage's pending revision of `item`, if it still has one.
async fn pending_of(pool: &PgPool, stage: Uuid, item: Uuid) -> Option<Uuid> {
    sqlx::query_scalar(
        "SELECT revision_id FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2",
    )
    .bind(stage)
    .bind(item)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// A revision of `item` made on `stage` and recorded as the stage's pending
/// revision, based on `base`. The pointer and the revision go with the item.
async fn insert_pending(
    pool: &PgPool,
    stage: Uuid,
    author: Uuid,
    item: Uuid,
    base: Option<Uuid>,
    title: &str,
    at: i64,
) -> Uuid {
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) \
         VALUES ($1, $2, $3, $4, 1, '{}', $5, $6)",
    )
    .bind(revision)
    .bind(item)
    .bind(author)
    .bind(title)
    .bind(at)
    .bind(stage)
    .execute(pool)
    .await
    .expect("create pending revision");
    sqlx::query(
        "INSERT INTO stage_item_revision \
         (stage_id, item_id, revision_id, base_revision_id, staged_by, staged_at) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(stage)
    .bind(item)
    .bind(revision)
    .bind(base)
    .bind(author)
    .bind(at)
    .execute(pool)
    .await
    .expect("record pending revision");
    let cleanup_pool = pool.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2")
            .bind(stage)
            .bind(item)
            .execute(&cleanup_pool)
            .await
            .ok();
    });
    revision
}

async fn staged_revision(pool: &PgPool, prefix: &str) -> Pending {
    let stage = create_stage(pool, prefix).await;
    let (author, _) = create_user(pool, prefix).await;
    let now = chrono::Utc::now().timestamp();
    let live = insert_item(
        pool,
        LIVE_STAGE_ID,
        author,
        "B429 edge live",
        now - 1000,
        true,
    )
    .await;
    let base = current_revision(pool, live)
        .await
        .expect("the Live item has a revision");
    let revision = insert_pending(
        pool,
        stage,
        author,
        live,
        Some(base),
        "B429 edge pending",
        now - 500,
    )
    .await;
    Pending {
        stage,
        author,
        live,
        base,
        revision,
    }
}

// =============================================================================
// Publish what was reviewed
// =============================================================================

/// A Live edit of an item the stage has a pending revision of, in flight
/// when the publish checks its fingerprint, holds the publish until it
/// commits, and the publish then sees it: refused as stale, nothing moved.
#[test]
fn a_live_edit_in_flight_during_a_publish_makes_it_stale() {
    run_test(async {
        let app = shared_app().await;
        let seed = staged_revision(&app.db, "b429race").await;
        let review = app
            .stage()
            .review(seed.stage, &operator(), &skip_default())
            .await
            .expect("review");
        assert!(review.conflicts.is_empty(), "{:?}", review.conflicts);

        // An editor saves the Live item, a new current revision, and has not
        // committed yet.
        let mut editor = app.db.begin().await.unwrap();
        let edited_at = chrono::Utc::now().timestamp() + 5;
        let edit = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
             VALUES ($1, $2, $3, 'B429 edge live edited', 1, '{}', $4)",
        )
        .bind(edit)
        .bind(seed.live)
        .bind(seed.author)
        .bind(edited_at)
        .execute(&mut *editor)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE item SET title = 'B429 edge live edited', changed = $1, \
             current_revision_id = $2 WHERE id = $3",
        )
        .bind(edited_at)
        .bind(edit)
        .bind(seed.live)
        .execute(&mut *editor)
        .await
        .unwrap();

        let stages = app.stage().clone();
        let (stage, fingerprint) = (seed.stage, review.fingerprint.clone());
        let publish = tokio::spawn(async move {
            stages
                .publish_reviewed(stage, &operator(), &skip_default(), &fingerprint)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let finished_early = publish.is_finished();
        editor.commit().await.unwrap();
        let outcome = publish.await.unwrap();

        assert!(
            !finished_early,
            "the publish waits for the Live edit in flight"
        );
        let err = outcome.expect_err("the Live edit makes the review stale");
        assert!(err.downcast_ref::<StaleReview>().is_some(), "{err:#}");
        assert_eq!(
            pending_of(&app.db, seed.stage, seed.live).await,
            Some(seed.revision),
            "nothing moved"
        );
        assert_eq!(
            current_revision(&app.db, seed.live).await,
            Some(edit),
            "Live keeps the editor's revision"
        );
    });
}

/// Renaming a staged menu link after the review changes what would reach
/// Live, so the review's fingerprint no longer publishes.
#[test]
fn a_staged_menu_link_edited_after_the_review_makes_it_stale() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b429link").await;
        let (author, _) = create_user(&app.db, "b429link").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(&app.db, stage, author, "B429 edge new", now, true).await;
        let link = insert_link(&app.db, stage, &format!("/item/{item}"), None).await;

        let review = app
            .stage()
            .review(stage, &operator(), &skip_default())
            .await
            .expect("review");
        sqlx::query("UPDATE menu_link SET title = 'B429 edge renamed' WHERE id = $1")
            .bind(link)
            .execute(&app.db)
            .await
            .unwrap();

        let err = app
            .stage()
            .publish_reviewed(stage, &operator(), &skip_default(), &review.fingerprint)
            .await
            .expect_err("the renamed link makes the review stale");
        let stale = err
            .downcast_ref::<StaleReview>()
            .unwrap_or_else(|| panic!("a StaleReview, got {err:#}"));
        assert_eq!(
            stale.review.menu_links.first().map(|l| l.title.as_str()),
            Some("B429 edge renamed")
        );
        assert_eq!(stage_of(&app.db, "menu_link", link).await, Some(stage));
        assert_eq!(stage_of(&app.db, "item", item).await, Some(stage));
    });
}

/// A publish through `publish_with_resolution` is recorded as a reviewed
/// one is.
#[test]
fn a_publish_with_resolution_writes_a_publish_record() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b429rec").await;
        let (author, _) = create_user(&app.db, "b429rec").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(&app.db, stage, author, "B429 edge recorded", now, true).await;

        let result = app
            .stage()
            .publish_with_resolution(stage, skip_default())
            .await
            .expect("publish");
        assert!(result.success, "{:?}", result.error_message);

        let records = app.stage().publishes(stage).await.expect("records");
        assert_eq!(records.len(), 1, "one record of the publish");
        let record = app
            .stage()
            .publish_record(records[0].id)
            .await
            .expect("record")
            .expect("the record is there");
        assert_eq!(record.user_id, None);
        assert_eq!(record.counts.items_published, 1);
        assert_eq!(
            record.items.iter().map(|i| i.item_id).collect::<Vec<_>>(),
            vec![item]
        );
    });
}

/// A publish whose writes fail says which phase failed, never the database's
/// own words.
#[test]
fn a_failed_publish_does_not_tell_the_database_error() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b429fail").await;
        let (author, _) = create_user(&app.db, "b429fail").await;
        let live = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B429 edge aliased",
            1000,
            true,
        )
        .await;
        let alias = insert_alias(&app.db, stage, &format!("/item/{live}")).await;

        // Moving this one alias raises; nothing else is affected.
        let function = format!("b429_refuse_{}", alias.simple());
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE FUNCTION {function}() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN RAISE EXCEPTION 'B429 internal detail'; END $$"
        )))
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        let drop_function = function.clone();
        defer_cleanup(move || async move {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP TRIGGER IF EXISTS {drop_function} ON url_alias"
            )))
            .execute(&pool)
            .await
            .ok();
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP FUNCTION IF EXISTS {drop_function}()"
            )))
            .execute(&pool)
            .await
            .ok();
        });
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER {function} BEFORE UPDATE ON url_alias FOR EACH ROW \
             WHEN (OLD.id = '{alias}'::uuid) EXECUTE FUNCTION {function}()"
        )))
        .execute(&app.db)
        .await
        .unwrap();

        let review = app
            .stage()
            .review(stage, &operator(), &skip_default())
            .await
            .expect("review");
        let outcome = app
            .stage()
            .publish_reviewed(stage, &operator(), &skip_default(), &review.fingerprint)
            .await
            .expect("a failed phase is an outcome");
        assert!(!outcome.result.success);
        let message = outcome.result.error_message.unwrap_or_default();
        assert!(!message.is_empty());
        assert!(
            !message.contains("B429 internal detail"),
            "the database's words stay in the server log: {message}"
        );
        assert_eq!(stage_of(&app.db, "url_alias", alias).await, Some(stage));
    });
}

// =============================================================================
// Review
// =============================================================================

/// A Live item with no revision names nobody as the author of its Live edit,
/// even though the item has an author.
#[test]
fn a_live_edit_without_a_revision_names_nobody() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b429anon").await;
        let (author, author_name) = create_user(&app.db, "b429anon").await;
        let now = chrono::Utc::now().timestamp();
        let live = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B429 edge unrevised",
            now - 1000,
            true,
        )
        .await;
        let base = current_revision(&app.db, live).await;
        insert_pending(
            &app.db,
            stage,
            author,
            live,
            base,
            "B429 edge unrevised pending",
            now - 500,
        )
        .await;
        // Live moves off the base to no revision at all.
        sqlx::query("UPDATE item SET current_revision_id = NULL, changed = $1 WHERE id = $2")
            .bind(now - 100)
            .bind(live)
            .execute(&app.db)
            .await
            .unwrap();

        let review = app
            .stage()
            .review(stage, &operator(), &skip_default())
            .await
            .expect("review");
        let conflict = review
            .conflicts
            .iter()
            .find(|c| c.code == ConflictCode::LiveModified)
            .unwrap_or_else(|| panic!("a live modified conflict: {:?}", review.conflicts));
        assert_eq!(conflict.live_changed_by, None);
        assert!(
            !conflict.overwrite_loses.contains(&author_name),
            "{}",
            conflict.overwrite_loses
        );
    });
}

/// A stage that holds only a staged alias, or only a staged menu link, has
/// changes to publish.
#[test]
fn a_stage_with_only_an_alias_or_a_menu_link_has_changes() {
    run_test(async {
        let app = shared_app().await;
        let (author, _) = create_user(&app.db, "b429has").await;
        let live = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B429 edge target",
            1000,
            true,
        )
        .await;

        let aliased = create_stage(&app.db, "b429has_a").await;
        insert_alias(&app.db, aliased, &format!("/item/{live}")).await;
        let linked = create_stage(&app.db, "b429has_l").await;
        insert_link(&app.db, linked, &format!("/item/{live}"), None).await;
        let empty = create_stage(&app.db, "b429has_e").await;

        assert!(app.stage().has_changes(aliased).await.unwrap(), "alias");
        assert!(app.stage().has_changes(linked).await.unwrap(), "menu link");
        assert!(!app.stage().has_changes(empty).await.unwrap(), "empty");
    });
}

// =============================================================================
// Discard, and a site's host
// =============================================================================

/// Discarding a staged menu link that a link on Live hangs under would
/// change that Live link, so it is refused and nothing changes. Only data from
/// before B400f holds such a pair (the `menu_link_parent` trigger refuses it
/// now), so the child is hung there past the triggers.
#[test]
fn discarding_a_staged_menu_link_with_a_live_child_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b429child").await;
        let parent = insert_link(&app.db, stage, "/b429-edge-parent", None).await;
        let child = insert_link(
            &app.db,
            LIVE_STAGE_ID,
            &format!("/b429-edge-child-{}", Uuid::now_v7().simple()),
            None,
        )
        .await;
        let mut tx = app.db.begin().await.unwrap();
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE menu_link SET parent_id = $2 WHERE id = $1")
            .bind(child)
            .bind(parent)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let key = format!("menu_link:{parent}");

        for preview in [true, false] {
            let err = if preview {
                app.stage()
                    .discard_preview(stage, &key)
                    .await
                    .expect_err("the preview refuses")
            } else {
                app.stage()
                    .discard(stage, &operator(), &key)
                    .await
                    .expect_err("the discard refuses")
            };
            assert!(
                matches!(
                    err.downcast_ref::<StageRequestError>(),
                    Some(StageRequestError::Refused(_))
                ),
                "{err:#}"
            );
        }
        let row: (Option<Uuid>, i64) =
            sqlx::query_as("SELECT parent_id, changed FROM menu_link WHERE id = $1")
                .bind(child)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(row, (Some(parent), 1000), "the Live child is unchanged");
        assert_eq!(stage_of(&app.db, "menu_link", parent).await, Some(stage));
    });
}

/// On a site's own host, review, discard and its preview are refused, as a
/// publish is: a stage holds every site's content.
#[test]
fn review_and_discard_are_refused_on_a_sites_host() {
    run_test(async {
        let app = shared_app().await;
        let seed = staged_revision(&app.db, "b429site").await;
        let key = format!("revision:{}", seed.live);
        let on_site = Scope {
            tenant: Uuid::now_v7(),
            network_host: false,
        };
        let refusals = tenant_scope::scope(on_site, async {
            let stages = app.stage();
            vec![
                stages
                    .review(seed.stage, &operator(), &skip_default())
                    .await
                    .err(),
                stages.discard_preview(seed.stage, &key).await.err(),
                stages.discard(seed.stage, &operator(), &key).await.err(),
            ]
        })
        .await;
        for (what, err) in ["review", "discard preview", "discard"]
            .iter()
            .zip(refusals)
        {
            let err = err.unwrap_or_else(|| panic!("{what} is refused on a site's host"));
            assert!(
                matches!(
                    err.downcast_ref::<StageRequestError>(),
                    Some(StageRequestError::Refused(_))
                ),
                "{what}: {err:#}"
            );
        }
        assert_eq!(
            pending_of(&app.db, seed.stage, seed.live).await,
            Some(seed.revision)
        );
        assert_eq!(current_revision(&app.db, seed.live).await, Some(seed.base));
    });
}

// =============================================================================
// The JSON API's permission gate
// =============================================================================

async fn json_of(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// Authenticated by an API token, which needs no CSRF token, publish and
/// discard are refused by the permission alone; with `publish stages` the
/// same requests reach the service: a discard preview answers and a stale
/// publish answers 409 with the fresh review.
#[test]
fn the_api_write_gate_is_the_permission_not_the_csrf_check() {
    run_test(async {
        let app = shared_app().await;
        let seed = staged_revision(&app.db, "b429gate").await;
        let entity = format!("revision:{}", seed.live);

        let post = |path: String, raw: &str, ip: &str, body: serde_json::Value| {
            Request::post(path)
                .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                .header("x-forwarded-for", ip)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let token = |user: Uuid| {
            let pool = app.db.clone();
            async move {
                let (token, raw) = ApiToken::create(
                    &pool,
                    user,
                    "b429 edge",
                    &trovato_kernel::auth_scope::TokenGrant::full().apply(true),
                )
                .await
                .expect("mint token");
                let id = token.id;
                defer_cleanup(move || async move {
                    let _ = ApiToken::delete(&pool, id, user).await;
                });
                raw
            }
        };

        let (reader, _) = common::user_holding(app, "b429_gate_reader", &["use stages"]).await;
        let reader = token(reader).await;
        let (publisher, _) =
            common::user_holding(app, "b429_gate_publisher", &["publish stages"]).await;
        let publisher = token(publisher).await;
        let stale = serde_json::json!({ "fingerprint": "0".repeat(64) });

        let response = app
            .request(post(
                format!("/api/v1/stages/{}/publish", seed.stage),
                &reader,
                "10.42.9.1",
                stale.clone(),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = json_of(response).await;
        assert!(
            !body.to_string().contains("CSRF"),
            "refused for the permission: {body}"
        );
        let response = app
            .request(post(
                format!("/api/v1/stages/{}/discard", seed.stage),
                &reader,
                "10.42.9.1",
                serde_json::json!({ "entity": entity }),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = json_of(response).await;
        assert!(
            !body.to_string().contains("CSRF"),
            "refused for the permission: {body}"
        );
        assert_eq!(
            pending_of(&app.db, seed.stage, seed.live).await,
            Some(seed.revision)
        );
        assert_eq!(current_revision(&app.db, seed.live).await, Some(seed.base));

        let response = app
            .request(post(
                format!("/api/v1/stages/{}/discard", seed.stage),
                &publisher,
                "10.42.9.2",
                serde_json::json!({ "entity": entity, "preview": true }),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_of(response).await;
        assert_eq!(
            body["details"]["revisions"][0],
            seed.live.to_string(),
            "{body}"
        );

        let response = app
            .request(post(
                format!("/api/v1/stages/{}/publish", seed.stage),
                &publisher,
                "10.42.9.2",
                stale,
            ))
            .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = json_of(response).await;
        assert_eq!(body["error"], "conflict", "{body}");
        assert_eq!(
            body["detail"]["fingerprint"].as_str().map(str::len),
            Some(64),
            "{body}"
        );
        assert_eq!(
            pending_of(&app.db, seed.stage, seed.live).await,
            Some(seed.revision)
        );
        assert_eq!(current_revision(&app.db, seed.live).await, Some(seed.base));
        assert_eq!(
            stage_of(&app.db, "item", seed.live).await,
            Some(LIVE_STAGE_ID)
        );
    });
}

/// A discard whose `preview` is not a boolean is refused before anything is
/// written, for a caller who may discard.
#[test]
fn a_discard_with_a_non_boolean_preview_is_refused_and_discards_nothing() {
    run_test(async {
        let app = shared_app().await;
        let seed = staged_revision(&app.db, "b419dprev").await;
        let (user, _) = common::user_holding(app, "b419d_prev", &["publish stages"]).await;
        let (token, raw) = ApiToken::create(
            &app.db,
            user,
            "b419d preview",
            &trovato_kernel::auth_scope::TokenGrant::full().apply(true),
        )
        .await
        .expect("mint token");
        let (pool, id) = (app.db.clone(), token.id);
        defer_cleanup(move || async move {
            let _ = ApiToken::delete(&pool, id, user).await;
        });
        let response = app
            .request(
                Request::post(format!("/api/v1/stages/{}/discard", seed.stage))
                    .header(header::AUTHORIZATION, format!("Bearer {raw}"))
                    .header("x-forwarded-for", "10.42.9.3")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "entity": format!("revision:{}", seed.live),
                            "preview": "true",
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            pending_of(&app.db, seed.stage, seed.live).await,
            Some(seed.revision),
            "nothing was discarded"
        );
    });
}

/// An anonymous write is turned away as unauthenticated before its body is
/// read, even when the body is not JSON.
#[test]
fn an_anonymous_write_is_refused_before_its_body_is_parsed() {
    run_test(async {
        let app = shared_app().await;
        let response = app
            .request(
                Request::post(format!("/api/v1/stages/{}/discard", Uuid::new_v4()))
                    .header("x-forwarded-for", "10.42.9.4")
                    .header("content-type", "application/json")
                    .body(Body::from("{not json"))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    });
}

// =============================================================================
// The CLI: a record outlives its stage
// =============================================================================

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_trovato"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Run `trovato <args>` against `database_url` with a clean environment:
/// exit code and stdout, with stderr after it for messages.
async fn trovato(database_url: &str, args: &[&str]) -> (Option<i32>, String, String) {
    let work = std::env::temp_dir().join(format!("trovato-b429e-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&work).unwrap();
    let out = Command::new(bin())
        .env_clear()
        .current_dir(&work)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", work.join("uploads"))
        .env("THEMES_DIR", work.join("themes"))
        .env("PLUGINS_DIR", work.join("plugins"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let _ = std::fs::remove_dir_all(&work);
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// `trovato stage publishes <uuid>` lists and reads a stage's publish
/// records after the stage itself is deleted.
#[test]
fn the_cli_reads_a_publish_record_after_its_stage_is_deleted() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b429_stage_cli_gone").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate the scratch database");
        let url = db.url();
        let stage = Stage::create(
            db.pool(),
            CreateStage {
                label: "B429 gone".into(),
                machine_name: "b429_gone".into(),
                description: None,
                visibility: None,
                is_default: None,
                weight: None,
            },
        )
        .await
        .expect("create stage");
        let record = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO stage_publish (id, stage_id, stage_label, user_id, started, finished, \
             fingerprint, resolution, plan, counts, items) \
             VALUES ($1, $2, 'B429 gone', NULL, 1000, 1001, 'ab', '{}', '{}', \
             '{\"items_published\": 1, \"items_deleted\": 0, \"dependents_published\": 0, \
             \"conflicts\": 0, \"skipped\": 0}', '[]')",
        )
        .bind(record)
        .bind(stage.id)
        .execute(db.pool())
        .await
        .expect("record a publish");
        assert!(
            Stage::delete(db.pool(), stage.id)
                .await
                .expect("delete stage")
        );

        let id = stage.id.to_string();
        let (code, stdout, stderr) = trovato(&url, &["stage", "publishes", &id]).await;
        assert_eq!(code, Some(0), "{stdout}{stderr}");
        assert!(stdout.contains(&record.to_string()), "{stdout}{stderr}");

        let rid = record.to_string();
        let (code, stdout, stderr) =
            trovato(&url, &["stage", "publishes", &id, "--id", &rid]).await;
        assert_eq!(code, Some(0), "{stdout}{stderr}");
        let read: serde_json::Value = serde_json::from_str(&stdout).expect("JSON record");
        assert_eq!(read["id"], rid);
        assert_eq!(read["stage_label"], "B429 gone");
    });
}
