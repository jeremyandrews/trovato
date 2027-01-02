//! Review, publish what was reviewed, the publish record, and discard: the
//! `StageService` methods every surface (CLI, JSON API, MCP) calls. None of
//! the surfaces decides anything of its own.

use anyhow::{Context, Result};
use sqlx::{Postgres, Row, Transaction};
use tracing::{info, warn};
use uuid::Uuid;

use super::plan::{self, MENU_LINK, PublishPlan, URL_ALIAS, item_paths};
use super::review::{
    self, DiscardChanged, DiscardOutcome, DiscardPreview, DiscardTarget, PublishOutcome,
    PublishRecordCounts, StagePublishRecord, StagePublishSummary, StageRequestError, StageReview,
    StaleReview,
};
use super::{ConflictResolution, PublishResult, StageService, execute, undo};
use crate::models::menu_link_store::{Among, hold_menus_of_links_to, leading_to};
use crate::models::stage::{LIVE_STAGE_ID, Stage};
use crate::tap::UserContext;

/// What a review needs read inside one transaction.
pub(super) struct Loaded {
    pub(super) snapshot: plan::PublishSnapshot,
    pub(super) details: review::ReviewDetails,
}

impl Loaded {
    /// The review of what was loaded of `stage_id`, planned under
    /// `resolution`, for a viewer who may (or may not) be told other
    /// stages' names. Pure: every review of one `Loaded` is of one moment.
    pub(super) fn review(
        &self,
        stage_id: Uuid,
        resolution: &ConflictResolution,
        sees_stages: bool,
    ) -> StageReview {
        let plan = plan::plan_publish(&self.snapshot, resolution);
        review::build_review(
            stage_id,
            &self.snapshot,
            &plan,
            resolution,
            &self.details,
            sees_stages,
            chrono::Utc::now().timestamp(),
        )
    }
}

/// Load the canonical snapshot and the review details of `stage_id`.
async fn load(tx: &mut Transaction<'_, Postgres>, stage_id: Uuid, lock: bool) -> Result<Loaded> {
    let snapshot = execute::load_snapshot(tx, stage_id, LIVE_STAGE_ID, lock).await?;
    let snapshot = review::canonical_snapshot(&snapshot);
    let details = review::load_details(tx, stage_id, &snapshot).await?;
    Ok(Loaded { snapshot, details })
}

/// The refusal for a stage the site in scope does not have: one that does not exist, and
/// another site's, in the same words.
fn no_stage(stage_id: Uuid) -> anyhow::Error {
    StageRequestError::NotFound(format!("no stage '{stage_id}'")).into()
}

/// The refusal for a stage that is Live.
pub(super) fn refuse_live(stage_id: Uuid) -> Result<()> {
    if stage_id == LIVE_STAGE_ID {
        return Err(StageRequestError::Refused(
            "Live is what stages publish to; it has nothing of its own to review, publish or discard"
                .to_string(),
        )
        .into());
    }
    Ok(())
}

impl StageService {
    /// A stage by UUID or machine name.
    pub async fn find_stage(&self, ident: &str) -> Result<Option<Stage>> {
        match Uuid::parse_str(ident) {
            Ok(id) => Stage::find_by_id(&self.pool, id).await,
            Err(_) => Stage::find_by_machine_name(&self.pool, ident).await,
        }
    }

    /// [`Self::find_stage`], or a [`StageRequestError::NotFound`].
    pub async fn require_stage(&self, ident: &str) -> Result<Stage> {
        self.find_stage(ident)
            .await?
            .ok_or_else(|| StageRequestError::NotFound(format!("no stage '{ident}'")).into())
    }

    /// The stage `stage_id` of the site in scope, to work on: refused for Live, and a
    /// [`StageRequestError::NotFound`] for one the site does not have. Every review,
    /// publish and discard starts here.
    pub(super) async fn working_stage(&self, stage_id: Uuid) -> Result<Stage> {
        refuse_live(stage_id)?;
        Stage::find_by_id(&self.pool, stage_id)
            .await?
            .ok_or_else(|| no_stage(stage_id))
    }

    /// What publishing `stage_id` with `resolution` would change, for
    /// `viewer`. Read only: the snapshot is loaded without locks, as
    /// [`Self::detect_conflicts`] loads it, in a read-only repeatable read
    /// transaction, so every row it shows is from one moment.
    /// Another stage is named only to a viewer who may use stages.
    pub async fn review(
        &self,
        stage_id: Uuid,
        viewer: &UserContext,
        resolution: &ConflictResolution,
    ) -> Result<StageReview> {
        let loaded = self.load_for_review(stage_id).await?;
        Ok(loaded.review(stage_id, resolution, viewer.can(crate::content::USE_STAGES)))
    }

