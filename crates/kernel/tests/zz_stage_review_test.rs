#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Stage review, publish what was reviewed, discard and the publish record
//! (B429), through `StageService`, the JSON API and the `trovato stage` CLI.
//!
//! One seeded stage holds one of everything a review shows: a new item with
//! a staged alias and menu link, a stage revision of a Live item edited on
//! Live after it was staged (live modified), a stage revision of a Live item
//! another stage also has a revision of (cross stage), a staged alias to an item on another stage
//! (missing target), and a deletion of a Live item with a Live alias and a
//! Live menu link to it.
//!
//! Named to sort after every other kernel test target, so adding it does not
//! move any existing kernel target to a different CI shard.
//!
//! Requires Postgres and Redis; runs in CI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::PgPool;
use tokio::process::Command;
use uuid::Uuid;

mod common;
use common::{run_test, shared_app};

use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};
use trovato_kernel::stage::review::{ConflictCode, ItemChange, StaleReview, resolution_from};
use trovato_kernel::stage::{ConflictResolution, Resolution};
use trovato_kernel::tap::UserContext;

// =============================================================================
// The seeded stage
// =============================================================================

/// Everything the seed made, for assertions and cleanup.
struct Seed {
    stage: Uuid,
    other: Uuid,
    other_label: String,
    author: Uuid,
    author_name: String,
    new_item: Uuid,
    new_alias: Uuid,
    new_link: Uuid,
    live1: Uuid,
    /// The stage's pending revision of `live1`.
    pending1: Uuid,
    live2: Uuid,
    /// The stage's pending revision of `live2`.
    pending2: Uuid,
    /// The other stage's pending revision of `live2`.
    other_pending2: Uuid,
    other_item: Uuid,
    held_alias: Uuid,
    held_alias_path: String,
    doomed: Uuid,
    doomed_alias: Uuid,
    doomed_link: Uuid,
    /// Each item's current revision.
    revisions: HashMap<Uuid, Uuid>,
}

impl Seed {
    fn items(&self) -> Vec<Uuid> {
        vec![
            self.new_item,
            self.live1,
            self.live2,
            self.other_item,
            self.doomed,
        ]
    }
}

async fn create_user(pool: &PgPool, prefix: &str) -> (Uuid, String) {
    let id = Uuid::now_v7();
    let name = format!("{prefix}_{}", id.simple());
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, is_admin) VALUES ($1, $2, 'test', $3, 1, false)",
    )
    .bind(id)
    .bind(&name)
    .bind(format!("{name}@example.com"))
    .execute(pool)
    .await
    .expect("create user");
    (id, name)
}

/// An item row and its first revision, made by `author` at `at`.
async fn insert_item(
    pool: &PgPool,
    stage: Uuid,
    author: Uuid,
    title: &str,
    group: Option<Uuid>,
    at: i64,
) -> (Uuid, Uuid) {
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
    .bind(group.unwrap_or(id))
    .execute(pool)
    .await
    .expect("create item");
    let revision = add_revision(pool, id, author, title, at).await;
    (id, revision)
}

/// A new current revision of `item`, as an edit makes: `changed` moves too.
async fn add_revision(pool: &PgPool, item: Uuid, author: Uuid, title: &str, at: i64) -> Uuid {
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
         VALUES ($1, $2, $3, $4, 1, '{}', $5)",
    )
    .bind(revision)
    .bind(item)
    .bind(author)
    .bind(title)
    .bind(at)
    .execute(pool)
    .await
    .expect("create revision");
    sqlx::query("UPDATE item SET current_revision_id = $1, changed = $2 WHERE id = $3")
        .bind(revision)
        .bind(at)
        .bind(item)
        .execute(pool)
        .await
        .expect("set current revision");
    revision
}

/// A pending revision of `item` in `stage`, made at `at`, based on the
/// item's current revision then: the item row is not touched.
async fn add_pending(
    pool: &PgPool,
    stage: Uuid,
    item: Uuid,
    author: Uuid,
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
        "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, staged_by, staged_at) \
         SELECT $1, id, $2, current_revision_id, $3, $4 FROM item WHERE id = $5",
    )
    .bind(stage)
    .bind(revision)
    .bind(author)
    .bind(at)
    .bind(item)
    .execute(pool)
    .await
    .expect("point the stage at its revision");
    revision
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

