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
//!   same alias path and language, or a pending revision (or deletion) of the
//!   same logical item (`item_group_id`).
//! - **Live-modified conflicts**: the Live config revision changed after the
//!   stage's version was made, a Live item's current revision is no longer
//!   the one the stage's pending revision started from, or a Live item changed
//!   after the stage recorded its deletion.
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
//!
//! ## Undo a publish
//!
//! Every publish record keeps what Live held before each entry it wrote
//! ([`undo`]). [`StageService::prepare_undo`] builds from it a generated
//! stage holding the inverse, and [`StageService::undo`] publishes that stage
//! through [`StageService::publish_reviewed`]: an undo is a publish, with its
//! conflicts, its record and its own undo.

use anyhow::{Context, Result};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::HashMap;
use tracing::debug;
use uuid::Uuid;

use crate::cache::CacheLayer;
use crate::models::stage::{CreateStage, LIVE_STAGE_ID, Stage, UpdateStage};

mod execute;
pub mod groups;
pub(crate) mod hosted;
pub mod plan;
pub mod review;
mod screens;
mod service;
pub mod status;
pub mod undo;
pub use screens::{CompareSide, EntryComparison, EntryDiscard, StageOverview};
pub use status::{ItemStageEntry, ItemStageStatus, LiveChange, StageCounts};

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
    /// alias held back itself), or a staged menu link hangs under one that will
    /// not be. It stays on its stage, whatever the resolution, so Live never
    /// gets a reference to nothing.
    MissingTarget {
        /// The path it points at, or its parent link as `menu_link:{id}`.
        target: String,
    },
    /// The deletion of an item the publish holds back, whatever its own
    /// resolution: a Live URL alias or menu link the resolution skips leads to
    /// the item, so deleting it would take that row away (B400f). The item stays
    /// on Live, and the deletion on its stage.
    NeededBySkipped {
        /// The skipped rows, as `entity_type:entity_id`.
        rows: Vec<String>,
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
            ConflictType::NeededBySkipped { rows } => {
                write!(
                    f,
                    "not deleted: skipped on live and leading to it: {}",
                    rows.join(", ")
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

    /// Check if a stage has any pending changes: anything a publish would
    /// carry (an item, a pending revision, config, a URL alias, a menu link,
    /// or a deletion).
    pub async fn has_changes(&self, stage_id: Uuid) -> Result<bool> {
        Ok(self
            .stages_with_changes(&[stage_id])
            .await?
            .contains(&stage_id))
    }

    /// Which of `stage_ids` have pending changes, as [`Self::has_changes`]
    /// says, in one query whatever the number of stages. Live never has, and nor does
    /// another site's stage.
    pub async fn stages_with_changes(
        &self,
        stage_ids: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>> {
        let ids: Vec<Uuid> = stage_ids
            .iter()
            .copied()
            .filter(|id| *id != LIVE_STAGE_ID)
            .collect();
        if ids.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let with: Vec<Uuid> = sqlx::query_scalar(
            "SELECT s.id FROM category_tag s WHERE s.id = ANY($1) AND s.tenant_id = $2 \
             AND (EXISTS (SELECT 1 FROM item WHERE stage_id = s.id) \
             OR EXISTS (SELECT 1 FROM config_stage_association WHERE stage_id = s.id) \
             OR EXISTS (SELECT 1 FROM url_alias WHERE stage_id = s.id) \
             OR EXISTS (SELECT 1 FROM stage_deletion WHERE stage_id = s.id) \
             OR EXISTS (SELECT 1 FROM stage_item_revision WHERE stage_id = s.id))",
        )
        .bind(&ids)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(&self.pool)
        .await
        .context("failed to find the stages with changes")?;
        Ok(with.into_iter().collect())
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
        self.working_stage(stage_id).await?;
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
    /// It runs as [`Self::publish_reviewed`] does, recorded in `stage_publish`
    /// the same way, only without a fingerprint to check and with no user.
    pub async fn publish_with_resolution(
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
        Ok(self
            .run_publish(stage_id, &resolution, None, None)
            .await?
            .result)
    }
}

/// The permission that manages a hosted site's own stages, on its own host. Every site's
/// `owner` role is seeded with it.
pub const ADMINISTER_SITE_STAGES: &str = "administer site stages";

/// The permission that opens the stage screens here: the network's on the network host and
/// a single site, the site's own on a site's own host.
pub fn permission_here() -> &'static str {
    if crate::services::people::site().is_some() {
        ADMINISTER_SITE_STAGES
    } else {
        "administer site"
    }
}

impl StageService {
    /// What every committed publish must do after its commit: drop what the
    /// caches hold of the stage and of Live.
    ///
    /// On a site that is what is the site's, and what an ordinary save there tells of:
    /// the items, and the pages that list any, which may be another site's. Its publish
    /// never empties every site's caches; the menus, which no cache holds by site, only
    /// when `steps` changed what one may show.
    async fn after_publish_commit(&self, source: Uuid, steps: &[plan::PublishStep]) {
        self.cache.invalidate_stage(source).await;
        if let Some(site) = crate::tenant_scope::site_host_tenant() {
            use plan::PublishStep as Step;
            crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Items, site);
            crate::edge_cache::purge_of_site(site);
            let mut items = Vec::new();
            let mut menus = false;
            for step in steps {
                match step {
                    Step::MoveItem { id } => items.push(*id),
                    Step::PublishRevision { item, .. } => items.push(*item),
                    Step::DeleteItem { id } => {
                        items.push(*id);
                        menus = true;
                    }
                    Step::DiscardDeletion { .. } => {}
                    _ => menus = true,
                }
            }
            if !items.is_empty() {
                crate::edge_cache::purge(
                    items
                        .iter()
                        .map(|id| crate::edge_cache::tags::item_tag(*id))
                        .chain([crate::edge_cache::tags::ITEMS.to_string()]),
                );
            }
            // A menu shows a link by the page it leads to: its title, and whether it is
            // on Live.
            if menus || self.menu_links_lead_to(site, &items).await {
                crate::menu::invalidate_config_menus();
            }
            return;
        }
        // The publish moved aliases and menu links onto Live.
        crate::menu::invalidate_config_menus();
        // ... and items: every server's item cache holds them on the old stage.
        crate::cache::generation::bump(crate::cache::generation::CacheKind::Items);
        // Items, aliases and menus all moved onto Live at once: tell the CDN
        // everything changed rather than naming each one.
        crate::edge_cache::purge_everything();
    }

    /// Whether a menu link of `site` leads to one of `items`: also when the database does
    /// not say.
    async fn menu_links_lead_to(&self, site: Uuid, items: &[Uuid]) -> bool {
        if items.is_empty() {
            return false;
        }
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM item l WHERE l.tenant_id = $2 AND l.kind = 7 \
             AND menu_link_page($2, l.fields) = ANY($1))",
        )
        .bind(items)
        .bind(site)
        .fetch_one(&self.pool)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to read which menu links lead to the published items");
            true
        })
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
/// same transaction as the item row, which it has locked; a whole-stage publish
/// moves the rows its plan names instead (`execute.rs`). Returns the number of those rows moved.
/// An alias the target already has fails the statement on its unique constraint,
/// and a link its menu has there already is refused; either rolls back the transaction
/// rather than overwriting the target's row.
///
/// The item's translations go first, with their references: each is an item on
/// its original's stage (BG167). The number returned leaves them out, and
/// without `item` none move, as they stay beside their originals.
///
/// A menu link's parent is on Live or on the link's own stage, so a moved link
/// whose parent stays behind, and a link left behind under a moved one, hang
/// under their nearest ancestor there (`MenuLink::move_to_stage_in`).
pub async fn move_dependents(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    target: Uuid,
    item: Option<Uuid>,
) -> Result<i64> {
    if let Some(id) = item {
        // By id, as everyone takes them: the update takes them as they lie.
        hosted::of(tx, id, true).await?;
        hosted::move_with(tx, &[id], source, target).await?;
    }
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

    let menus: Vec<Uuid> = sqlx::query_scalar(concat!(
        "SELECT id FROM ",
        crate::models::menu_link_store::links!(),
        " menu_link WHERE stage_id = $1 AND ($2::text IS NULL OR written_path = $2) ORDER BY id"
    ))
    .bind(source)
    .bind(path.as_deref())
    .fetch_all(&mut **tx)
    .await
    .context("failed to find the menu links to move to the target stage")?;
    crate::models::MenuLink::move_to_stage_in(tx, &menus, target).await?;
    debug!(rows = %menus.len(), target = %target, "moved menu links");

    Ok(aliases.rows_affected() as i64 + menus.len() as i64)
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
