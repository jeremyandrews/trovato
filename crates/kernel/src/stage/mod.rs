//! Stage publishing framework with ordered phases and conflict detection.
//!
//! This module provides the infrastructure for atomic, ordered stage publishing.
//! When a stage is published, changes are applied in a specific order to ensure
//! dependencies are satisfied:
//!
//! 1. **Config Types/Fields**: Item type definitions (nothing depends on these)
//! 2. **Categories**: Categories referenced by content items
//! 3. **Items**: Content items (depend on types and categories)
//! 4. **Dependents**: Menus, aliases, etc. (reference content)
//!
//! A publish is decided by one pure function, [`plan::plan_publish`], from a
//! snapshot of what the stage and Live hold ([`plan::PublishSnapshot`]) to an
//! ordered list of writes or a cancel ([`plan::PublishPlan`]). `execute.rs`
//! loads the snapshot inside the publish transaction and carries the steps out
//! in that same transaction; it writes nothing the plan does not name. If any
//! step fails, the entire transaction rolls back.
//!
//! ## Conflict Detection
//!
//! The plan reports, before any write:
//! - **Cross-stage conflicts**: another stage has the same config entity, the
//!   same alias path and language, or a copy (or deletion) of the same logical
//!   item (`item_group_id`).
//! - **Live-modified conflicts**: the Live config revision, or the Live copy of
//!   an item, changed after the stage's version was made (or after the stage
//!   recorded its deletion).
//! - **Missing targets**: a staged alias or menu link whose item will not be
//!   on Live; it stays on the stage whatever the resolution.
//!
//! The publisher resolves them with Skip (the entity and what depends on it
//! stay where they are), Overwrite (publish it; the last publish wins) or
//! Cancel (publish nothing if there is any conflict). A resolution that names
//! some conflicts skips every one it does not name.
//!
//! ## Review, then publish what was reviewed
//!
//! [`StageService::review`] reads, without locks, what a publish with a given
//! resolution would change ([`review::StageReview`]), with a fingerprint of
//! the snapshot and plan. [`StageService::publish_reviewed`] recomputes that
//! fingerprint from the locked snapshot inside the publish transaction and
//! publishes only when it matches ([`review::StaleReview`] otherwise), then
//! writes a `stage_publish` record in the same transaction.
//! [`StageService::discard`] removes one entry from the stage, never touching
//! Live.

use anyhow::{Context, Result};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::HashMap;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::cache::CacheLayer;
use crate::models::stage::{CreateStage, LIVE_STAGE_ID, Stage, UpdateStage};

mod execute;
mod service;
pub mod plan;
pub mod review;

/// Identifies which publish phase is executing. Phases run in declaration
/// order, which is also their `Ord` order.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PublishPhase {
    /// Phase 1: Content types and field definitions.
    ConfigTypes,
    /// Phase 2: Categories (vocabularies and terms).
    Categories,
    /// Phase 3: Content items.
    Items,
    /// Phase 4: Dependents (menus, aliases, etc.).
    Dependents,
}

impl std::fmt::Display for PublishPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PublishPhase::ConfigTypes => write!(f, "config_types"),
            PublishPhase::Categories => write!(f, "categories"),
            PublishPhase::Items => write!(f, "items"),
            PublishPhase::Dependents => write!(f, "dependents"),
        }
    }
}

/// Type of conflict detected during publish preparation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConflictType {
    /// Another stage has changes to the same entity.
    CrossStage {
        /// The other stage(s) that have changes.
        other_stages: Vec<Uuid>,
    },
    /// The live version was modified after this entity was staged.
    LiveModified {
        /// When the entity was staged (Unix timestamp).
        staged_at: i64,
        /// When the live version was last modified (Unix timestamp).
        live_changed: i64,
    },
    /// A staged alias or menu link points at something that will not be on
    /// Live after the publish (an item on another stage, or nowhere, or an
    /// alias held back itself). It stays on its stage, whatever the
    /// resolution, so Live never gets a reference to nothing.
    MissingTarget {
        /// The path it points at.
        target: String,
    },
}

