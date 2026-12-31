#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Integration tests for StageService.
//!
//! Tests the stage publishing framework against a real database.
//! Uses the shared [`TestApp`] and [`run_test`] infrastructure to avoid
//! exhausting virtual memory and prevent cross-runtime connection staling.

use uuid::Uuid;

mod common;
use common::{run_test, shared_app};

use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::{ConflictResolution, ConflictType, PublishPhase, Resolution};

/// Clean up a test stage (category_tag cascades to stage_config).
async fn cleanup_stage(app: &common::TestApp, stage_id: Uuid) {
    sqlx::query("DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'")
        .bind(stage_id)
        .execute(&app.db)
        .await
        .ok();
}

/// Test that publishing 'live' stage fails with appropriate error.
#[test]
fn stage_publish_live_fails() {
    run_test(async {
        let app = shared_app().await;

        let result = app
            .stage()
            .publish(LIVE_STAGE_ID)
            .await
            .expect("publish should return result");

        assert!(!result.success, "publishing 'live' stage should fail");
        assert_eq!(result.failed_phase, Some(PublishPhase::Items));
        assert!(result.error_message.is_some());
    });
}

/// Test that publishing a stage with no changes succeeds with zero counts.
#[test]
fn stage_publish_empty_stage() {
    run_test(async {
        let app = shared_app().await;

        let stage_id = common::create_test_stage(app, "empty").await;

        let result = app
            .stage()
            .publish(stage_id)
            .await
            .expect("publish should succeed");

        assert!(result.success, "publishing empty stage should succeed");
        assert_eq!(result.items_published, 0);
        assert_eq!(result.items_deleted, 0);

        cleanup_stage(app, stage_id).await;
    });
}

/// Test publishing a stage with staged items moves them to live.
#[test]
fn stage_publish_moves_items_to_live() {
    run_test(async {
        let app = shared_app().await;

        let stage_id = common::create_test_stage(app, "pub").await;

        // Create a test item in the stage
        let item_id = Uuid::now_v7();
        let author_id = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();

        sqlx::query(
            r#"
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, item_group_id)
            VALUES ($1, NULL, 'page', 'Test Staged Item', $2, 1, $3, $3, 0, 0, '{}', $4, $1)
            "#,
        )
        .bind(item_id)
        .bind(author_id)
        .bind(now)
        .bind(stage_id)
        .execute(&app.db)
        .await
        .expect("failed to create test item");

        // Verify item is in the stage
        let staged_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE stage_id = $1")
            .bind(stage_id)
            .fetch_one(&app.db)
            .await
            .expect("failed to count");

        assert_eq!(staged_count, 1, "should have 1 staged item");

        // Publish the stage
        let result = app
            .stage()
            .publish(stage_id)
            .await
            .expect("publish should succeed");

        assert!(result.success, "publish should succeed");

        // Verify item was moved to live
        let live_item: Option<Uuid> = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(item_id)
            .fetch_optional(&app.db)
            .await
            .expect("failed to query");

        assert_eq!(
            live_item,
            Some(LIVE_STAGE_ID),
            "item should be in live stage"
        );

        // Clean up
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_id).await;
    });
}

/// Test that has_changes returns true when stage has items.
#[test]
fn stage_has_changes_with_items() {
    run_test(async {
        let app = shared_app().await;

        let stage_id = common::create_test_stage(app, "chg").await;

        // Initially should have no changes
        let has_changes = app
            .stage()
            .has_changes(stage_id)
            .await
            .expect("should check");
        assert!(!has_changes, "empty stage should have no changes");

        // Create a test item in the stage
        let item_id = Uuid::now_v7();
        let author_id = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();

        sqlx::query(
            r#"
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, item_group_id)
            VALUES ($1, NULL, 'page', 'Test Item', $2, 1, $3, $3, 0, 0, '{}', $4, $1)
            "#,
        )
        .bind(item_id)
        .bind(author_id)
        .bind(now)
        .bind(stage_id)
        .execute(&app.db)
        .await
        .expect("failed to create test item");

        // Now should have changes
        let has_changes = app
            .stage()
            .has_changes(stage_id)
            .await
            .expect("should check");
        assert!(has_changes, "stage with item should have changes");

        // Clean up
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_id).await;
    });
}

/// Test that has_changes returns true when stage has deletion records.
#[test]
fn stage_has_changes_with_deletions() {
    run_test(async {
        let app = shared_app().await;

        let stage_id = common::create_test_stage(app, "del").await;

        // Create a deletion record
        let item_id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();

        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', $2, $3)",
        )
        .bind(stage_id)
        .bind(item_id.to_string())
        .bind(now)
        .execute(&app.db)
        .await
        .expect("failed to create deletion record");

        // Should have changes due to deletion
        let has_changes = app
            .stage()
            .has_changes(stage_id)
            .await
            .expect("should check");
        assert!(has_changes, "stage with deletion should have changes");

        // Clean up
        sqlx::query("DELETE FROM stage_deletion WHERE stage_id = $1")
            .bind(stage_id)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_id).await;
    });
}

/// Test that live stage never has changes.
#[test]
fn stage_live_has_no_changes() {
    run_test(async {
        let app = shared_app().await;

        let has_changes = app
            .stage()
            .has_changes(LIVE_STAGE_ID)
            .await
            .expect("should check");
        assert!(!has_changes, "live stage should never report changes");
    });
}