/// The item's current (Live) revision.
async fn current_of(pool: &PgPool, item: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
        .bind(item)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn insert_alias(pool: &PgPool, stage: Uuid, source: &str, alias: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created) VALUES ($1, $2, $3, 'en', $4, $5)",
    )
    .bind(id)
    .bind(source)
    .bind(alias)
    .bind(stage)
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await
    .expect("create alias");
    id
}

async fn insert_link(pool: &PgPool, stage: Uuid, path: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO menu_link (id, menu_name, path, title, stage_id, created, changed) \
         VALUES ($1, 'main', $2, 'B429 link', $3, $4, $4)",
    )
    .bind(id)
    .bind(path)
    .bind(stage)
    .bind(now)
    .execute(pool)
    .await
    .expect("create menu link");
    id
}

async fn create_stage(pool: &PgPool, prefix: &str) -> Stage {
    let id = Uuid::now_v7().simple().to_string();
    let suffix = &id[24..];
    Stage::create(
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
    .expect("create stage")
}

/// Seed the stage described in the file header into `pool`.
async fn seed(pool: &PgPool, prefix: &str) -> Seed {
    let stage = create_stage(pool, &format!("{prefix}_a")).await;
    let other = create_stage(pool, &format!("{prefix}_b")).await;
    let (author, author_name) = create_user(pool, "anna").await;
    let now = chrono::Utc::now().timestamp();
    let tag = Uuid::now_v7().simple().to_string();
    let mut revisions = HashMap::new();

    // A new item, with a staged alias and menu link.
    let (new_item, r) = insert_item(pool, stage.id, author, "B429 new", None, now - 500).await;
    revisions.insert(new_item, r);
    let new_alias = insert_alias(
        pool,
        stage.id,
        &format!("/item/{new_item}"),
        &format!("/b429-new-{tag}"),
    )
    .await;
    let new_link = insert_link(pool, stage.id, &format!("/item/{new_item}")).await;

    // Live modified: staged at now - 500, edited on Live at now - 100.
    let (live1, _) = insert_item(
        pool,
        LIVE_STAGE_ID,
        author,
        "B429 live one",
        None,
        now - 1000,
    )
    .await;
    let pending1 = add_pending(
        pool,
        stage.id,
        live1,
        author,
        "B429 live one staged",
        now - 500,
    )
    .await;
    let r = add_revision(pool, live1, author, "B429 live one", now - 100).await;
    revisions.insert(live1, r);

    // Cross stage: another stage has a revision of the same item.
    let (live2, r) = insert_item(
        pool,
        LIVE_STAGE_ID,
        author,
        "B429 live two",
        None,
        now - 1000,
    )
    .await;
    revisions.insert(live2, r);
    let pending2 = add_pending(
        pool,
        stage.id,
        live2,
        author,
        "B429 live two staged",
        now - 500,
    )
    .await;
    let other_pending2 = add_pending(
        pool,
        other.id,
        live2,
        author,
        "B429 live two elsewhere",
        now - 500,
    )
    .await;

    // Missing target: a staged alias to an item on the other stage.
    let (other_item, r) =
        insert_item(pool, other.id, author, "B429 elsewhere", None, now - 500).await;
    revisions.insert(other_item, r);
    let held_alias_path = format!("/b429-held-{tag}");
    let held_alias = insert_alias(
        pool,
        stage.id,
        &format!("/item/{other_item}"),
        &held_alias_path,
    )
    .await;

    // A deletion of a Live item that has a Live alias and menu link.
    let (doomed, r) =
        insert_item(pool, LIVE_STAGE_ID, author, "B429 doomed", None, now - 1000).await;
    revisions.insert(doomed, r);
    let doomed_path = format!("/b429-doomed-{tag}");
    let doomed_alias = insert_alias(
        pool,
        LIVE_STAGE_ID,
        &format!("/item/{doomed}"),
        &doomed_path,
    )
    .await;
    let doomed_link = insert_link(pool, LIVE_STAGE_ID, &doomed_path).await;
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by) \
         VALUES ($1, 'item', $2, $3, $4)",
    )
    .bind(stage.id)
    .bind(doomed.to_string())
    .bind(now - 50)
    .bind(author)
    .execute(pool)
    .await
    .expect("record the deletion");

    Seed {
        stage: stage.id,
        other: other.id,
        other_label: other.label,
        author,
        author_name,
        new_item,
        new_alias,
        new_link,
        live1,
        pending1,
        live2,
        pending2,
        other_pending2,
        other_item,
        held_alias,
        held_alias_path,
        doomed,
        doomed_alias,
        doomed_link,
        revisions,
    }
}