impl std::fmt::Display for ConflictType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConflictType::CrossStage { other_stages } => {
                let stages: Vec<String> = other_stages.iter().map(ToString::to_string).collect();
                write!(f, "also modified in: {}", stages.join(", "))
            }
            ConflictType::LiveModified {
                staged_at,
                live_changed,
            } => {
                write!(
                    f,
                    "live was modified (at {live_changed}) after staging (at {staged_at})"
                )
            }
            ConflictType::MissingTarget { target } => {
                write!(
                    f,
                    "points at {target}, which will not be on live; held on the stage"
                )
            }
        }
    }
}

/// Information about a single conflict.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConflictInfo {
    /// Entity type (e.g., "item", "item_type", "category").
    pub entity_type: String,
    /// Entity ID.
    pub entity_id: String,
    /// Human-readable label for the entity.
    pub label: Option<String>,
    /// Type of conflict detected.
    pub conflict_type: ConflictType,
}

impl ConflictInfo {
    /// Create a new conflict info.
    pub fn new(
        entity_type: impl Into<String>,
        entity_id: impl Into<String>,
        conflict_type: ConflictType,
    ) -> Self {
        Self {
            entity_type: entity_type.into(),
            entity_id: entity_id.into(),
            label: None,
            conflict_type,
        }
    }

    /// Set a human-readable label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

/// Resolution choice for a single conflicted entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Overwrite - publish anyway (Last Publish Wins).
    Overwrite,
    /// Skip - don't publish this entity, continue with others.
    Skip,
}

/// How to resolve conflicts during publish.
///
/// Skip leaves a conflicted entity, and everything that depends on it, where
/// it is; Overwrite publishes it (the last publish wins); Cancel publishes
/// nothing when there is any conflict. A `PerEntity` map that does not name a
/// conflicted entity skips it: Skip is the default wherever a resolution
/// names some conflicts, so nothing on Live is overwritten without an
/// explicit choice.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    /// Abort entire publish operation.
    #[default]
    Cancel,
    /// Skip all conflicting entities, publish the rest.
    SkipAll,
    /// Overwrite all conflicts (Last Publish Wins).
    OverwriteAll,
    /// Per-entity decisions (key: "entity_type:entity_id").
    PerEntity(HashMap<String, Resolution>),
}

impl ConflictResolution {
    /// Get the resolution for a specific entity.
    pub fn resolution_for(&self, entity_type: &str, entity_id: &str) -> Option<Resolution> {
        match self {
            ConflictResolution::Cancel => None,
            ConflictResolution::SkipAll => Some(Resolution::Skip),
            ConflictResolution::OverwriteAll => Some(Resolution::Overwrite),
            ConflictResolution::PerEntity(map) => {
                let key = format!("{entity_type}:{entity_id}");
                Some(map.get(&key).copied().unwrap_or(Resolution::Skip))
            }
        }
    }
}

/// Result of a stage publish operation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PublishResult {
    /// Whether the publish succeeded.
    pub success: bool,
    /// The stage that was published.
    pub stage_id: Uuid,
    /// Number of items published (moved to live).
    pub items_published: i64,
    /// Number of items deleted (from deletion records).
    pub items_deleted: i64,
    /// Number of config entities published.
    pub config_published: i64,
    /// Number of dependent entities published (aliases, menu links).
    pub dependents_published: i64,
    /// Conflicts detected (if any).
    pub conflicts: Vec<ConflictInfo>,
    /// If failed, which phase failed.
    pub failed_phase: Option<PublishPhase>,
    /// Error message if failed.
    pub error_message: Option<String>,
}

impl PublishResult {
    /// Create a successful result.
    pub fn success(stage_id: Uuid, items_published: i64, items_deleted: i64) -> Self {
        Self {
            success: true,
            stage_id,
            items_published,
            items_deleted,
            config_published: 0,
            dependents_published: 0,
            conflicts: Vec::new(),
            failed_phase: None,
            error_message: None,
        }
    }

    /// Create a successful result with conflicts.
    pub fn success_with_conflicts(
        stage_id: Uuid,
        items_published: i64,
        items_deleted: i64,
        conflicts: Vec<ConflictInfo>,
    ) -> Self {
        Self {
            success: true,
            stage_id,
            items_published,
            items_deleted,
            config_published: 0,
            dependents_published: 0,
            conflicts,
            failed_phase: None,
            error_message: None,
        }
    }