/// Test that publish processes deletion records.
#[test]
fn stage_publish_processes_deletions() {
    run_test(async {
        let app = shared_app().await;

        let stage_id = common::create_test_stage(app, "pdel").await;

        // Create an item to be deleted (in live stage)
        let item_id = Uuid::now_v7();
        let author_id = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();

        sqlx::query(
            r#"
            INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, item_group_id)
            VALUES ($1, NULL, 'page', 'Item to Delete', $2, 1, $3, $3, 0, 0, '{}', $4, $1)
            "#,
        )
        .bind(item_id)
        .bind(author_id)
        .bind(now)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("failed to create test item");

        // Create a deletion record for this item
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', $2, $3)",
        )
        .bind(stage_id)
        .bind(item_id.to_string())
        .bind(now)
        .execute(&app.db)
        .await
        .expect("failed to create deletion record");

        // Publish the stage
        let result = app
            .stage()
            .publish(stage_id)
            .await
            .expect("publish should succeed");
        assert!(result.success);

        // Verify item was deleted
        let item_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE id = $1)")
                .bind(item_id)
                .fetch_one(&app.db)
                .await
                .expect("failed to check");

        assert!(!item_exists, "item should be deleted after publish");

        // Verify deletion record was cleaned up
        let deletion_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM stage_deletion WHERE stage_id = $1 AND entity_id = $2)",
        )
        .bind(stage_id)
        .bind(item_id.to_string())
        .fetch_one(&app.db)
        .await
        .expect("failed to check");

        assert!(
            !deletion_exists,
            "deletion record should be cleaned up after publish"
        );

        cleanup_stage(app, stage_id).await;
    });
}

/// Helper to create a test author user and return their ID.
async fn create_test_author(app: &common::TestApp) -> Uuid {
    let author_id = Uuid::now_v7();
    // Use full UUID to avoid collisions in parallel tests
    let username = format!("author_{}", author_id.simple());

    // Use INSERT without ON CONFLICT to get exact ID back
    sqlx::query(
        r#"
        INSERT INTO users (id, name, pass, mail, status)
        VALUES ($1, $2, 'test', $3, 1)
        "#,
    )
    .bind(author_id)
    .bind(&username)
    .bind(format!("{username}@test.com"))
    .execute(&app.db)
    .await
    .expect("failed to create author");

    author_id
}

// ============================================================================
// Conflict Detection Tests
// ============================================================================

/// Test that detect_conflicts returns empty list for empty stage.
#[test]
fn conflict_detection_empty_stage() {
    run_test(async {
        let app = shared_app().await;
        let stage_id = common::create_test_stage(app, "conf_empty").await;

        let conflicts = app
            .stage()
            .detect_conflicts(stage_id)
            .await
            .expect("detect should work");
        assert!(conflicts.is_empty(), "empty stage should have no conflicts");

        cleanup_stage(app, stage_id).await;
    });
}

/// Test that detect_conflicts returns empty for live stage.
#[test]
fn conflict_detection_live_stage() {
    run_test(async {
        let app = shared_app().await;

        let conflicts = app
            .stage()
            .detect_conflicts(LIVE_STAGE_ID)
            .await
            .expect("detect should work");
        assert!(conflicts.is_empty(), "live stage should have no conflicts");
    });
}

/// Test cross-stage conflict detection for config entities.
#[test]
fn conflict_detection_cross_stage_config() {
    run_test(async {
        let app = shared_app().await;

        let stage_a = common::create_test_stage(app, "conf_a").await;
        let stage_b = common::create_test_stage(app, "conf_b").await;

        // Create a shared config entity revision
        let revision_id_a = Uuid::now_v7();
        let revision_id_b = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let author_id = create_test_author(app).await;

        // Create config revisions for both stages pointing to same entity
        sqlx::query(
            r#"
            INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id)
            VALUES ($1, 'item_type', 'shared_type', '{}', $2, $3)
            "#,
        )
        .bind(revision_id_a)
        .bind(now)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("failed to create revision A");

        sqlx::query(
            r#"
            INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id)
            VALUES ($1, 'item_type', 'shared_type', '{}', $2, $3)
            "#,
        )
        .bind(revision_id_b)
        .bind(now + 1)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("failed to create revision B");

        // Associate both stages with the same entity
        sqlx::query(
            "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'shared_type', $2)",
        )
        .bind(stage_a)
        .bind(revision_id_a)
        .execute(&app.db)
        .await
        .expect("failed to create stage association A");

        sqlx::query(
            "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'shared_type', $2)",
        )
        .bind(stage_b)
        .bind(revision_id_b)
        .execute(&app.db)
        .await
        .expect("failed to create stage association B");

        // Detect conflicts for stage A
        let conflicts = app
            .stage()
            .detect_conflicts(stage_a)
            .await
            .expect("detect should work");

        assert_eq!(conflicts.len(), 1, "should detect 1 cross-stage conflict");
        assert_eq!(conflicts[0].entity_type, "item_type");
        assert_eq!(conflicts[0].entity_id, "shared_type");

        if let ConflictType::CrossStage { other_stages } = &conflicts[0].conflict_type {
            assert!(
                other_stages.contains(&stage_b),
                "should list stage_b as conflicting"
            );
        } else {
            panic!("expected CrossStage conflict type");
        }

        // Clean up
        sqlx::query("DELETE FROM config_stage_association WHERE stage_id IN ($1, $2)")
            .bind(stage_a)
            .bind(stage_b)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM config_revision WHERE id IN ($1, $2)")
            .bind(revision_id_a)
            .bind(revision_id_b)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_a).await;
        cleanup_stage(app, stage_b).await;
    });
}