    /// What [`Self::review`] reads of `stage_id`, in one read-only
    /// repeatable read transaction: every review planned from it is of the
    /// same moment.
    pub(super) async fn load_for_review(&self, stage_id: Uuid) -> Result<Loaded> {
        self.working_stage(stage_id).await?;
        let mut tx = self.pool.begin().await.context("failed to start review")?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .context("failed to make the review read only")?;
        let loaded = load(&mut tx, stage_id, false).await?;
        tx.rollback().await.context("failed to end review")?;
        Ok(loaded)
    }

    /// Publish `stage_id` with `resolution`, only if it is what was reviewed:
    /// inside the publish transaction, load the locked snapshot, plan it and
    /// recompute the fingerprint. A mismatch is a [`StaleReview`] error
    /// carrying the fresh review, and nothing is written. Otherwise the plan
    /// runs as every publish runs it, and a `stage_publish` record is written
    /// in the same transaction.
    pub async fn publish_reviewed(
        &self,
        stage_id: Uuid,
        user: &UserContext,
        resolution: &ConflictResolution,
        expected_fingerprint: &str,
    ) -> Result<PublishOutcome> {
        self.run_publish(stage_id, resolution, Some(user), Some(expected_fingerprint))
            .await
    }

    /// [`Self::run_publish`] with no publish to mark undone.
    pub(super) async fn run_publish(
        &self,
        stage_id: Uuid,
        resolution: &ConflictResolution,
        actor: Option<&UserContext>,
        expected: Option<&str>,
    ) -> Result<PublishOutcome> {
        self.run_publish_undoing(stage_id, resolution, actor, expected, None)
            .await
    }