    /// Create a cancelled result due to conflicts.
    pub fn cancelled(stage_id: Uuid, conflicts: Vec<ConflictInfo>) -> Self {
        Self {
            success: false,
            stage_id,
            items_published: 0,
            items_deleted: 0,
            config_published: 0,
            dependents_published: 0,
            conflicts,
            failed_phase: None,
            error_message: Some("Publish cancelled due to conflicts".to_string()),
        }
    }

    /// Create a failed result.
    pub fn failure(stage_id: Uuid, phase: PublishPhase, error: String) -> Self {
        Self {
            success: false,
            stage_id,
            items_published: 0,
            items_deleted: 0,
            config_published: 0,
            dependents_published: 0,
            conflicts: Vec::new(),
            failed_phase: Some(phase),
            error_message: Some(error),
        }
    }

    /// Check if there were any conflicts.
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }
}

/// Phase callbacks for custom publish logic (post-MVP).
///
/// Each phase receives a mutable transaction reference and can perform
/// database operations. If any callback returns an error, the entire
/// transaction is rolled back.
///
/// In v1.0, this struct is not used - StageService::publish() handles
/// phases directly. Post-MVP, this will enable custom phase logic.
/// A boxed closure that runs a publish phase inside a transaction.
type PublishPhaseFn<'a> = Box<dyn FnMut(&mut Transaction<'_, Postgres>) -> Result<()> + Send + 'a>;

#[allow(dead_code)]
pub struct PublishPhases<'a> {
    /// Phase 1: Publish config types (no-op in v1.0).
    pub config_types: PublishPhaseFn<'a>,
    /// Phase 2: Publish categories (no-op in v1.0).
    pub categories: PublishPhaseFn<'a>,
    /// Phase 3: Publish items (active in v1.0).
    pub items: PublishPhaseFn<'a>,
    /// Phase 4: Publish dependents (no-op in v1.0).
    pub dependents: PublishPhaseFn<'a>,
}

impl<'a> PublishPhases<'a> {
    /// Create default phases with no-op placeholders.
    ///
    /// The items phase must be provided separately via `with_items()`.
    pub fn new() -> Self {
        Self {
            config_types: Box::new(|_tx| {
                debug!("config_types phase: no-op (v1.0)");
                Ok(())
            }),
            categories: Box::new(|_tx| {
                debug!("categories phase: no-op (v1.0)");
                Ok(())
            }),
            items: Box::new(|_tx| {
                debug!("items phase: default no-op");
                Ok(())
            }),
            dependents: Box::new(|_tx| {
                debug!("dependents phase: no-op (v1.0)");
                Ok(())
            }),
        }
    }

    /// Set the items phase callback.
    pub fn with_items<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut Transaction<'_, Postgres>) -> Result<()> + Send + 'a,
    {
        self.items = Box::new(f);
        self
    }

    /// Set the config_types phase callback (post-MVP).
    #[allow(dead_code)]
    pub fn with_config_types<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut Transaction<'_, Postgres>) -> Result<()> + Send + 'a,
    {
        self.config_types = Box::new(f);
        self
    }

    /// Set the categories phase callback (post-MVP).
    #[allow(dead_code)]
    pub fn with_categories<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut Transaction<'_, Postgres>) -> Result<()> + Send + 'a,
    {
        self.categories = Box::new(f);
        self
    }

    /// Set the dependents phase callback (post-MVP).
    #[allow(dead_code)]
    pub fn with_dependents<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut Transaction<'_, Postgres>) -> Result<()> + Send + 'a,
    {
        self.dependents = Box::new(f);
        self
    }
}

impl Default for PublishPhases<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Stage service for managing content stages.
#[derive(Clone)]
pub struct StageService {
    pool: PgPool,
    cache: CacheLayer,
    audit: crate::services::audit::AuditTrail,
}

impl StageService {
    /// Create a new stage service.
    pub fn new(pool: PgPool, cache: CacheLayer) -> Self {
        Self {
            pool,
            cache,
            audit: crate::services::audit::AuditTrail::disabled(),
        }
    }