/// Remove everything the seed made, wherever a publish moved it, and every
/// publish record of its stage.
async fn cleanup(pool: &PgPool, seed: &Seed) {
    sqlx::query("DELETE FROM stage_publish WHERE stage_id = ANY($1)")
        .bind(vec![seed.stage, seed.other])
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM stage_deletion WHERE stage_id = ANY($1)")
        .bind(vec![seed.stage, seed.other])
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM menu_link WHERE id = ANY($1)")
        .bind(vec![seed.new_link, seed.doomed_link])
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM url_alias WHERE id = ANY($1)")
        .bind(vec![seed.new_alias, seed.held_alias, seed.doomed_alias])
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(seed.items())
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM category_tag WHERE id = ANY($1) AND category_id = 'stages'")
        .bind(vec![seed.stage, seed.other])
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(seed.author)
        .execute(pool)
        .await
        .ok();
}

/// Every row the seed made, as text, so "writes nothing" is one comparison.
async fn rows_of(pool: &PgPool, seed: &Seed) -> String {
    let items: Vec<(Uuid, Uuid, i64, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT id, stage_id, changed, current_revision_id, title FROM item WHERE id = ANY($1) ORDER BY id",
    )
    .bind(seed.items())
    .fetch_all(pool)
    .await
    .unwrap();
    let aliases: Vec<(Uuid, Uuid, String)> =
        sqlx::query_as("SELECT id, stage_id, alias FROM url_alias WHERE id = ANY($1) ORDER BY id")
            .bind(vec![seed.new_alias, seed.held_alias, seed.doomed_alias])
            .fetch_all(pool)
            .await
            .unwrap();
    let links: Vec<(Uuid, Uuid, String)> =
        sqlx::query_as("SELECT id, stage_id, path FROM menu_link WHERE id = ANY($1) ORDER BY id")
            .bind(vec![seed.new_link, seed.doomed_link])
            .fetch_all(pool)
            .await
            .unwrap();
    let deletions: Vec<(String, String)> = sqlx::query_as(
        "SELECT entity_type, entity_id FROM stage_deletion WHERE stage_id = $1 ORDER BY 1, 2",
    )
    .bind(seed.stage)
    .fetch_all(pool)
    .await
    .unwrap();
    let pending: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT stage_id, item_id, revision_id FROM stage_item_revision \
         WHERE stage_id = ANY($1) ORDER BY 1, 2",
    )
    .bind(vec![seed.stage, seed.other])
    .fetch_all(pool)
    .await
    .unwrap();
    let publishes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish WHERE stage_id = $1")
            .bind(seed.stage)
            .fetch_one(pool)
            .await
            .unwrap();
    format!("{items:?}\n{aliases:?}\n{links:?}\n{deletions:?}\n{pending:?}\npublishes {publishes}")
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

// =============================================================================
// Review
// =============================================================================