/// Test publish_with_resolution cancels when conflicts exist and resolution is Cancel.
#[test]
fn publish_with_resolution_cancel_on_conflict() {
    run_test(async {
        let app = shared_app().await;

        let stage_a = common::create_test_stage(app, "res_a").await;
        let stage_b = common::create_test_stage(app, "res_b").await;

        // Set up cross-stage conflict (same as above)
        let revision_id_a = Uuid::now_v7();
        let revision_id_b = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let author_id = create_test_author(app).await;

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id) VALUES ($1, 'item_type', 'cancel_test', '{}', $2, $3)"#,
        )
        .bind(revision_id_a)
        .bind(now)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create rev A");

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id) VALUES ($1, 'item_type', 'cancel_test', '{}', $2, $3)"#,
        )
        .bind(revision_id_b)
        .bind(now + 1)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create rev B");

        sqlx::query("INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'cancel_test', $2)")
            .bind(stage_a)
            .bind(revision_id_a)
            .execute(&app.db)
            .await
            .expect("assoc A");

        sqlx::query("INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'cancel_test', $2)")
            .bind(stage_b)
            .bind(revision_id_b)
            .execute(&app.db)
            .await
            .expect("assoc B");

        // Try to publish with Cancel resolution
        let result = app
            .stage()
            .publish_with_resolution(stage_a, ConflictResolution::Cancel)
            .await
            .expect("publish should return result");

        assert!(
            !result.success,
            "publish should fail with Cancel resolution"
        );
        assert!(result.has_conflicts(), "should report conflicts");
        assert!(result.error_message.is_some());

        // Clean up
        sqlx::query("DELETE FROM config_stage_association WHERE stage_id IN ($1, $2)")
            .bind(stage_a)
            .bind(stage_b)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM config_revision WHERE id IN ($1, $2)")
            .bind(revision_id_a)
            .bind(revision_id_b)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_a).await;
        cleanup_stage(app, stage_b).await;
    });
}

/// Test publish_with_resolution proceeds when resolution is OverwriteAll.
#[test]
fn publish_with_resolution_overwrite_all() {
    run_test(async {
        let app = shared_app().await;

        let stage_a = common::create_test_stage(app, "ow_a").await;
        let stage_b = common::create_test_stage(app, "ow_b").await;

        // Set up cross-stage conflict
        let revision_id_a = Uuid::now_v7();
        let revision_id_b = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let author_id = create_test_author(app).await;

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id) VALUES ($1, 'item_type', 'overwrite_test', '{}', $2, $3)"#,
        )
        .bind(revision_id_a)
        .bind(now)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create rev A");

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id) VALUES ($1, 'item_type', 'overwrite_test', '{}', $2, $3)"#,
        )
        .bind(revision_id_b)
        .bind(now + 1)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create rev B");

        sqlx::query("INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'overwrite_test', $2)")
            .bind(stage_a)
            .bind(revision_id_a)
            .execute(&app.db)
            .await
            .expect("assoc A");

        sqlx::query("INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'overwrite_test', $2)")
            .bind(stage_b)
            .bind(revision_id_b)
            .execute(&app.db)
            .await
            .expect("assoc B");

        // Publish with OverwriteAll - should succeed despite conflicts
        let result = app
            .stage()
            .publish_with_resolution(stage_a, ConflictResolution::OverwriteAll)
            .await
            .expect("publish should return result");

        assert!(result.success, "publish should succeed with OverwriteAll");
        assert!(result.has_conflicts(), "should still report conflicts");

        // Clean up
        sqlx::query("DELETE FROM config_stage_association WHERE stage_id IN ($1, $2)")
            .bind(stage_a)
            .bind(stage_b)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM config_revision WHERE id IN ($1, $2)")
            .bind(revision_id_a)
            .bind(revision_id_b)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_a).await;
        cleanup_stage(app, stage_b).await;
    });
}