    /// Record stage writes through `audit`.
    #[must_use]
    pub fn with_audit_trail(mut self, audit: crate::services::audit::AuditTrail) -> Self {
        self.audit = audit;
        self
    }

    /// Record one stage write in the audit log.
    async fn audit_stage(&self, action: &str, stage: &Stage) {
        self.audit
            .record(
                action,
                "stage",
                stage.id,
                None,
                serde_json::json!({ "machine_name": stage.machine_name, "label": stage.label }),
            )
            .await;
    }

    /// Publish a stage to live using default phases.
    ///
    /// This is the primary entry point for stage publishing.
    /// Delegates to [`Self::publish_with_resolution`] with [`ConflictResolution::OverwriteAll`].
    pub async fn publish(&self, stage_id: Uuid) -> Result<PublishResult> {
        self.publish_with_resolution(stage_id, ConflictResolution::OverwriteAll)
            .await
    }

    // ── Stage management ──

    /// Create a new stage.
    ///
    /// Stage writes go through here, not the model, so that what a write must
    /// also do has one place to live. Today that is all in the model: it bumps
    /// the categories cache generation, and the stage reads every item access
    /// decision makes are not cached (`ItemService::stage_view`), so a
    /// visibility change holds on the next request. The kernel defines no
    /// stage taps.
    pub async fn create_stage(&self, input: CreateStage) -> Result<Stage> {
        let stage = Stage::create(&self.pool, input).await?;
        self.audit_stage("create", &stage).await;
        Ok(stage)
    }

    /// Update a stage. `None` when there is no such stage; the model's
    /// refusals (the live stage staying public, the last default staying set)
    /// are errors whose message is meant for the operator.
    pub async fn update_stage(&self, id: Uuid, input: UpdateStage) -> Result<Option<Stage>> {
        let stage = Stage::update(&self.pool, id, input).await?;
        if let Some(stage) = &stage {
            self.audit_stage("update", stage).await;
        }
        Ok(stage)
    }

    /// Delete a stage. `false` when there is no such stage; a stage that may
    /// not go (live, the default, one with content) is an error naming why.
    pub async fn delete_stage(&self, id: Uuid) -> Result<bool> {
        let deleted = Stage::delete(&self.pool, id).await?;
        if deleted {
            self.audit
                .record("delete", "stage", id, None, serde_json::json!({}))
                .await;
        }
        Ok(deleted)
    }

    /// Get a stage by UUID.
    pub async fn get_stage(&self, id: Uuid) -> Result<Option<Stage>> {
        Stage::find_by_id(&self.pool, id).await
    }

    /// Get a stage by machine name.
    pub async fn get_stage_by_machine_name(&self, machine_name: &str) -> Result<Option<Stage>> {
        Stage::find_by_machine_name(&self.pool, machine_name).await
    }

    /// List all stages.
    pub async fn list_stages(&self) -> Result<Vec<Stage>> {
        Stage::list_all(&self.pool).await
    }

    /// Check if a stage has any pending changes.
    pub async fn has_changes(&self, stage_id: Uuid) -> Result<bool> {
        if stage_id == LIVE_STAGE_ID {
            return Ok(false);
        }

        // Check for staged items
        let item_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE stage_id = $1")
            .bind(stage_id)
            .fetch_one(&self.pool)
            .await
            .context("failed to count staged items")?;

        if item_count > 0 {
            return Ok(true);
        }

        // Check for staged config
        let config_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM config_stage_association WHERE stage_id = $1")
                .bind(stage_id)
                .fetch_one(&self.pool)
                .await
                .context("failed to count staged config")?;

        if config_count > 0 {
            return Ok(true);
        }

        // Check for pending deletions
        let deletion_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stage_deletion WHERE stage_id = $1")
                .bind(stage_id)
                .fetch_one(&self.pool)
                .await
                .context("failed to count deletions")?;

        Ok(deletion_count > 0)
    }