/// Review lists every staged item, alias, menu link and deletion, each
/// conflict kind with its sentences, and what is held back; and it writes
/// nothing.
#[test]
fn review_lists_every_change_and_conflict_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b429rv").await;
        let before = rows_of(&app.db, &seed).await;

        let review = app
            .stage()
            .review(seed.stage, &operator(), &skip_default())
            .await
            .expect("review");

        assert_eq!(
            rows_of(&app.db, &seed).await,
            before,
            "a review writes nothing"
        );

        // Items: new, changed (with the Live revision it replaces), deleted.
        let item = |id: Uuid| {
            review
                .items
                .iter()
                .find(|i| i.id == id)
                .unwrap_or_else(|| panic!("item {id} in the review: {:#?}", review.items))
        };
        assert_eq!(item(seed.new_item).change, ItemChange::New);
        assert_eq!(item(seed.new_item).title, "B429 new");
        assert_eq!(
            item(seed.new_item).staged_by.as_deref(),
            Some(seed.author_name.as_str())
        );
        assert!(item(seed.new_item).staged_at.is_some());
        assert_eq!(item(seed.live1).change, ItemChange::Changed);
        assert_eq!(
            item(seed.live1).live_revision_id,
            Some(seed.revisions[&seed.live1]),
            "a changed item names the Live revision it replaces"
        );
        assert_eq!(item(seed.live2).change, ItemChange::Changed);
        assert_eq!(item(seed.doomed).change, ItemChange::Deleted);
        assert_eq!(item(seed.doomed).title, "B429 doomed");
        assert_eq!(review.items.len(), 4, "{:#?}", review.items);

        // Aliases and menu links.
        let aliases: Vec<Uuid> = review.aliases.iter().map(|a| a.id).collect();
        assert!(aliases.contains(&seed.new_alias), "{aliases:?}");
        assert!(aliases.contains(&seed.held_alias), "{aliases:?}");
        assert_eq!(aliases.len(), 2);
        let links: Vec<Uuid> = review.menu_links.iter().map(|l| l.id).collect();
        assert_eq!(links, vec![seed.new_link]);

        // The deletion, with the Live alias and menu link it takes with it.
        assert_eq!(review.deletions.len(), 1, "{:#?}", review.deletions);
        let deletion = &review.deletions[0];
        assert_eq!(deletion.entity_type, "item");
        assert_eq!(deletion.entity_id, seed.doomed.to_string());
        assert_eq!(
            deletion
                .takes_with_aliases
                .iter()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            vec![seed.doomed_alias]
        );
        assert_eq!(
            deletion
                .takes_with_menu_links
                .iter()
                .map(|d| d.id)
                .collect::<Vec<_>>(),
            vec![seed.doomed_link]
        );

        // Each conflict kind, with its code, key and sentences.
        let conflict = |key: &str| {
            review
                .conflicts
                .iter()
                .find(|c| c.entity_key == key)
                .unwrap_or_else(|| panic!("conflict {key}: {:#?}", review.conflicts))
        };
        let live_modified = conflict(&format!("item:{}", seed.live1));
        assert_eq!(live_modified.code, ConflictCode::LiveModified);
        assert_eq!(
            live_modified.live_changed_by.as_deref(),
            Some(seed.author_name.as_str())
        );
        assert!(live_modified.live_changed_at.is_some());
        assert!(
            live_modified.overwrite_loses.contains(&seed.author_name),
            "the Overwrite sentence names who edited Live: {}",
            live_modified.overwrite_loses
        );
        assert!(!live_modified.skip_keeps.is_empty());

        let cross = conflict(&format!("item:{}", seed.live2));
        assert_eq!(cross.code, ConflictCode::CrossStage);
        assert_eq!(
            cross.other_stage.as_deref(),
            Some(seed.other_label.as_str()),
            "a viewer who may use stages sees the other stage's name"
        );
        assert!(!cross.skip_keeps.is_empty() && !cross.overwrite_loses.is_empty());

        let missing = conflict(&format!("url_alias:{}", seed.held_alias_path));
        assert_eq!(missing.code, ConflictCode::MissingTarget);

        // Held back: the missing target, and the conflicts skipped by default.
        let held: Vec<&str> = review.held_back.iter().map(|h| h.key.as_str()).collect();
        assert!(
            held.contains(&format!("url_alias:{}", seed.held_alias).as_str()),
            "{held:?}"
        );
        assert!(
            held.contains(&format!("revision:{}", seed.live1).as_str()),
            "{held:?}"
        );
        assert!(
            held.contains(&format!("revision:{}", seed.live2).as_str()),
            "{held:?}"
        );
        assert!(review.held_back.iter().all(|h| !h.detail.is_empty()));

        // Counts and the fingerprint.
        assert_eq!(review.counts.conflicts, review.conflicts.len());
        assert_eq!(review.counts.held_back, review.held_back.len());
        assert_eq!(review.fingerprint.len(), 64);
        assert!(review.fingerprint.chars().all(|c| c.is_ascii_hexdigit()));
        let again = app
            .stage()
            .review(seed.stage, &operator(), &skip_default())
            .await
            .expect("review again");
        assert_eq!(
            again.fingerprint, review.fingerprint,
            "an unchanged stage reviews to the same fingerprint"
        );
        let overwrite = app
            .stage()
            .review(
                seed.stage,
                &operator(),
                &resolution_from(&[format!("item:{}", seed.live1)], false),
            )
            .await
            .expect("review with an overwrite");
        assert_ne!(
            overwrite.fingerprint, review.fingerprint,
            "a different resolution plans differently"
        );

        // A viewer who may not use stages is told only "another stage".
        let viewer = UserContext::authenticated(Uuid::now_v7(), vec!["publish stages".into()]);
        let hidden = app
            .stage()
            .review(seed.stage, &viewer, &skip_default())
            .await
            .expect("review as a viewer without use stages");
        let cross = hidden
            .conflicts
            .iter()
            .find(|c| c.entity_key == format!("item:{}", seed.live2))
            .unwrap();
        assert_eq!(cross.other_stage.as_deref(), Some("another stage"));
        assert!(!hidden.conflicts.iter().any(|c| {
            c.skip_keeps.contains(&seed.other_label)
                || c.overwrite_loses.contains(&seed.other_label)
        }));

        cleanup(&app.db, &seed).await;
    });
}