/// Test live-modified conflict detection for config entities.
/// Scenario: Config is staged at T1, then live is modified at T2 (T2 > T1).
#[test]
fn conflict_detection_live_modified_config() {
    run_test(async {
        let app = shared_app().await;

        let stage_id = common::create_test_stage(app, "lm").await;
        let author_id = create_test_author(app).await;

        // Create a staged revision at T1
        let staged_revision_id = Uuid::now_v7();
        let t1 = chrono::Utc::now().timestamp();

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id)
               VALUES ($1, 'item_type', 'live_mod_test', '{"version": "staged"}', $2, $3)"#,
        )
        .bind(staged_revision_id)
        .bind(t1)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create staged revision");

        sqlx::query(
            "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id)
             VALUES ($1, 'item_type', 'live_mod_test', $2)",
        )
        .bind(stage_id)
        .bind(staged_revision_id)
        .execute(&app.db)
        .await
        .expect("create stage association");

        // Create a NEWER live revision at T2 (simulating live was modified after staging)
        let live_revision_id = Uuid::now_v7();
        let t2 = t1 + 100; // 100 seconds later

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id)
               VALUES ($1, 'item_type', 'live_mod_test', '{"version": "live_updated"}', $2, $3)"#,
        )
        .bind(live_revision_id)
        .bind(t2)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create live revision");

        sqlx::query(
            "INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id)
             VALUES ($1, 'item_type', 'live_mod_test', $2)",
        )
        .bind(LIVE_STAGE_ID)
        .bind(live_revision_id)
        .execute(&app.db)
        .await
        .expect("create live association");

        // Detect conflicts - should find LiveModified conflict
        let conflicts = app
            .stage()
            .detect_conflicts(stage_id)
            .await
            .expect("detect should work");

        assert_eq!(conflicts.len(), 1, "should detect 1 live-modified conflict");
        assert_eq!(conflicts[0].entity_type, "item_type");
        assert_eq!(conflicts[0].entity_id, "live_mod_test");

        if let trovato_kernel::ConflictType::LiveModified {
            staged_at,
            live_changed,
        } = &conflicts[0].conflict_type
        {
            assert_eq!(*staged_at, t1, "staged_at should be T1");
            assert_eq!(*live_changed, t2, "live_changed should be T2");
        } else {
            panic!(
                "expected LiveModified conflict type, got {:?}",
                conflicts[0].conflict_type
            );
        }

        // Clean up
        sqlx::query("DELETE FROM config_stage_association WHERE entity_id = 'live_mod_test'")
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM config_revision WHERE entity_id = 'live_mod_test'")
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_id).await;
    });
}

/// Test has_changes detects staged config.
#[test]
fn stage_has_changes_with_config() {
    run_test(async {
        let app = shared_app().await;
        let stage_id = common::create_test_stage(app, "cfg_chg").await;

        // Initially no changes
        let has_changes = app.stage().has_changes(stage_id).await.expect("check");
        assert!(!has_changes, "empty stage should have no changes");

        // Add a config revision
        let revision_id = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        let author_id = create_test_author(app).await;

        sqlx::query(
            r#"INSERT INTO config_revision (id, entity_type, entity_id, data, created, author_id) VALUES ($1, 'item_type', 'has_changes_test', '{}', $2, $3)"#,
        )
        .bind(revision_id)
        .bind(now)
        .bind(author_id)
        .execute(&app.db)
        .await
        .expect("create rev");

        sqlx::query("INSERT INTO config_stage_association (stage_id, entity_type, entity_id, target_revision_id) VALUES ($1, 'item_type', 'has_changes_test', $2)")
            .bind(stage_id)
            .bind(revision_id)
            .execute(&app.db)
            .await
            .expect("assoc");

        // Now should have changes
        let has_changes = app.stage().has_changes(stage_id).await.expect("check");
        assert!(has_changes, "stage with config should have changes");

        // Clean up
        sqlx::query("DELETE FROM config_stage_association WHERE stage_id = $1")
            .bind(stage_id)
            .execute(&app.db)
            .await
            .ok();
        sqlx::query("DELETE FROM config_revision WHERE id = $1")
            .bind(revision_id)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, stage_id).await;
    });
}

// ============================================================================
// Publish as one plan (B400e): Skip means skip, item conflicts are reported,
// and a publish leaves no reference dangling on Live.
// ============================================================================

/// Insert an item row on `stage` in item group `group` (its own id when
/// `None`), created at `created` and changed at `changed`.
async fn insert_plan_item(
    app: &common::TestApp,
    stage: Uuid,
    author: Uuid,
    title: &str,
    created: i64,
    changed: i64,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        r#"
        INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, promote, sticky, fields, stage_id, item_group_id)
        VALUES ($1, NULL, 'page', $2, $3, 1, $4, $5, 0, 0, '{}', $6, $7)
        "#,
    )
    .bind(id)
    .bind(title)
    .bind(author)
    .bind(created)
    .bind(changed)
    .bind(stage)
    .bind(id)
    .execute(&app.db)
    .await
    .expect("failed to create plan test item");
    id
}

/// Insert a URL alias `alias` for `source` on `stage`.
async fn insert_plan_alias(app: &common::TestApp, stage: Uuid, source: &str, alias: &str) -> Uuid {
    let id = Uuid::now_v7();
    // Two items at one address on Live and a stage is a state no write makes
    // since an address is claimed (BG15x), but an upgraded site can hold it:
    // the upgrade keeps both rows and leaves the claim with the first holder.
    // The row is inserted so, the claim kept by whoever held it before.
    let mut tx = app.db.begin().await.expect("begin");
    let held: Vec<(Uuid, String, String, String, Uuid, Option<Uuid>)> = sqlx::query_as(
        "DELETE FROM item_unique WHERE item_type = '*' AND field = 'alias:en' \
         AND value_key = 'v:' || $1 \
         RETURNING tenant_id, item_type, field, value_key, item_id, stage_id",
    )
    .bind(alias)
    .fetch_all(&mut *tx)
    .await
    .expect("set the claim aside");
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created) VALUES ($1, $2, $3, 'en', $4, $5)",
    )
    .bind(id)
    .bind(source)
    .bind(alias)
    .bind(stage)
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut *tx)
    .await
    .expect("failed to create plan test alias");
    for (tenant, item_type, field, key, item, claim_stage) in held {
        sqlx::query(
            "DELETE FROM item_unique WHERE tenant_id = $1 AND item_type = $2 AND field = $3 \
             AND value_key = $4",
        )
        .bind(tenant)
        .bind(&item_type)
        .bind(&field)
        .bind(&key)
        .execute(&mut *tx)
        .await
        .expect("drop the new claim");
        sqlx::query(
            "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(tenant)
        .bind(&item_type)
        .bind(&field)
        .bind(&key)
        .bind(item)
        .bind(claim_stage)
        .execute(&mut *tx)
        .await
        .expect("put the first holder's claim back");
    }
    tx.commit().await.expect("commit");
    id
}