    /// Detect conflicts before publishing a stage.
    ///
    /// Returns a list of conflicts found. Empty list means no conflicts. They
    /// are the conflicts [`plan::plan_publish`] reports for the stage as it is
    /// now, read by the same loader and decided by the same function a publish
    /// uses. A publish loads its own snapshot later, so a change in between
    /// (a Live edit, another stage) shows in the publish's own conflicts.
    pub async fn detect_conflicts(&self, stage_id: Uuid) -> Result<Vec<ConflictInfo>> {
        if stage_id == LIVE_STAGE_ID {
            return Ok(Vec::new());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start conflict detection")?;
        let snapshot = execute::load_snapshot(&mut tx, stage_id, LIVE_STAGE_ID, false).await?;
        tx.rollback()
            .await
            .context("failed to end conflict detection")?;
        let plan = plan::plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        Ok(plan.conflicts().to_vec())
    }

    /// Publish a stage with explicit conflict resolution.
    ///
    /// If conflicts are detected and resolution is Cancel, the publish is aborted.
    /// Otherwise, entities are published according to the resolution strategy.
    pub async fn publish_with_resolution(
        &self,
        stage_id: Uuid,
        resolution: ConflictResolution,
    ) -> Result<PublishResult> {
        // A publish moves every blog's content on the stage at once, so in
        // `host` mode it runs from the network host only, never from one
        // blog's host (hosted tenancy part 2: fail closed until publishing
        // is scoped per blog).
        if crate::tenant_scope::on_blog_host() {
            anyhow::bail!("stage publishing runs from the network host only");
        }
        let result = self.publish_resolved(stage_id, resolution.clone()).await?;
        if result.success {
            self.audit_publish(&result, &resolution, None, None).await;
        }
        Ok(result)
    }

    /// [`Self::publish_with_resolution`] without the audit row.
    async fn publish_resolved(
        &self,
        stage_id: Uuid,
        resolution: ConflictResolution,
    ) -> Result<PublishResult> {
        if stage_id == LIVE_STAGE_ID {
            return Ok(PublishResult::failure(
                stage_id,
                PublishPhase::Items,
                "Cannot publish 'live' stage to itself".to_string(),
            ));
        }
        self.publish_to_target(stage_id, LIVE_STAGE_ID, resolution)
            .await
    }

    /// Publish stage `source` onto stage `target` (Live, for a stage publish):
    /// load the snapshot inside one transaction, with the rows the publish
    /// writes locked, ask [`plan::plan_publish`] for the plan, and carry out
    /// its steps in order. Nothing is written that the plan does not name.
    async fn publish_to_target(
        &self,
        source: Uuid,
        target: Uuid,
        resolution: ConflictResolution,
    ) -> Result<PublishResult> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start transaction")?;

        let snapshot = execute::load_snapshot(&mut tx, source, target, true).await?;
        let (conflicts, steps) = match plan::plan_publish(&snapshot, &resolution) {
            plan::PublishPlan::Cancelled { conflicts } => {
                tx.rollback()
                    .await
                    .context("failed to roll back a cancelled publish")?;
                info!(
                    stage_id = %source,
                    conflict_count = %conflicts.len(),
                    "publish cancelled on conflicts"
                );
                return Ok(PublishResult::cancelled(source, conflicts));
            }
            plan::PublishPlan::Writes { conflicts, steps } => (conflicts, steps),
        };

        info!(
            stage_id = %source,
            conflicts = %conflicts.len(),
            steps = %steps.len(),
            "starting stage publish"
        );

        let counts = match execute::execute_steps(&mut tx, &snapshot, source, target, &steps).await
        {
            Ok(counts) => counts,
            Err((phase, e)) => {
                warn!(error = %e, phase = %phase, "publish phase failed, rolling back");
                tx.rollback()
                    .await
                    .context("failed to rollback after a publish phase failure")?;
                return Ok(PublishResult::failure(source, phase, format!("{e:#}")));
            }
        };

        tx.commit().await.context("failed to commit transaction")?;

        info!(
            stage_id = %source,
            items_published = %counts.items_published,
            items_deleted = %counts.items_deleted,
            dependents_published = %counts.dependents_published,
            conflicts = %conflicts.len(),
            "stage publish completed"
        );

        self.after_publish_commit(source).await;

        let mut result = PublishResult::success_with_conflicts(
            source,
            counts.items_published,
            counts.items_deleted,
            conflicts,
        );
        result.dependents_published = counts.dependents_published;
        Ok(result)
    }
}