// =============================================================================
// Publish what was reviewed
// =============================================================================

/// A Live edit after the review makes its fingerprint stale: the publish is
/// refused with a fresh review and writes nothing.
#[test]
fn a_publish_after_a_live_edit_is_refused_as_stale_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b429st").await;
        let review = app
            .stage()
            .review(seed.stage, &operator(), &skip_default())
            .await
            .expect("review");

        // Another Live edit of the live modified item.
        let later = chrono::Utc::now().timestamp() + 5;
        add_revision(
            &app.db,
            seed.live1,
            seed.author,
            "B429 live one again",
            later,
        )
        .await;
        let before = rows_of(&app.db, &seed).await;

        let err = app
            .stage()
            .publish_reviewed(
                seed.stage,
                &operator(),
                &skip_default(),
                &review.fingerprint,
            )
            .await
            .expect_err("a stale fingerprint is refused");
        let stale = err
            .downcast_ref::<StaleReview>()
            .unwrap_or_else(|| panic!("a StaleReview error, got {err:#}"));
        assert_ne!(stale.review.fingerprint, review.fingerprint);
        assert_eq!(stale.review.stage_id, seed.stage);

        assert_eq!(
            rows_of(&app.db, &seed).await,
            before,
            "a stale publish writes nothing"
        );

        // The fresh review's fingerprint publishes.
        let outcome = app
            .stage()
            .publish_reviewed(
                seed.stage,
                &operator(),
                &skip_default(),
                &stale.review.fingerprint,
            )
            .await
            .expect("the fresh fingerprint publishes");
        assert!(outcome.result.success);

        cleanup(&app.db, &seed).await;
    });
}

/// A conflict the resolution does not name is skipped, never overwritten.
#[test]
fn a_conflict_with_no_explicit_choice_is_skipped() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b429sk").await;

        // Only the cross stage item is named, and it is overwritten.
        let mut map = HashMap::new();
        map.insert(format!("item:{}", seed.live2), Resolution::Overwrite);
        let resolution = ConflictResolution::PerEntity(map);
        let review = app
            .stage()
            .review(seed.stage, &operator(), &resolution)
            .await
            .expect("review");
        let outcome = app
            .stage()
            .publish_reviewed(seed.stage, &operator(), &resolution, &review.fingerprint)
            .await
            .expect("publish");
        assert!(outcome.result.success, "{:?}", outcome.result.error_message);

        assert_eq!(
            pending_of(&app.db, seed.stage, seed.live1).await,
            Some(seed.pending1),
            "the unnamed live modified conflict is skipped: the revision stays staged"
        );
        let live_title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(seed.live1)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(live_title, "B429 live one", "Live keeps its edit");
        assert_eq!(
            current_of(&app.db, seed.live2).await,
            Some(seed.pending2),
            "the named Overwrite publishes"
        );
        assert_eq!(pending_of(&app.db, seed.stage, seed.live2).await, None);
        assert_eq!(
            stage_of(&app.db, "item", seed.new_item).await,
            Some(LIVE_STAGE_ID),
            "what has no conflict publishes"
        );

        // The resolution built from an empty overwrite list skips too.
        let seed2 = self::seed(&app.db, "b429s2").await;
        let review = app
            .stage()
            .review(seed2.stage, &operator(), &skip_default())
            .await
            .expect("review");
        app.stage()
            .publish_reviewed(
                seed2.stage,
                &operator(),
                &skip_default(),
                &review.fingerprint,
            )
            .await
            .expect("publish");
        assert_eq!(
            pending_of(&app.db, seed2.stage, seed2.live1).await,
            Some(seed2.pending1)
        );
        assert_eq!(
            pending_of(&app.db, seed2.stage, seed2.live2).await,
            Some(seed2.pending2)
        );
        assert_eq!(
            stage_of(&app.db, "item", seed2.new_item).await,
            Some(LIVE_STAGE_ID)
        );

        cleanup(&app.db, &seed).await;
        cleanup(&app.db, &seed2).await;
    });
}