/// Insert a menu link to `path` in menu `menu` on `stage`.
async fn insert_plan_menu_link(app: &common::TestApp, stage: Uuid, menu: &str, path: &str) -> Uuid {
    common::defer_menu_cleanup(&app.db, menu);
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    common::menu_links::put(
        &app.db,
        &[common::menu_links::Link {
            id,
            stage_id: stage,
            created: now,
            changed: now,
            ..common::menu_links::Link::new(
                trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                menu,
                path,
                "Plan test link",
            )
        }],
    )
    .await;
    id
}

/// Remove what a plan test made: its items (and their queued search index
/// rows), aliases, menu links, deletion records, authors and stages.
async fn cleanup_plan_test(
    app: &common::TestApp,
    items: &[Uuid],
    aliases: &[&str],
    menus: &[&str],
    authors: &[Uuid],
    stages: &[Uuid],
) {
    sqlx::query("DELETE FROM url_alias WHERE alias = ANY($1)")
        .bind(aliases)
        .execute(&app.db)
        .await
        .ok();
    sqlx::query("DELETE FROM item WHERE kind = 7 AND menu_name = ANY($1)")
        .bind(menus)
        .execute(&app.db)
        .await
        .ok();
    sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
        .bind(items)
        .execute(&app.db)
        .await
        .ok();
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(items)
        .execute(&app.db)
        .await
        .ok();
    for stage in stages {
        sqlx::query("DELETE FROM stage_deletion WHERE stage_id = $1")
            .bind(stage)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, *stage).await;
    }
    sqlx::query("DELETE FROM users WHERE id = ANY($1)")
        .bind(authors)
        .execute(&app.db)
        .await
        .ok();
}

/// A per entity Skip on a conflicted alias keeps that alias off Live: Live's
/// own alias for the same path still points where it did, the skipped alias
/// stays on its stage, and the rest of the stage is published.
#[test]
fn publish_skip_on_a_conflicted_alias_leaves_live_alias_unchanged() {
    run_test(async {
        let app = shared_app().await;
        let stage_a = common::create_test_stage(app, "skip_a").await;
        let stage_b = common::create_test_stage(app, "skip_b").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();

        let live_item = insert_plan_item(app, LIVE_STAGE_ID, author, "Skip live", now, now).await;
        let staged_item = insert_plan_item(app, stage_a, author, "Skip staged", now, now).await;
        let other_item = insert_plan_item(app, stage_b, author, "Skip other", now, now).await;

        let path = format!("/b400e-skip-{}", Uuid::now_v7().simple());
        insert_plan_alias(app, LIVE_STAGE_ID, &format!("/item/{live_item}"), &path).await;
        insert_plan_alias(app, stage_a, &format!("/item/{staged_item}"), &path).await;
        insert_plan_alias(app, stage_b, &format!("/item/{other_item}"), &path).await;

        let mut per_entity = std::collections::HashMap::new();
        per_entity.insert(format!("url_alias:{path}"), Resolution::Skip);
        let result = app
            .stage()
            .publish_with_resolution(stage_a, ConflictResolution::PerEntity(per_entity))
            .await
            .expect("publish should return a result");

        assert!(
            result.success,
            "publish with the alias skipped should succeed: {:?}",
            result.error_message
        );
        assert!(
            result
                .conflicts
                .iter()
                .any(|c| c.entity_type == "url_alias" && c.entity_id == path),
            "the alias conflict should be reported: {:?}",
            result.conflicts
        );

        let live_sources: Vec<String> = sqlx::query_scalar(
            "SELECT source FROM url_alias WHERE alias = $1 AND stage_id = $2 ORDER BY source",
        )
        .bind(&path)
        .bind(LIVE_STAGE_ID)
        .fetch_all(&app.db)
        .await
        .expect("read Live aliases");
        assert_eq!(
            live_sources,
            vec![format!("/item/{live_item}")],
            "Live's alias should be unchanged"
        );

        let still_staged: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
                .bind(&path)
                .bind(stage_a)
                .fetch_one(&app.db)
                .await
                .expect("count staged aliases");
        assert_eq!(
            still_staged, 1,
            "the skipped alias should stay on its stage"
        );

        let item_stage: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(staged_item)
            .fetch_one(&app.db)
            .await
            .expect("read the staged item");
        assert_eq!(
            item_stage, LIVE_STAGE_ID,
            "the stage's item, which was not skipped, should be published"
        );

        cleanup_plan_test(
            app,
            &[live_item, staged_item, other_item],
            &[&path],
            &[],
            &[author],
            &[stage_a, stage_b],
        )
        .await;
    });
}