impl StageService {
    /// What every committed publish must do after its commit: drop what the
    /// caches hold of the stage and of Live.
    async fn after_publish_commit(&self, source: Uuid) {
        self.cache.invalidate_stage(source).await;
        // The publish moved aliases and menu links onto Live.
        crate::menu::invalidate_config_menus();
        // ... and items: every server's item cache holds them on the old stage.
        crate::cache::generation::bump(crate::cache::generation::CacheKind::Items);
        // Items, aliases and menus all moved onto Live at once: tell the CDN
        // everything changed rather than naming each one.
        crate::edge_cache::purge_everything();
    }

    /// The audit row of a successful publish: what it wrote, how many
    /// conflicts it saw and how many the resolution skipped.
    async fn audit_publish(
        &self,
        result: &PublishResult,
        resolution: &ConflictResolution,
        actor: Option<Uuid>,
        publish_id: Option<Uuid>,
    ) {
        let skipped = plan::skipped_entities(&result.conflicts, resolution).len();
        self.audit
            .record(
                "publish",
                "stage",
                result.stage_id,
                actor,
                serde_json::json!({
                    "items_published": result.items_published,
                    "items_deleted": result.items_deleted,
                    "dependents_published": result.dependents_published,
                    "conflicts": result.conflicts.len(),
                    "skipped": skipped,
                    "publish_id": publish_id,
                }),
            )
            .await;
    }
}

/// Move URL aliases and menu links from `source` to `target`: every one on the
/// stage, or with `item`, only those that point at that item (`/item/{id}`).
///
/// A single item's stage move (`Item::update`) calls it with the item, in the
/// same transaction as the item row; a whole-stage publish moves the rows its
/// plan names instead (`execute.rs`). Returns the number of rows moved.
/// A row the target already has (the same alias, or the same menu path) fails
/// the statement on its unique constraint, which rolls back the transaction
/// rather than overwriting the target's row.
pub async fn move_dependents(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    target: Uuid,
    item: Option<Uuid>,
) -> Result<i64> {
    let path = item.map(|id| format!("/item/{id}"));

    let aliases = sqlx::query(
        "UPDATE url_alias SET stage_id = $1 WHERE stage_id = $2 AND ($3::text IS NULL OR source = $3)",
    )
    .bind(target)
    .bind(source)
    .bind(path.as_deref())
    .execute(&mut **tx)
    .await
    .context("failed to move url aliases to the target stage")?;
    debug!(rows = %aliases.rows_affected(), target = %target, "moved url_alias");

    let menus = sqlx::query(
        "UPDATE menu_link SET stage_id = $1 WHERE stage_id = $2 AND ($3::text IS NULL OR path = $3)",
    )
    .bind(target)
    .bind(source)
    .bind(path.as_deref())
    .execute(&mut **tx)
    .await
    .context("failed to move menu links to the target stage")?;
    debug!(rows = %menus.rows_affected(), target = %target, "moved menu_link");

    Ok((aliases.rows_affected() + menus.rows_affected()) as i64)
}