/// A publish writes one record with the Live revision before and after of
/// every item it changed or deleted.
#[test]
fn a_publish_writes_one_record_with_each_items_live_revisions() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b429pr").await;
        let resolution = resolution_from(&[format!("item:{}", seed.live1)], false);
        let review = app
            .stage()
            .review(seed.stage, &operator(), &resolution)
            .await
            .expect("review");
        let outcome = app
            .stage()
            .publish_reviewed(seed.stage, &operator(), &resolution, &review.fingerprint)
            .await
            .expect("publish");
        assert!(outcome.result.success, "{:?}", outcome.result.error_message);
        let publish_id = outcome
            .publish_id
            .expect("a published outcome names its record");

        let records = app.stage().publishes(seed.stage).await.expect("publishes");
        assert_eq!(records.len(), 1, "one record per publish");
        assert_eq!(records[0].id, publish_id);

        let record = app
            .stage()
            .publish_record(publish_id)
            .await
            .expect("read the record")
            .expect("the record exists");
        assert_eq!(record.stage_id, seed.stage);
        assert!(record.finished >= record.started);
        let entry = |id: Uuid| {
            record
                .items
                .iter()
                .find(|i| i.item_id == id)
                .unwrap_or_else(|| panic!("item {id} in the record: {:#?}", record.items))
        };
        // New: nothing before.
        assert_eq!(entry(seed.new_item).live_revision_before, None);
        assert_eq!(
            entry(seed.new_item).live_revision_after,
            Some(seed.revisions[&seed.new_item])
        );
        // Overwritten: the Live revision it replaced, then the staged one.
        assert_eq!(
            entry(seed.live1).live_revision_before,
            Some(seed.revisions[&seed.live1])
        );
        assert_eq!(entry(seed.live1).live_revision_after, Some(seed.pending1));
        // Deleted: nothing after.
        assert_eq!(
            entry(seed.doomed).live_revision_before,
            Some(seed.revisions[&seed.doomed])
        );
        assert_eq!(entry(seed.doomed).live_revision_after, None);
        // Skipped by default: not changed, so not recorded.
        assert!(!record.items.iter().any(|i| i.item_id == seed.live2));
        assert_eq!(record.items.len(), 3, "{:#?}", record.items);

        cleanup(&app.db, &seed).await;
    });
}

// =============================================================================
// Discard
// =============================================================================

/// Discarding a staged item removes it and the stage's aliases and menu
/// links pointing at it; Live is unchanged.
#[test]
fn discarding_a_staged_item_removes_it_and_its_staged_references_only() {
    run_test(async {
        let app = shared_app().await;
        let seed = std::sync::Arc::new(seed(&app.db, "b429di").await);
        let live_before = seeded_live_rows(&app.db, &seed).await;
        let s = seed.clone();
        let body = tokio::spawn(async move {
            let seed = s;

            let key = format!("item:{}", seed.new_item);
            let preview = app
                .stage()
                .discard_preview(seed.stage, &key)
                .await
                .expect("preview");
            assert_eq!(preview.items, vec![seed.new_item]);
            assert_eq!(preview.aliases, vec![seed.new_alias]);
            assert_eq!(preview.menu_links, vec![seed.new_link]);

            let outcome = app
                .stage()
                .discard(seed.stage, &operator(), &key)
                .await
                .expect("discard");
            assert_eq!(outcome.removed, preview);

            assert_eq!(stage_of(&app.db, "item", seed.new_item).await, None);
            assert_eq!(stage_of(&app.db, "url_alias", seed.new_alias).await, None);
            assert_eq!(stage_of(&app.db, "menu_link", seed.new_link).await, None);
            assert_eq!(
                seeded_live_rows(&app.db, &seed).await,
                live_before,
                "Live is unchanged"
            );

            // The rest of the stage is untouched.
            assert_eq!(
                pending_of(&app.db, seed.stage, seed.live1).await,
                Some(seed.pending1)
            );
            let review = app
                .stage()
                .review(seed.stage, &operator(), &skip_default())
                .await
                .expect("review");
            assert!(!review.items.iter().any(|i| i.id == seed.new_item));
        })
        .await;
        cleanup_then_rethrow(&app.db, &seed, body).await;
    });
}