/// Record that `stage` deletes item `id`, at `deleted_at`, removed when the
/// test ends whatever it did.
async fn insert_plan_deletion(app: &common::TestApp, stage: Uuid, id: Uuid, deleted_at: i64) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query(
            "DELETE FROM stage_deletion WHERE stage_id = $1 AND entity_type = 'item' \
             AND entity_id = $2",
        )
        .bind(stage)
        .bind(id.to_string())
        .execute(&pool)
        .await
        .ok();
    });
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', $2, $3)",
    )
    .bind(stage)
    .bind(id.to_string())
    .bind(deleted_at)
    .execute(&app.db)
    .await
    .expect("record the deletion");
}

/// An item edited on Live after a stage recorded its deletion is a
/// `LiveModified` conflict on the item, and Cancel then writes nothing.
#[test]
fn an_item_edited_on_live_after_staging_is_a_live_modified_conflict() {
    run_test(async {
        let app = shared_app().await;
        let stage = common::create_test_stage(app, "item_lm").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();
        let (t0, t1, t2) = (now - 1000, now - 500, now - 100);

        let live_item = insert_plan_item(app, LIVE_STAGE_ID, author, "LM live", t0, t0).await;
        insert_plan_deletion(app, stage, live_item, t1).await;
        // The Live item is edited after the stage recorded its deletion.
        sqlx::query("UPDATE item SET changed = $1 WHERE id = $2")
            .bind(t2)
            .bind(live_item)
            .execute(&app.db)
            .await
            .expect("edit the Live item");

        let conflicts = app
            .stage()
            .detect_conflicts(stage)
            .await
            .expect("detect should work");
        let conflict = conflicts
            .iter()
            .find(|c| c.entity_type == "item" && c.entity_id == live_item.to_string())
            .unwrap_or_else(|| panic!("no item conflict reported: {conflicts:?}"));
        assert_eq!(
            conflict.conflict_type,
            ConflictType::LiveModified {
                staged_at: t1,
                live_changed: t2,
            }
        );

        let result = app
            .stage()
            .publish_with_resolution(stage, ConflictResolution::Cancel)
            .await
            .expect("publish should return a result");
        assert!(!result.success, "Cancel with a conflict should not publish");
        let item_stage: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(live_item)
            .fetch_one(&app.db)
            .await
            .expect("Cancel should leave the item in place");
        assert_eq!(
            item_stage, LIVE_STAGE_ID,
            "Cancel should leave the item on Live"
        );

        cleanup_plan_test(app, &[live_item], &[], &[], &[author], &[stage]).await;
    });
}

/// The same item changed by two stages (here, both delete it) is a
/// `CrossStage` conflict naming the other stage.
#[test]
fn an_item_staged_in_two_stages_is_a_cross_stage_conflict() {
    run_test(async {
        let app = shared_app().await;
        let stage_a = common::create_test_stage(app, "item_xa").await;
        let stage_b = common::create_test_stage(app, "item_xb").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();

        let live_item = insert_plan_item(app, LIVE_STAGE_ID, author, "X", now - 10, now - 10).await;
        insert_plan_deletion(app, stage_a, live_item, now).await;
        insert_plan_deletion(app, stage_b, live_item, now).await;

        let conflicts = app
            .stage()
            .detect_conflicts(stage_a)
            .await
            .expect("detect should work");
        let conflict = conflicts
            .iter()
            .find(|c| c.entity_type == "item" && c.entity_id == live_item.to_string())
            .unwrap_or_else(|| panic!("no item conflict reported: {conflicts:?}"));
        match &conflict.conflict_type {
            ConflictType::CrossStage { other_stages } => assert_eq!(
                other_stages,
                &vec![stage_b],
                "the conflict should name the other stage"
            ),
            other => panic!("expected CrossStage, got {other:?}"),
        }

        cleanup_plan_test(app, &[live_item], &[], &[], &[author], &[stage_a, stage_b]).await;
    });
}