    /// The one publish every entry point runs: load the locked snapshot, plan
    /// it, check the fingerprint when one is `expected`, keep what Live holds
    /// of every entry it writes (B432), carry out the steps and record the
    /// publish, all in one transaction. `actor` is who asked, none for a
    /// publish with no user behind it. `undoes` is the publish this one
    /// undoes, marked undone by it in the same transaction (refused if
    /// another undo got there first).
    pub(super) async fn run_publish_undoing(
        &self,
        stage_id: Uuid,
        resolution: &ConflictResolution,
        actor: Option<&UserContext>,
        expected: Option<&str>,
        undoes: Option<Uuid>,
    ) -> Result<PublishOutcome> {
        let stage_label = self.working_stage(stage_id).await?.label;
        let started = chrono::Utc::now().timestamp();

        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start transaction")?;
        // One publish of a site at a time, whatever the stage, taken before
        // any row lock. Two publishes can lock the same Live item (both stages
        // have a pending revision of it, or one stage published twice at once),
        // and each would hold a share lock on it while waiting to write it:
        // a deadlock. Serialized, the second waits here holding nothing. Two
        // sites' stages have no item in common, so neither waits for the other.
        // The main site's key is the one the release before takes.
        let site = crate::tenant_scope::write_tenant();
        sqlx::query(
            "SELECT pg_advisory_xact_lock(CASE WHEN $1 THEN hashtext('stage_publish')::bigint \
                 ELSE hashtextextended('stage_publish ' || $2::text, 0) END)",
        )
        .bind(site == crate::models::tenant::DEFAULT_TENANT_ID)
        .bind(site)
        .execute(&mut *tx)
        .await
        .context("failed to wait for other publishes")?;
        // A generated undo stage (B432) is published only by its undo, and
        // only while it holds what was built for it.
        let pending_undo = undo::is_pending_undo_stage(&mut tx, stage_id).await?;
        match undoes {
            None if pending_undo => {
                return Err(undo::refused(
                    "This stage holds the undo of a publish: it is published by undoing that \
                     publish, from its page. Nothing was published.",
                ));
            }
            Some(original) => {
                let built: Option<String> = sqlx::query_scalar(
                    "SELECT undo_stage_digest FROM stage_publish WHERE id = $1 AND undo_stage_id = $2",
                )
                .bind(original)
                .bind(stage_id)
                .fetch_optional(&mut *tx)
                .await
                .context("failed to read what the undo's stage was built with")?
                .flatten();
                let now = undo::stage_digest(&mut tx, stage_id).await?;
                if built.as_deref() != Some(now.as_str()) {
                    return Err(undo::refused(
                        "The stage holding this undo was changed after it was prepared, so it no \
                         longer holds just the undo. Delete that stage and undo the publish \
                         again. Nothing was published.",
                    ));
                }
            }
            None => {}
        }
        let loaded = load(&mut tx, stage_id, true).await?;
        let plan = plan::plan_publish(&loaded.snapshot, resolution);
        // Built once, and hashed once: the fingerprint checked here is the
        // review's, and its groups are what the record keeps.
        let reviewed = review::build_review(
            stage_id,
            &loaded.snapshot,
            &plan,
            resolution,
            &loaded.details,
            actor.is_some_and(|u| u.can(crate::content::USE_STAGES)),
            chrono::Utc::now().timestamp(),
        );
        let fingerprint = reviewed.fingerprint.clone();
        if let Some(expected) = expected
            && fingerprint != expected
        {
            // Release the locks before describing the stage as it is now.
            tx.rollback()
                .await
                .context("failed to roll back a stale publish")?;
            info!(stage_id = %stage_id, "publish refused: the review is stale");
            return Err(StaleReview {
                expected: expected.to_string(),
                review: Box::new(reviewed),
            }
            .into());
        }

        let steps = match &plan {
            PublishPlan::Cancelled { conflicts } => {
                tx.rollback()
                    .await
                    .context("failed to roll back a cancelled publish")?;
                info!(
                    stage_id = %stage_id,
                    conflict_count = %conflicts.len(),
                    "publish cancelled on conflicts"
                );
                return Ok(PublishOutcome {
                    publish_id: None,
                    fingerprint,
                    result: PublishResult::cancelled(stage_id, conflicts.clone()),
                    items: Vec::new(),
                });
            }
            PublishPlan::Writes { steps, .. } => steps,
        };
        info!(
            stage_id = %stage_id,
            conflicts = %plan.conflicts().len(),
            steps = %steps.len(),
            "starting stage publish"
        );

        // What Live holds of every entry the publish writes, read before its
        // first write, for the record an undo is built from.
        let groups = reviewed.groups();
        let undo = super::undo::snapshot_entries(&mut tx, &reviewed, &groups).await?;

        let counts = match execute::execute_steps(
            &mut tx,
            &loaded.snapshot,
            stage_id,
            LIVE_STAGE_ID,
            steps,
        )
        .await
        {
            Ok(counts) => counts,
            Err((phase, e)) => {
                // The cause is the database's: it stays in this log, and the
                // caller (possibly remote) is told which phase failed.
                warn!(error = %format!("{e:#}"), phase = %phase, "publish phase failed, rolling back");
                tx.rollback()
                    .await
                    .context("failed to rollback after a publish phase failure")?;
                return Ok(PublishOutcome {
                    publish_id: None,
                    fingerprint,
                    result: PublishResult::failure(
                        stage_id,
                        phase,
                        format!(
                            "the {phase} phase of the publish failed and was rolled back; \
                             nothing was published. The server log has the cause."
                        ),
                    ),
                    items: Vec::new(),
                });
            }
        };

        let items = review::published_items(&loaded.snapshot, &plan, &loaded.details);
        let mut result = PublishResult::success_with_conflicts(
            stage_id,
            counts.items_published,
            counts.items_deleted,
            plan.conflicts().to_vec(),
        );
        result.dependents_published = counts.dependents_published;
        let record_counts = PublishRecordCounts {
            items_published: counts.items_published,
            items_deleted: counts.items_deleted,
            dependents_published: counts.dependents_published,
            conflicts: result.conflicts.len() as i64,
            skipped: plan::skipped_entities(&result.conflicts, resolution).len() as i64,
        };
        let publish_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO stage_publish (id, stage_id, stage_label, user_id, started, finished, \
             fingerprint, resolution, plan, counts, items, groups, undo, undoes, tenant_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(publish_id)
        .bind(stage_id)
        .bind(&stage_label)
        .bind(actor.and_then(|u| u.actor().account_id()))
        .bind(started)
        .bind(chrono::Utc::now().timestamp())
        .bind(&fingerprint)
        .bind(serde_json::to_value(resolution).context("serialize the resolution")?)
        .bind(serde_json::to_value(&plan).context("serialize the plan")?)
        .bind(serde_json::to_value(&record_counts).context("serialize the counts")?)
        .bind(serde_json::to_value(&items).context("serialize the items")?)
        .bind(serde_json::to_value(&groups).context("serialize the groups")?)
        .bind(serde_json::to_value(&undo).context("serialize what the publish replaced")?)
        .bind(undoes)
        .bind(crate::tenant_scope::write_tenant())
        .execute(&mut *tx)
        .await
        .context("failed to record the publish")?;
        if let Some(original) = undoes {
            let marked = sqlx::query(
                "UPDATE stage_publish SET undone_by = $1 WHERE id = $2 AND undone_by IS NULL",
            )
            .bind(publish_id)
            .bind(original)
            .execute(&mut *tx)
            .await
            .context("failed to mark the publish undone")?;
            if marked.rows_affected() == 0 {
                tx.rollback()
                    .await
                    .context("failed to roll back a second undo")?;
                return Err(super::undo::refused(
                    "This publish was undone already; nothing was changed.",
                ));
            }
        }

        tx.commit().await.context("failed to commit transaction")?;
        info!(
            stage_id = %stage_id,
            publish_id = %publish_id,
            items_published = %counts.items_published,
            items_deleted = %counts.items_deleted,
            dependents_published = %counts.dependents_published,
            "stage publish completed"
        );
        self.after_publish_commit(stage_id, steps).await;
        self.audit_publish(&result, resolution, actor.map(|u| u.id), Some(publish_id))
            .await;

        Ok(PublishOutcome {
            publish_id: Some(publish_id),
            fingerprint,
            result,
            items,
        })
    }

    /// Every publish record of `stage_id`, newest first, without the plan
    /// and items each holds (read one whole with [`Self::publish_record`]).
    pub async fn publishes(&self, stage_id: Uuid) -> Result<Vec<StagePublishSummary>> {
        self.recent_publishes(stage_id, None).await
    }

    /// [`Self::publishes`], the newest `limit` of them when a limit is
    /// given: the database returns no more.
    pub async fn recent_publishes(
        &self,
        stage_id: Uuid,
        limit: Option<i64>,
    ) -> Result<Vec<StagePublishSummary>> {
        let rows = sqlx::query(
            "SELECT id, stage_id, stage_label, user_id, started, finished, counts, undoes, \
             undone_by FROM stage_publish WHERE stage_id = $1 AND tenant_id = $3 \
             ORDER BY started DESC, id DESC LIMIT $2",
        )
        .bind(stage_id)
        .bind(limit)
        .bind(crate::tenant_scope::write_tenant())
        .fetch_all(&self.pool)
        .await
        .context("failed to list publish records")?;
        rows.iter()
            .map(|row| {
                Ok(StagePublishSummary {
                    id: row.get("id"),
                    stage_id: row.get("stage_id"),
                    stage_label: row.get("stage_label"),
                    user_id: row.get("user_id"),
                    started: row.get("started"),
                    finished: row.get("finished"),
                    counts: serde_json::from_value(row.get("counts"))
                        .context("bad publish record counts")?,
                    undoes: row.get("undoes"),
                    undone_by: row.get("undone_by"),
                })
            })
            .collect()
    }

    /// One publish record of the site in scope.
    pub async fn publish_record(&self, id: Uuid) -> Result<Option<StagePublishRecord>> {
        let row = sqlx::query("SELECT * FROM stage_publish WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(crate::tenant_scope::write_tenant())
            .fetch_optional(&self.pool)
            .await
            .context("failed to load the publish record")?;
        row.as_ref().map(record_of).transpose()
    }

    /// What [`Self::discard`] would remove for `entity_key`, for a confirm
    /// step. Nothing on Live, ever.
    pub async fn discard_preview(
        &self,
        stage_id: Uuid,
        entity_key: &str,
    ) -> Result<DiscardPreview> {
        self.working_stage(stage_id).await?;
        let target = DiscardTarget::parse(entity_key)?;
        let mut tx = self.pool.begin().await.context("failed to start")?;
        let preview = discard_set(&mut tx, stage_id, entity_key, &target, false).await?;
        tx.rollback().await.context("failed to end")?;
        Ok(preview)
    }

    /// Remove one entry from the stage: a staged item (with its translations and
    /// the stage's aliases and menu links pointing at it), a pending revision of a Live
    /// item (the pointer and the revision it names), a staged alias, a staged
    /// menu link, or a deletion record. Live is never touched. Audited.
    pub async fn discard(
        &self,
        stage_id: Uuid,
        user: &UserContext,
        entity_key: &str,
    ) -> Result<DiscardOutcome> {
        self.discard_expecting(stage_id, user, entity_key, None)
            .await
    }

    /// [`Self::discard`], only if it removes exactly `expected` when one is
    /// given (a [`Self::discard_preview`] shown before): checked under the
    /// discard's own row locks, so an edit of the entry or a change to what
    /// goes with it since the preview is a [`DiscardChanged`] and nothing is
    /// removed.
    pub async fn discard_expecting(
        &self,
        stage_id: Uuid,
        user: &UserContext,
        entity_key: &str,
        expected: Option<&DiscardPreview>,
    ) -> Result<DiscardOutcome> {
        self.working_stage(stage_id).await?;
        let target = DiscardTarget::parse(entity_key)?;
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to start the discard")?;
        if undo::is_pending_undo_stage(&mut tx, stage_id).await? {
            return Err(undo::refused(
                "This stage holds the undo of a publish, which goes back whole or not at all: \
                 nothing on it is discarded on its own. Nothing was discarded.",
            ));
        }
        // Nothing is locked for an entry the stage does not hold: its id may be
        // another site's, and the answer must not wait for that site's writes.
        if !holds(&mut tx, stage_id, &target).await? {
            return Err(holds_no(entity_key));
        }
        // The menus of the links that go with a staged item, before the item.
        if let DiscardTarget::Item(id) = &target {
            hold_menus_of_links_to(&mut tx, &[*id], &[], &[]).await?;
        }
        // A pending revision's item row first, as a stage or Live save of it
        // locks it: the release of what the revision alone held reads what
        // the item's other holders hold, and a save of the item must not
        // commit a claim between that read and the release.
        if let DiscardTarget::Revision(id) = &target {
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
                .bind(id)
                .execute(&mut *tx)
                .await
                .context("failed to lock the revision's item")?;
        }
        let removed = discard_set(&mut tx, stage_id, entity_key, &target, true).await?;
        // A preview that names no versions is from before they were kept.
        let same = |expected: &DiscardPreview| match &expected.versions {
            Some(_) => removed == *expected,
            None => {
                *expected
                    == DiscardPreview {
                        versions: None,
                        ..removed.clone()
                    }
            }
        };
        if expected.is_some_and(|expected| !same(expected)) {
            tx.rollback()
                .await
                .context("failed to roll back a changed discard")?;
            return Err(DiscardChanged { now: removed }.into());
        }

        let site = crate::tenant_scope::write_tenant();
        for id in &removed.menu_links {
            crate::models::MenuLink::delete_of_site_in(&mut tx, *id, site).await?;
        }
        sqlx::query("DELETE FROM url_alias WHERE id = ANY($1) AND stage_id = $2")
            .bind(&removed.aliases)
            .bind(stage_id)
            .execute(&mut *tx)
            .await
            .context("failed to discard staged aliases")?;
        if !removed.items.is_empty() {
            let queued: Vec<crate::search::index_queue::Queued> = removed
                .items
                .iter()
                .map(|id| crate::search::index_queue::Queued {
                    item_id: *id,
                    language: None,
                    op: crate::search::index_queue::IndexOp::Delete,
                })
                .collect();
            crate::search::index_queue::enqueue(&mut *tx, &queued, "stage_discard").await?;
            sqlx::query("DELETE FROM item WHERE id = ANY($1) AND stage_id = $2")
                .bind(&removed.items)
                .bind(stage_id)
                .execute(&mut *tx)
                .await
                .context("failed to discard staged items")?;
        }
        if let DiscardTarget::Deletion {
            entity_type,
            entity_id,
        } = &target
        {
            delete_deletion_records(&mut tx, stage_id, entity_type, entity_id).await?;
        }
        // A pending revision takes the stage's removal of its item's Live
        // address with it: Live's answers in the stage again.
        if let DiscardTarget::Revision(id) = &target
            && !removed.deletions.is_empty()
        {
            sqlx::query(
                "DELETE FROM stage_deletion d USING url_alias a \
                 WHERE d.stage_id = $1 AND d.entity_type = 'url_alias' \
                 AND d.entity_id = a.id::text AND a.item_id = $2",
            )
            .bind(stage_id)
            .bind(*id)
            .execute(&mut *tx)
            .await
            .context("failed to discard the revision's removal of Live's address")?;
        }
        if !removed.revisions.is_empty() {
            // The pointer, then the revision it named: never a Live one (a
            // pending revision is not current until a publish, which drops
            // the pointer), and none another stage points at.
            let revisions: Vec<Uuid> = sqlx::query_scalar(
                "DELETE FROM stage_item_revision WHERE stage_id = $1 AND item_id = ANY($2) \
                 RETURNING revision_id",
            )
            .bind(stage_id)
            .bind(&removed.revisions)
            .fetch_all(&mut *tx)
            .await
            .context("failed to discard pending revisions")?;
            // The stage's references of these items go with their revisions.
            crate::content::references::drop_stage(&mut tx, &removed.revisions, stage_id).await?;
            // What each discarded revision held, read before it goes, for the
            // release below; only of an item that has unique claims at all.
            let discarded: Vec<(Uuid, String, serde_json::Value)> = sqlx::query_as(
                "SELECT r.item_id, i.type, r.fields FROM item_revision r \
                 JOIN item i ON i.id = r.item_id WHERE r.id = ANY($1) \
                 AND EXISTS (SELECT 1 FROM item_unique u WHERE u.item_id = r.item_id)",
            )
            .bind(&revisions)
            .fetch_all(&mut *tx)
            .await
            .context("failed to read the discarded revisions")?;
            sqlx::query(
                "DELETE FROM item_revision r WHERE r.id = ANY($1) \
                 AND NOT EXISTS (SELECT 1 FROM item i WHERE i.current_revision_id = r.id) \
                 AND NOT EXISTS (SELECT 1 FROM stage_item_revision p WHERE p.revision_id = r.id)",
            )
            .bind(&revisions)
            .execute(&mut *tx)
            .await
            .context("failed to delete discarded revisions")?;
            // The row side effects of each revision gone: a unique value only
            // the stage held is released.
            for (id, item_type, fields) in &discarded {
                crate::content::item_write::apply_row_effects(
                    &mut tx,
                    Some(crate::content::item_write::ItemRow {
                        id: *id,
                        item_type,
                        fields,
                        menu: None,
                    }),
                    None,
                    crate::content::item_write::WriteStage::Pending(stage_id),
                )
                .await?;
            }
        }
        tx.commit().await.context("failed to commit the discard")?;

        self.cache.invalidate_stage(stage_id).await;
        // On a site, what is the site's, and the menus, which no cache holds by
        // site, only when one may show something else: as after a publish.
        use crate::cache::generation::{CacheKind, bump, bump_tenant};
        match crate::tenant_scope::site_host_tenant() {
            Some(site) => {
                if !(removed.menu_links.is_empty()
                    && removed.aliases.is_empty()
                    && removed.deletions.is_empty())
                {
                    crate::menu::invalidate_config_menus();
                }
                bump_tenant(CacheKind::Items, site);
            }
            None => {
                crate::menu::invalidate_config_menus();
                bump(CacheKind::Items);
            }
        }
        self.audit
            .record(
                "discard",
                "stage",
                stage_id,
                Some(user.id),
                serde_json::json!({ "entity_key": entity_key, "removed": &removed }),
            )
            .await;
        Ok(DiscardOutcome {
            stage_id,
            entity_key: entity_key.to_string(),
            removed,
        })
    }
}

/// A `stage_publish` row as a record.
fn record_of(row: &sqlx::postgres::PgRow) -> Result<StagePublishRecord> {
    Ok(StagePublishRecord {
        id: row.get("id"),
        stage_id: row.get("stage_id"),
        stage_label: row.get("stage_label"),
        user_id: row.get("user_id"),
        started: row.get("started"),
        finished: row.get("finished"),
        fingerprint: row.get("fingerprint"),
        resolution: row.get("resolution"),
        plan: row.get("plan"),
        counts: serde_json::from_value(row.get("counts")).context("bad publish record counts")?,
        items: serde_json::from_value(row.get("items")).context("bad publish record items")?,
        groups: serde_json::from_value(row.get("groups")).context("bad publish record groups")?,
        undo: serde_json::from_value(row.get("undo")).context("bad publish record undo")?,
        undoes: row.get("undoes"),
        undone_by: row.get("undone_by"),
        undo_stage_id: row.get("undo_stage_id"),
    })
}

/// SQL matching a deletion record's `entity_id` to `$3`: by its last 32 hex
/// digits for the kinds the publish reads as UUIDs (as `execute.rs` clears
/// them), exactly otherwise.
fn deletion_match(entity_type: &str) -> &'static str {
    match entity_type {
        plan::ITEM | URL_ALIAS | MENU_LINK => {
            "right(regexp_replace(lower(entity_id), '[^0-9a-f]', '', 'g'), 32) = $3"
        }
        _ => "entity_id = $3",
    }
}

/// The match value for [`deletion_match`].
fn deletion_match_value(entity_type: &str, entity_id: &str) -> String {
    match entity_type {
        plan::ITEM | URL_ALIAS | MENU_LINK => Uuid::parse_str(entity_id)
            .map(|id| id.simple().to_string())
            .unwrap_or_else(|_| entity_id.to_string()),
        _ => entity_id.to_string(),
    }
}

async fn delete_deletion_records(
    tx: &mut Transaction<'_, Postgres>,
    stage_id: Uuid,
    entity_type: &str,
    entity_id: &str,
) -> Result<()> {
    // The only text spliced is one of two constant match clauses.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM stage_deletion WHERE stage_id = $1 AND entity_type = $2 AND {}",
        deletion_match(entity_type)
    )))
    .bind(stage_id)
    .bind(entity_type)
    .bind(deletion_match_value(entity_type, entity_id))
    .execute(&mut **tx)
    .await
    .context("failed to discard the deletion record")?;
    Ok(())
}