/// Discarding a staged deletion removes the deletion and restores nothing on
/// Live: Live never lost anything.
#[test]
fn discarding_a_staged_deletion_removes_only_the_deletion() {
    run_test(async {
        let app = shared_app().await;
        let seed = std::sync::Arc::new(seed(&app.db, "b429dd").await);
        let live_before = seeded_live_rows(&app.db, &seed).await;
        let s = seed.clone();
        let body = tokio::spawn(async move {
            let seed = s;

            let key = format!("deletion:item:{}", seed.doomed);
            let preview = app
                .stage()
                .discard_preview(seed.stage, &key)
                .await
                .expect("preview");
            assert_eq!(preview.deletions, vec![key.clone()]);
            assert!(preview.items.is_empty());

            app.stage()
                .discard(seed.stage, &operator(), &key)
                .await
                .expect("discard");

            let recorded: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM stage_deletion WHERE stage_id = $1")
                    .bind(seed.stage)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(recorded, 0, "the deletion is gone");
            assert_eq!(
                stage_of(&app.db, "item", seed.doomed).await,
                Some(LIVE_STAGE_ID)
            );
            assert_eq!(
                stage_of(&app.db, "url_alias", seed.doomed_alias).await,
                Some(LIVE_STAGE_ID)
            );
            assert_eq!(
                stage_of(&app.db, "menu_link", seed.doomed_link).await,
                Some(LIVE_STAGE_ID)
            );
            assert_eq!(
                seeded_live_rows(&app.db, &seed).await,
                live_before,
                "Live is unchanged"
            );
        })
        .await;
        cleanup_then_rethrow(&app.db, &seed, body).await;
    });
}

/// The Live rows the seed made (its Live items, the deleted item's Live
/// alias and menu link), by id, as text. Rows other tests write to Live at
/// the same time are not read.
async fn seeded_live_rows(pool: &PgPool, seed: &Seed) -> String {
    let items: Vec<(Uuid, Uuid, i64, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT id, stage_id, changed, current_revision_id, title FROM item \
         WHERE id = ANY($1) ORDER BY id",
    )
    .bind(vec![seed.live1, seed.live2, seed.doomed])
    .fetch_all(pool)
    .await
    .unwrap();
    let aliases: Vec<(Uuid, Uuid, String, String)> =
        sqlx::query_as("SELECT id, stage_id, alias, source FROM url_alias WHERE id = $1")
            .bind(seed.doomed_alias)
            .fetch_all(pool)
            .await
            .unwrap();
    let links: Vec<(Uuid, Uuid, String, Option<Uuid>)> =
        sqlx::query_as("SELECT id, stage_id, path, parent_id FROM menu_link WHERE id = $1")
            .bind(seed.doomed_link)
            .fetch_all(pool)
            .await
            .unwrap();
    format!("{items:?}\n{aliases:?}\n{links:?}")
}

/// Remove what the seed made whether or not the test body passed, then fail
/// as the body failed, so a failing assertion leaves no rows behind.
async fn cleanup_then_rethrow(
    pool: &PgPool,
    seed: &Seed,
    body: Result<(), tokio::task::JoinError>,
) {
    cleanup(pool, seed).await;
    if let Err(e) = body {
        match e.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            Err(e) => panic!("test body did not finish: {e}"),
        }
    }
}

// =============================================================================
// Permission
// =============================================================================

#[test]
fn publish_stages_is_a_kernel_permission() {
    assert!(trovato_kernel::models::role::KERNEL_PERMISSIONS.contains(&"publish stages"));
}

/// The JSON API refuses review, publish and discard without `publish
/// stages` (403), and lists stages with `use stages`.
#[test]
fn the_api_needs_publish_stages_for_review_publish_and_discard() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b429ap").await;
        let (_, cookies) = common::user_holding(app, "b429_reader", &["use stages"]).await;

        let get = |path: String| Request::get(path).body(Body::empty()).unwrap();
        let post = |path: String, body: serde_json::Value| {
            Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        };

        let response = app
            .request_with_cookies(get("/api/v1/stages".into()), &cookies)
            .await;
        assert_eq!(response.status(), StatusCode::OK, "use stages lists stages");

        let response = app
            .request_with_cookies(
                get(format!("/api/v1/stages/{}/review", seed.stage)),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .request_with_cookies(
                post(
                    format!("/api/v1/stages/{}/publish", seed.stage),
                    serde_json::json!({ "fingerprint": "0".repeat(64), "overwrite": [], "cancel_on_conflict": false }),
                ),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .request_with_cookies(
                post(
                    format!("/api/v1/stages/{}/discard", seed.stage),
                    serde_json::json!({ "entity": format!("item:{}", seed.new_item) }),
                ),
                &cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            stage_of(&app.db, "item", seed.new_item).await,
            Some(seed.stage),
            "a refused discard removes nothing"
        );

        // Without `use stages`, no list either.
        let (_, nobody) = common::user_holding(app, "b429_nobody", &["access content"]).await;
        let response = app
            .request_with_cookies(get("/api/v1/stages".into()), &nobody)
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // With `publish stages`, the review answers.
        let (_, publisher) = common::user_holding(app, "b429_publisher", &["publish stages"]).await;
        let response = app
            .request_with_cookies(
                get(format!("/api/v1/stages/{}/review", seed.stage)),
                &publisher,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            body["fingerprint"].as_str().map(str::len),
            Some(64),
            "{body}"
        );
        assert_eq!(
            body["conflicts"].as_array().map(|c| c
                .iter()
                .any(|c| c["code"] == "cross_stage" && c["other_stage"] == "another stage")),
            Some(true),
            "a publisher without use stages is not told the other stage's name: {body}"
        );

        cleanup(&app.db, &seed).await;
    });
}