/// Publishing a stage that deletes a Live item removes what pointed at it on
/// Live, as deleting a Live item directly does (`Item::delete_in`): its URL
/// aliases, and the menu links to its `/item/{id}` path or to those aliases.
#[test]
fn publishing_an_item_deletion_removes_live_references_to_it() {
    run_test(async {
        let app = shared_app().await;
        let stage = common::create_test_stage(app, "del_refs").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();
        let menu = format!("b400e_{}", &Uuid::now_v7().simple().to_string()[20..]);

        let doomed = insert_plan_item(app, LIVE_STAGE_ID, author, "Doomed", now, now).await;
        let source = format!("/item/{doomed}");
        let path = format!("/b400e-doomed-{}", Uuid::now_v7().simple());
        insert_plan_alias(app, LIVE_STAGE_ID, &source, &path).await;
        insert_plan_menu_link(app, LIVE_STAGE_ID, &menu, &source).await;
        insert_plan_menu_link(app, LIVE_STAGE_ID, &menu, &path).await;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', $2, $3)",
        )
        .bind(stage)
        .bind(doomed.to_string())
        .bind(now)
        .execute(&app.db)
        .await
        .expect("record the deletion");

        let result = app
            .stage()
            .publish(stage)
            .await
            .expect("publish should return a result");
        assert!(result.success, "publish failed: {:?}", result.error_message);
        assert_eq!(result.items_deleted, 1);

        let item_left: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE id = $1)")
            .bind(doomed)
            .fetch_one(&app.db)
            .await
            .expect("check the item");
        assert!(!item_left, "the item should be deleted");

        let aliases_left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE source = $1 OR alias = $2")
                .bind(&source)
                .bind(&path)
                .fetch_one(&app.db)
                .await
                .expect("count aliases");
        assert_eq!(aliases_left, 0, "no alias should point at the deleted item");

        let links_left: i64 = sqlx::query_scalar(common::menu_links::sql(
            "SELECT COUNT(*) FROM {links} l WHERE menu_name = $1",
        ))
        .bind(&menu)
        .fetch_one(&app.db)
        .await
        .expect("count menu links");
        assert_eq!(
            links_left, 0,
            "no menu link should point at the deleted item or its alias"
        );

        cleanup_plan_test(app, &[doomed], &[&path], &[&menu], &[author], &[stage]).await;
    });
}

/// A staged alias whose item stays on another stage is not moved to Live,
/// where it would point at nothing: it stays on its stage and is reported.
#[test]
fn a_staged_alias_to_an_item_on_another_stage_is_held_back() {
    run_test(async {
        let app = shared_app().await;
        let stage_a = common::create_test_stage(app, "hold_a").await;
        let stage_b = common::create_test_stage(app, "hold_b").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();

        let elsewhere = insert_plan_item(app, stage_b, author, "Elsewhere", now, now).await;
        let path = format!("/b400e-held-{}", Uuid::now_v7().simple());
        insert_plan_alias(app, stage_a, &format!("/item/{elsewhere}"), &path).await;

        let result = app
            .stage()
            .publish(stage_a)
            .await
            .expect("publish should return a result");
        assert!(result.success, "publish failed: {:?}", result.error_message);
        assert!(
            result
                .conflicts
                .iter()
                .any(|c| c.entity_type == "url_alias" && c.entity_id == path),
            "the held alias should be reported: {:?}",
            result.conflicts
        );

        let on_live: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
                .bind(&path)
                .bind(LIVE_STAGE_ID)
                .fetch_one(&app.db)
                .await
                .expect("count Live aliases");
        assert_eq!(on_live, 0, "the alias should not reach Live");
        let on_stage: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
                .bind(&path)
                .bind(stage_a)
                .fetch_one(&app.db)
                .await
                .expect("count staged aliases");
        assert_eq!(on_stage, 1, "the alias should stay on its stage");

        cleanup_plan_test(
            app,
            &[elsewhere],
            &[&path],
            &[],
            &[author],
            &[stage_a, stage_b],
        )
        .await;
    });
}

/// Remove what a test made, clearing the search index queue last: deleting a
/// published Live item queues it again (the `item` delete trigger).
async fn cleanup_after_publish(
    app: &common::TestApp,
    items: &[Uuid],
    aliases: &[&str],
    menus: &[&str],
    authors: &[Uuid],
    stages: &[Uuid],
) {
    sqlx::query("DELETE FROM url_alias WHERE alias = ANY($1)")
        .bind(aliases)
        .execute(&app.db)
        .await
        .ok();
    sqlx::query("DELETE FROM item WHERE kind = 7 AND menu_name = ANY($1)")
        .bind(menus)
        .execute(&app.db)
        .await
        .ok();
    sqlx::query("DELETE FROM item WHERE id = ANY($1)")
        .bind(items)
        .execute(&app.db)
        .await
        .ok();
    sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
        .bind(items)
        .execute(&app.db)
        .await
        .ok();
    for stage in stages {
        sqlx::query("DELETE FROM stage_deletion WHERE stage_id = $1")
            .bind(stage)
            .execute(&app.db)
            .await
            .ok();
        cleanup_stage(app, *stage).await;
    }
    sqlx::query("DELETE FROM users WHERE id = ANY($1)")
        .bind(authors)
        .execute(&app.db)
        .await
        .ok();
}

/// A deletion record of an item that is not a UUID fails the publish and
/// stays recorded, rather than being dropped unapplied.
#[test]
fn a_malformed_item_deletion_fails_the_publish_and_stays_recorded() {
    run_test(async {
        let app = shared_app().await;
        let stage = common::create_test_stage(app, "bad_del").await;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', 'not-a-uuid', 1)",
        )
        .bind(stage)
        .execute(&app.db)
        .await
        .expect("record the deletion");

        let result = app.stage().publish(stage).await;
        let error = format!("{:#}", result.expect_err("the publish should fail"));
        assert!(error.contains("not-a-uuid"), "{error}");
        let kept: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stage_deletion WHERE stage_id = $1")
                .bind(stage)
                .fetch_one(&app.db)
                .await
                .expect("count records");
        assert_eq!(kept, 1, "the record should stay");

        cleanup_after_publish(app, &[], &[], &[], &[], &[stage]).await;
    });
}