/// What a discard of an entry the stage does not hold is refused with.
fn holds_no(key: &str) -> anyhow::Error {
    StageRequestError::NotFound(format!("the stage holds no '{key}'")).into()
}

/// Whether the stage holds the item or the pending revision `target` names, read without
/// a lock. Every other target is locked on the stage itself ([`discard_set`]).
async fn holds(
    tx: &mut Transaction<'_, Postgres>,
    stage_id: Uuid,
    target: &DiscardTarget,
) -> Result<bool> {
    let (sql, id) = match target {
        DiscardTarget::Item(id) => (
            "SELECT EXISTS (SELECT 1 FROM item WHERE stage_id = $1 AND id = $2)",
            id,
        ),
        DiscardTarget::Revision(id) => (
            "SELECT EXISTS (SELECT 1 FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2)",
            id,
        ),
        _ => return Ok(true),
    };
    sqlx::query_scalar(sql)
        .bind(stage_id)
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .context("failed to look for the entry on the stage")
}

/// What discarding `target` from `stage_id` removes, every row on the stage
/// (locked with `lock`). A target the stage does not hold is NotFound.
async fn discard_set(
    tx: &mut Transaction<'_, Postgres>,
    stage_id: Uuid,
    key: &str,
    target: &DiscardTarget,
    lock: bool,
) -> Result<DiscardPreview> {
    let lock_clause = if lock { " FOR UPDATE" } else { "" };
    let not_found = || holds_no(key);
    let mut preview = DiscardPreview::default();
    let stage_ids = |sql: String, values: Vec<String>| {
        // The only text spliced is the constant lock clause.
        sqlx::query_scalar::<_, Uuid>(sqlx::AssertSqlSafe(sql))
            .bind(stage_id)
            .bind(values)
    };
    match target {
        DiscardTarget::Item(id) => {
            // The only text spliced is the constant lock clause.
            let found: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT id, current_revision_id FROM item \
                     WHERE stage_id = $1 AND id = $2{lock_clause}"
            )))
            .bind(stage_id)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .context("failed to find the staged item")?;
            let Some(item) = found else {
                return Err(not_found());
            };
            preview.items = vec![*id];
            // Under the item's lock: none is added until the discard ends.
            let translations = super::hosted::of(tx, *id, lock).await?;
            preview.translations = translations.iter().map(|(id, _)| *id).collect();
            preview.versions = Some(super::hosted::versions(
                translations.into_iter().chain([item]),
            ));
            let sources: Vec<String> = item_paths(*id).into_iter().collect();
            let aliases: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT id, alias FROM url_alias WHERE stage_id = $1 AND source = ANY($2) \
                 ORDER BY id{lock_clause}"
            )))
            .bind(stage_id)
            .bind(&sources)
            .fetch_all(&mut **tx)
            .await
            .context("failed to find the staged aliases")?;
            preview.aliases = aliases.iter().map(|(id, _)| *id).collect();
            let mut paths = sources;
            paths.extend(aliases.into_iter().map(|(_, alias)| alias));
            let among = Among {
                stage: Some(stage_id),
                lock,
                ..Default::default()
            };
            let links = leading_to(tx, &[*id], &paths, among).await?;
            preview.menu_links = links.into_iter().map(|link| link.id).collect();
            preview.menu_links.sort_unstable();
        }
        DiscardTarget::Revision(id) => {
            // By its primary key (stage, item): one row, whatever the stage holds.
            let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT item_id, revision_id FROM stage_item_revision WHERE stage_id = $1 \
                 AND item_id = $2{lock_clause}"
            )))
            .bind(stage_id)
            .bind(*id)
            .fetch_all(&mut **tx)
            .await
            .context("failed to find the pending revision")?;
            preview.revisions = rows.iter().map(|(item, _)| *item).collect();
            preview.revision_ids = rows.iter().map(|(_, revision)| *revision).collect();
            // The address the revision gave the item in the stage (BG15x): the
            // stage's row of it, and the stage's removal of Live's row.
            if !rows.is_empty() {
                // By the item's index (`item_id`, then the stage).
                preview.aliases = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT id FROM url_alias WHERE item_id = $2 AND stage_id = $1 \
                     AND revision_id IS NOT NULL ORDER BY id{lock_clause}"
                )))
                .bind(stage_id)
                .bind(*id)
                .fetch_all(&mut **tx)
                .await
                .context("failed to find the revision's address")?;
                let removed: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT d.entity_id FROM stage_deletion d \
                     JOIN url_alias a ON a.id::text = d.entity_id \
                     WHERE d.stage_id = $1 AND d.entity_type = 'url_alias' AND a.item_id = $2 \
                     ORDER BY d.entity_id{lock_clause}"
                )))
                .bind(stage_id)
                .bind(*id)
                .fetch_all(&mut **tx)
                .await
                .context("failed to find the revision's removal of Live's address")?;
                preview.deletions = removed
                    .iter()
                    .map(|entity| review::deletion_key("url_alias", entity))
                    .collect();
            }
        }
        DiscardTarget::AliasId(id) => {
            preview.aliases = stage_ids(
                format!(
                    "SELECT id FROM url_alias WHERE stage_id = $1 AND id::text = ANY($2){lock_clause}"
                ),
                vec![id.to_string()],
            )
            .fetch_all(&mut **tx)
            .await
            .context("failed to find the staged alias")?;
        }
        DiscardTarget::AliasPath(path) => {
            preview.aliases = stage_ids(
                format!(
                    "SELECT id FROM url_alias WHERE stage_id = $1 AND alias = ANY($2) \
                     ORDER BY id{lock_clause}"
                ),
                vec![path.clone()],
            )
            .fetch_all(&mut **tx)
            .await
            .context("failed to find the staged aliases")?;
        }
        DiscardTarget::MenuLink(id) => {
            preview.menu_links = stage_ids(
                format!(
                    "SELECT id FROM item WHERE stage_id = $1 AND kind = 7 \
                     AND id::text = ANY($2){lock_clause}"
                ),
                vec![id.to_string()],
            )
            .fetch_all(&mut **tx)
            .await
            .context("failed to find the staged menu link")?;
        }
        DiscardTarget::Deletion {
            entity_type,
            entity_id,
        } => {
            let found: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT entity_id FROM stage_deletion WHERE stage_id = $1 AND entity_type = $2 \
                 AND {}{lock_clause}",
                deletion_match(entity_type)
            )))
            .bind(stage_id)
            .bind(entity_type)
            .bind(deletion_match_value(entity_type, entity_id))
            .fetch_all(&mut **tx)
            .await
            .context("failed to find the deletion record")?;
            preview.deletions = found
                .iter()
                .map(|id| review::deletion_key(entity_type, id))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
        }
    }
    if preview == DiscardPreview::default() {
        return Err(not_found());
    }
    // An item's address in the stage is a value of its pending revision
    // (BG15x): the stage's row of it and the stage's removal of the item's
    // Live row go with the revision, never alone, or the revision would
    // record an address the stage no longer gives and the publish would take
    // the Live one away.
    let part_of_revision = match target {
        DiscardTarget::AliasId(_) | DiscardTarget::AliasPath(_) => sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM url_alias a \
                 JOIN stage_item_revision p ON p.stage_id = a.stage_id AND p.item_id = a.item_id \
                 WHERE a.id = ANY($1) AND a.stage_id = $2 AND a.revision_id IS NOT NULL)",
        )
        .bind(&preview.aliases)
        .bind(stage_id)
        .fetch_one(&mut **tx)
        .await
        .context("failed to read whether the alias is a revision's address")?,
        DiscardTarget::Deletion {
            entity_type,
            entity_id,
        } if entity_type == URL_ALIAS => match Uuid::parse_str(entity_id) {
            Err(_) => false,
            Ok(row) => sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM url_alias a \
                 JOIN stage_item_revision p ON p.stage_id = $1 AND p.item_id = a.item_id \
                 JOIN item_revision r ON r.id = p.revision_id \
                 WHERE a.id = $2 AND r.alias IS NOT NULL)",
            )
            .bind(stage_id)
            .bind(row)
            .fetch_one(&mut **tx)
            .await
            .context("failed to read whether the deletion is a revision's address")?,
        },
        _ => false,
    };
    if part_of_revision {
        return Err(StageRequestError::Refused(format!(
            "'{key}' is part of an item's address in its pending revision on this stage: \
             discard the item's revision to discard it, or save the item with the address \
             wanted. Nothing was discarded."
        ))
        .into());
    }
    // Deleting a menu link hands its children to its own parent. A child
    // that is not on this stage (on Live, or another stage) would change,
    // and discard never touches anything but the stage.
    if !preview.menu_links.is_empty() {
        let outside: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE kind = 7 AND menu_link_above(fields) = ANY($1) \
             AND stage_id <> $2 ORDER BY id",
        )
        .bind(&preview.menu_links)
        .bind(stage_id)
        .fetch_all(&mut **tx)
        .await
        .context("failed to find the menu links under the discarded ones")?;
        if !outside.is_empty() {
            let ids: Vec<String> = outside.iter().map(Uuid::to_string).collect();
            return Err(StageRequestError::Refused(format!(
                "'{key}' would take menu links that are not on this stage with it, as their \
                 parent: {}. Move them off it first",
                ids.join(", ")
            ))
            .into());
        }
    }
    Ok(preview)
}