// =============================================================================
// CLI, end to end
// =============================================================================

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_trovato"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn all(&self) -> String {
        format!(
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// Run `trovato <args>` against `database_url` with a clean environment.
async fn trovato(database_url: &str, args: &[&str]) -> Ran {
    let work = std::env::temp_dir().join(format!("trovato-b429-{}", Uuid::now_v7().simple()));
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
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// `trovato stage list`, `review` (human and `--json`), a stale `publish`
/// refused with the new review, a `publish` with one Overwrite, and
/// `discard`, against a scratch database.
#[test]
fn the_cli_reviews_publishes_and_discards() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b429_stage_cli").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate the scratch database");
        let url = db.url();
        let seed = seed(db.pool(), "b429cli").await;
        let machine: String =
            sqlx::query_scalar("SELECT machine_name FROM stage_config WHERE tag_id = $1")
                .bind(seed.stage)
                .fetch_one(db.pool())
                .await
                .unwrap();

        let ran = trovato(&url, &["stage", "list"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(ran.stdout.contains(&machine), "{}", ran.all());

        let ran = trovato(&url, &["stage", "review", &machine]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(ran.stdout.contains("B429 new"), "{}", ran.all());
        assert!(ran.stdout.contains("Overwrite"), "{}", ran.all());
        assert!(ran.stdout.contains(&seed.author_name), "{}", ran.all());

        let ran = trovato(&url, &["stage", "review", &machine, "--json"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        let review: serde_json::Value = serde_json::from_str(&ran.stdout).expect("JSON review");
        let first = review["fingerprint"].as_str().unwrap().to_string();

        // A Live edit makes it stale: refused, non zero, the new review shown.
        let later = chrono::Utc::now().timestamp() + 5;
        add_revision(
            db.pool(),
            seed.live1,
            seed.author,
            "B429 live one again",
            later,
        )
        .await;
        let ran = trovato(
            &url,
            &["stage", "publish", &machine, "--fingerprint", &first],
        )
        .await;
        assert_ne!(ran.code, Some(0), "{}", ran.all());
        assert!(
            ran.all().contains("B429 new"),
            "the new review is printed: {}",
            ran.all()
        );
        assert_eq!(
            stage_of(db.pool(), "item", seed.new_item).await,
            Some(seed.stage)
        );

        // Discard the missing target alias.
        let key = format!("url_alias:{}", seed.held_alias);
        let ran = trovato(&url, &["stage", "discard", &machine, &key]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert_eq!(
            stage_of(db.pool(), "url_alias", seed.held_alias).await,
            None
        );

        // Publish with one Overwrite.
        let overwrite = format!("item:{}", seed.live1);
        let ran = trovato(
            &url,
            &[
                "stage",
                "review",
                &machine,
                "--json",
                "--overwrite",
                &overwrite,
            ],
        )
        .await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        let review: serde_json::Value = serde_json::from_str(&ran.stdout).expect("JSON review");
        let fingerprint = review["fingerprint"].as_str().unwrap().to_string();
        let ran = trovato(
            &url,
            &[
                "stage",
                "publish",
                &machine,
                "--fingerprint",
                &fingerprint,
                "--overwrite",
                &overwrite,
            ],
        )
        .await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert_eq!(current_of(db.pool(), seed.live1).await, Some(seed.pending1));
        assert_eq!(
            stage_of(db.pool(), "item", seed.new_item).await,
            Some(LIVE_STAGE_ID)
        );
        assert_eq!(
            pending_of(db.pool(), seed.stage, seed.live2).await,
            Some(seed.pending2),
            "the cross stage conflict was not named: skipped"
        );
        let records: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish WHERE stage_id = $1")
                .bind(seed.stage)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(records, 1);
        let _ = seed.other;
        let _ = seed.live2;
        let _ = seed.other_pending2;
        let _ = seed.other_item;
    });
}