/// A staged alias the editor skips does not stop the publish that deletes the
/// item it points at. Since an item's addresses are its own (BG15x:
/// `url_alias.item_id` references the item, `ON DELETE CASCADE`), the alias
/// goes with its item; the other stage's alias at the same path stays.
#[test]
fn a_skipped_alias_to_a_deleted_item_stays_on_its_stage() {
    run_test(async {
        let app = shared_app().await;
        let stage_a = common::create_test_stage(app, "skdel_a").await;
        let stage_b = common::create_test_stage(app, "skdel_b").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();
        let doomed =
            insert_plan_item(app, LIVE_STAGE_ID, author, "Doomed", now - 10, now - 10).await;
        let other = insert_plan_item(app, stage_b, author, "Other", now, now).await;
        let path = format!("/b400e-skdel-{}", Uuid::now_v7().simple());
        insert_plan_alias(app, stage_a, &format!("/item/{doomed}"), &path).await;
        insert_plan_alias(app, stage_b, &format!("/item/{other}"), &path).await;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) VALUES ($1, 'item', $2, $3)",
        )
        .bind(stage_a)
        .bind(doomed.to_string())
        .bind(now)
        .execute(&app.db)
        .await
        .expect("record the deletion");

        let mut per_entity = std::collections::HashMap::new();
        per_entity.insert(format!("url_alias:{path}"), Resolution::Skip);
        let result = app
            .stage()
            .publish_with_resolution(stage_a, ConflictResolution::PerEntity(per_entity))
            .await
            .expect("publish should return a result");
        assert!(result.success, "publish failed: {:?}", result.error_message);
        assert_eq!(result.items_deleted, 1);

        let on_stage: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
                .bind(&path)
                .bind(stage_a)
                .fetch_one(&app.db)
                .await
                .expect("count staged aliases");
        assert_eq!(on_stage, 0, "the skipped alias went with its item");
        let elsewhere: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
                .bind(&path)
                .bind(stage_b)
                .fetch_one(&app.db)
                .await
                .expect("count the other stage's aliases");
        assert_eq!(elsewhere, 1, "the other stage's alias stays");

        cleanup_after_publish(
            app,
            &[doomed, other],
            &[&path],
            &[],
            &[author],
            &[stage_a, stage_b],
        )
        .await;
    });
}

/// A staged menu link under a staged parent that is held back stays with its
/// parent rather than reaching Live under a link that is not there.
#[test]
fn a_child_menu_link_stays_on_the_stage_with_its_held_parent() {
    run_test(async {
        let app = shared_app().await;
        let stage_a = common::create_test_stage(app, "menu_a").await;
        let stage_b = common::create_test_stage(app, "menu_b").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();
        let menu = format!("b400e_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let elsewhere = insert_plan_item(app, stage_b, author, "Elsewhere", now, now).await;
        let parent =
            insert_plan_menu_link(app, stage_a, &menu, &format!("/item/{elsewhere}")).await;
        let child = insert_plan_menu_link(app, stage_a, &menu, "/contact").await;
        common::menu_links::hang(&app.db, child, Some(parent))
            .await
            .expect("nest the child");

        let result = app
            .stage()
            .publish(stage_a)
            .await
            .expect("publish should return a result");
        assert!(result.success, "publish failed: {:?}", result.error_message);
        assert!(
            result
                .conflicts
                .iter()
                .any(|c| c.entity_type == "menu_link" && c.entity_id == child.to_string()),
            "the child should be reported: {:?}",
            result.conflicts
        );
        let stages: Vec<Uuid> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT stage_id FROM {links} l WHERE menu_name = $1",
        ))
        .bind(&menu)
        .fetch_all(&app.db)
        .await
        .expect("read the links");
        assert_eq!(
            stages,
            vec![stage_a, stage_a],
            "both links stay on the stage"
        );

        cleanup_after_publish(
            app,
            &[elsewhere],
            &[],
            &[&menu],
            &[author],
            &[stage_a, stage_b],
        )
        .await;
    });
}

/// A staged alias whose source names an item on another stage in upper case
/// is a reference to it too, and is held back.
#[test]
fn an_upper_case_alias_to_an_item_on_another_stage_is_held_back() {
    run_test(async {
        let app = shared_app().await;
        let stage_a = common::create_test_stage(app, "upper_a").await;
        let stage_b = common::create_test_stage(app, "upper_b").await;
        let author = create_test_author(app).await;
        let now = chrono::Utc::now().timestamp();
        let elsewhere = insert_plan_item(app, stage_b, author, "Elsewhere", now, now).await;
        let path = format!("/b400e-upper-{}", Uuid::now_v7().simple());
        let source = format!("/item/{}", elsewhere.to_string().to_uppercase());
        insert_plan_alias(app, stage_a, &source, &path).await;

        let result = app
            .stage()
            .publish(stage_a)
            .await
            .expect("publish should return a result");
        assert!(result.success, "publish failed: {:?}", result.error_message);
        let on_live: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
                .bind(&path)
                .bind(LIVE_STAGE_ID)
                .fetch_one(&app.db)
                .await
                .expect("count Live aliases");
        assert_eq!(on_live, 0, "the alias should not reach Live");

        cleanup_after_publish(
            app,
            &[elsewhere],
            &[&path],
            &[],
            &[author],
            &[stage_a, stage_b],
        )
        .await;
    });
}