impl std::fmt::Debug for StageService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StageService").finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_publish_phase_display() {
        assert_eq!(PublishPhase::ConfigTypes.to_string(), "config_types");
        assert_eq!(PublishPhase::Categories.to_string(), "categories");
        assert_eq!(PublishPhase::Items.to_string(), "items");
        assert_eq!(PublishPhase::Dependents.to_string(), "dependents");
    }

    #[test]
    fn test_publish_result_success() {
        let stage = Uuid::now_v7();
        let result = PublishResult::success(stage, 5, 2);
        assert!(result.success);
        assert_eq!(result.items_published, 5);
        assert_eq!(result.items_deleted, 2);
        assert!(result.failed_phase.is_none());
        assert!(!result.has_conflicts());
    }

    #[test]
    fn test_publish_result_failure() {
        let stage = Uuid::now_v7();
        let result = PublishResult::failure(stage, PublishPhase::Items, "test error".to_string());
        assert!(!result.success);
        assert_eq!(result.failed_phase, Some(PublishPhase::Items));
        assert_eq!(result.error_message, Some("test error".to_string()));
    }

    #[test]
    fn test_publish_result_with_conflicts() {
        let stage = Uuid::now_v7();
        let conflicts = vec![ConflictInfo::new(
            "item_type",
            "blog",
            ConflictType::CrossStage {
                other_stages: vec![Uuid::now_v7()],
            },
        )];
        let result = PublishResult::success_with_conflicts(stage, 3, 1, conflicts);
        assert!(result.success);
        assert!(result.has_conflicts());
        assert_eq!(result.conflicts.len(), 1);
    }

    #[test]
    fn test_publish_result_cancelled() {
        let stage = Uuid::now_v7();
        let conflicts = vec![ConflictInfo::new(
            "category",
            "tags",
            ConflictType::LiveModified {
                staged_at: 1000,
                live_changed: 2000,
            },
        )];
        let result = PublishResult::cancelled(stage, conflicts);
        assert!(!result.success);
        assert!(result.has_conflicts());
        assert!(result.error_message.is_some());
    }

    #[test]
    fn test_conflict_type_display() {
        let cross = ConflictType::CrossStage {
            other_stages: vec![Uuid::nil()],
        };
        assert!(cross.to_string().contains("also modified in:"));

        let live = ConflictType::LiveModified {
            staged_at: 1000,
            live_changed: 2000,
        };
        assert_eq!(
            live.to_string(),
            "live was modified (at 2000) after staging (at 1000)"
        );
    }

    #[test]
    fn test_conflict_resolution() {
        // Cancel returns None for all
        let cancel = ConflictResolution::Cancel;
        assert_eq!(cancel.resolution_for("item", "123"), None);

        // SkipAll returns Skip
        let skip_all = ConflictResolution::SkipAll;
        assert_eq!(
            skip_all.resolution_for("item", "123"),
            Some(Resolution::Skip)
        );

        // OverwriteAll returns Overwrite
        let overwrite_all = ConflictResolution::OverwriteAll;
        assert_eq!(
            overwrite_all.resolution_for("item", "123"),
            Some(Resolution::Overwrite)
        );

        // PerEntity returns specific resolution
        let mut map = std::collections::HashMap::new();
        map.insert("item:123".to_string(), Resolution::Skip);
        map.insert("config:abc".to_string(), Resolution::Overwrite);
        let per_entity = ConflictResolution::PerEntity(map);
        assert_eq!(
            per_entity.resolution_for("item", "123"),
            Some(Resolution::Skip)
        );
        assert_eq!(
            per_entity.resolution_for("config", "abc"),
            Some(Resolution::Overwrite)
        );
        // An entity the map does not name is skipped (B429).
        assert_eq!(
            per_entity.resolution_for("other", "xyz"),
            Some(Resolution::Skip)
        );
    }

    #[test]
    fn test_publish_phases_default() {
        let _phases = PublishPhases::new();
        // Just verify it builds without panic (post-MVP feature)
    }

    #[test]
    fn test_publish_result_with_dependents() {
        let stage = Uuid::now_v7();
        let mut result = PublishResult::success(stage, 3, 1);
        result.dependents_published = 5;
        assert!(result.success);
        assert_eq!(result.items_published, 3);
        assert_eq!(result.items_deleted, 1);
        assert_eq!(result.dependents_published, 5);
    }

    #[test]
    fn test_publish_result_target_stage() {
        // Verify result captures the stage_id correctly
        let stage = Uuid::now_v7();
        let result = PublishResult::success(stage, 10, 0);
        assert_eq!(result.stage_id, stage);
        assert!(result.success);
        assert!(!result.has_conflicts());
    }

    #[test]
    fn test_publish_all_phases_enum() {
        // Verify all phases have Display implementations
        let phases = vec![
            PublishPhase::ConfigTypes,
            PublishPhase::Categories,
            PublishPhase::Items,
            PublishPhase::Dependents,
        ];
        for phase in phases {
            let s = phase.to_string();
            assert!(
                !s.is_empty(),
                "phase {phase:?} should have non-empty display"
            );
        }
    }
}
