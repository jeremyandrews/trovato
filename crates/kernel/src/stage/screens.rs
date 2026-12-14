//! What the stage screens ask of [`StageService`] beyond a review (B430):
//! the overview of every stage, the confirm step's check, the compare of one
//! entry, and the discard of one entry through the kind that claims it. Each
//! answers by entry key, never by kind, so a screen built on these knows no
//! kind.

use anyhow::{Context, Result};
use serde::Serialize;
use uuid::Uuid;

use super::groups::{self, CompareSpec, ReviewEntry, ReviewGroup};
use super::review::{
    DiscardTarget, StagePublishSummary, StageRequestError, StageReview, StaleReview,
    resolution_from,
};
use super::{ConflictResolution, StageService};
use crate::content::revision_compare::{RevisionComparison, compare_revisions};
use crate::content::{ContentTypeRegistry, ItemService};
use crate::models::Item;
use crate::models::stage::{LIVE_STAGE_ID, Stage};
use crate::tap::UserContext;

/// One stage as the stages list shows it.
#[derive(Debug, Clone, Serialize)]
pub struct StageOverview {
    /// The stage.
    pub id: Uuid,
    /// Its label.
    pub label: String,
    /// Its machine name.
    pub machine_name: String,
    /// Entries across every group.
    pub changes: usize,
    /// Conflicts that need a decision.
    pub conflicts: usize,
    /// Its latest publish, if any.
    pub last_publish: Option<StagePublishSummary>,
}

/// One side of a compare.
#[derive(Debug, Clone, Serialize)]
pub struct CompareSide {
    /// The title on this side.
    pub title: String,
    /// The revision, for an item.
    pub revision_id: Option<Uuid>,
    /// When it was made (Unix seconds), for a revision.
    pub created: Option<i64>,
    /// Where it is seen.
    pub url: Option<String>,
}

/// One entry compared with Live.
#[derive(Debug, Clone, Serialize)]
pub struct EntryComparison {
    /// The entry.
    pub entry: ReviewEntry,
    /// The heading of its group.
    pub group_heading: String,
    /// Live's side; `None` when it is not on Live yet.
    pub live: Option<CompareSide>,
    /// The stage's side; `None` when the stage removes it.
    pub staged: Option<CompareSide>,
    /// Field by field, Live to stage.
    pub comparison: RevisionComparison,
}

/// What a discard of one entry would take, for its confirm step.
#[derive(Debug, Clone, Serialize)]
pub struct EntryDiscard {
    /// The entry.
    pub entry: ReviewEntry,
    /// The heading of its group.
    pub group_heading: String,
    /// What else goes from the stage with it, each in words.
    pub goes_with: Vec<String>,
}

/// The entry `key` of `groups`, with its group's heading.
fn find_entry(groups: &[ReviewGroup], key: &str) -> Option<(String, ReviewEntry)> {
    groups.iter().find_map(|g| {
        g.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| (g.heading.clone(), e.clone()))
    })
}

/// One revision a compare reads: Live's or the stage's.
#[derive(Debug, Clone, sqlx::FromRow)]
struct StagedRevision {
    id: Uuid,
    title: String,
    fields: serde_json::Value,
    created: i64,
}

fn no_entry(key: &str) -> anyhow::Error {
    StageRequestError::NotFound(format!("the stage holds no '{key}'")).into()
}

impl StageService {
    /// The item `item_id` and its revisions `ids` (Live's current one, a
    /// stage's pending one), each cut to the fields `viewer` may view. Read
    /// as the revision pages read history: the item answers to `view`
    /// (refused: not found) and then to reading revisions. A pending
    /// revision is not in the item's Live history, so it is read here by
    /// id, scoped to the item.
    async fn revisions_for(
        &self,
        items: &ItemService,
        item_id: Uuid,
        ids: &[Uuid],
        viewer: &UserContext,
        key: &str,
    ) -> Result<(Item, Vec<StagedRevision>)> {
        let item = items.load(item_id).await?.ok_or_else(|| no_entry(key))?;
        if !items.check_access(&item, "view", viewer).await? {
            return Err(no_entry(key));
        }
        if !items.may_read_revisions(&item, viewer).await? {
            return Err(StageRequestError::Refused(
                "you may not read this item's revisions".to_string(),
            )
            .into());
        }
        let mut revisions: Vec<StagedRevision> = sqlx::query_as(
            "SELECT id, title, fields, created FROM item_revision \
             WHERE item_id = $1 AND id = ANY($2)",
        )
        .bind(item_id)
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .context("failed to load the revisions to compare")?;
        let mut names: Vec<String> = revisions
            .iter()
            .filter_map(|r| r.fields.as_object())
            .flat_map(|o| o.keys().cloned())
            .collect();
        names.sort();
        names.dedup();
        if !names.is_empty() {
            let visible: std::collections::HashSet<String> = items
                .accessible_fields_of(viewer, &item, &names, "view")
                .await
                .into_iter()
                .collect();
            for revision in &mut revisions {
                if let Some(fields) = revision.fields.as_object_mut() {
                    fields.retain(|name, _| visible.contains(name));
                }
            }
        }
        Ok((item, revisions))
    }

    /// Every stage but Live with what it holds, in the stages' order: how
    /// many entries, how many conflicts (planned with every conflict
    /// skipped), and its latest publish.
    pub async fn overview(&self, viewer: &UserContext) -> Result<Vec<StageOverview>> {
        let mut out = Vec::new();
        for stage in Stage::list_all(&self.pool).await? {
            if stage.id == LIVE_STAGE_ID {
                continue;
            }
            // A stage deleted since the list was read is left out.
            let review = match self
                .review(stage.id, viewer, &resolution_from(&[], false))
                .await
            {
                Ok(review) => review,
                Err(e)
                    if matches!(
                        e.downcast_ref::<StageRequestError>(),
                        Some(StageRequestError::NotFound(_))
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            let changes = review.groups().iter().map(|g| g.entries.len()).sum();
            let last_publish = self.publishes(stage.id).await?.into_iter().next();
            out.push(StageOverview {
                id: stage.id,
                label: stage.label,
                machine_name: stage.machine_name,
                changes,
                conflicts: review.conflicts.len(),
                last_publish,
            });
        }
        Ok(out)
    }

    /// The confirm step: the review of `stage_id` under `chosen`, if the
    /// stage is still what was reviewed under `reviewed` with the
    /// fingerprint `reviewed_fingerprint`; else a [`StaleReview`] with the
    /// stage as it is now under `chosen`. Writes nothing.
    pub async fn confirm(
        &self,
        stage_id: Uuid,
        viewer: &UserContext,
        reviewed: &ConflictResolution,
        reviewed_fingerprint: &str,
        chosen: &ConflictResolution,
    ) -> Result<StageReview> {
        let then = self.review(stage_id, viewer, reviewed).await?;
        let now = if reviewed == chosen {
            then.clone()
        } else {
            self.review(stage_id, viewer, chosen).await?
        };
        if then.fingerprint != reviewed_fingerprint {
            return Err(StaleReview {
                expected: reviewed_fingerprint.to_string(),
                review: Box::new(now),
            }
            .into());
        }
        Ok(now)
    }

    /// The entry `key` of stage `stage_id` compared with Live, for `viewer`:
    /// an item's Live revision with its staged one, each cut to the fields
    /// `viewer` may see, or the values the review holds of another kind.
    pub async fn compare(
        &self,
        stage_id: Uuid,
        key: &str,
        viewer: &UserContext,
        items: &ItemService,
        types: &ContentTypeRegistry,
    ) -> Result<EntryComparison> {
        let review = self
            .review(stage_id, viewer, &resolution_from(&[], false))
            .await?;
        let (group_heading, entry) =
            find_entry(&review.groups(), key).ok_or_else(|| no_entry(key))?;
        let spec = entry.compare.clone().ok_or_else(|| no_entry(key))?;
        let (live, staged, comparison) = match spec {
            CompareSpec::Revisions {
                item_id,
                live,
                staged,
            } => {
                let ids: Vec<Uuid> = live.into_iter().chain(staged).collect();
                let loaded = self
                    .revisions_for(items, item_id, &ids, viewer, key)
                    .await?;
                let side =
                    |id: Option<Uuid>| id.and_then(|id| loaded.1.iter().find(|r| r.id == id));
                let (from, to) = (side(live), side(staged));
                let empty = serde_json::Value::Object(Default::default());
                let definitions = types
                    .get(&loaded.0.item_type)
                    .map(|t| t.fields)
                    .unwrap_or_default();
                let comparison = compare_revisions(
                    from.map_or("", |r| r.title.as_str()),
                    from.map_or(&empty, |r| &r.fields),
                    to.map_or("", |r| r.title.as_str()),
                    to.map_or(&empty, |r| &r.fields),
                    &definitions,
                );
                let make = |r: &StagedRevision, url: Option<String>| CompareSide {
                    title: r.title.clone(),
                    revision_id: Some(r.id),
                    created: Some(r.created),
                    url,
                };
                (
                    from.map(|r| make(r, entry.live_url.clone())),
                    to.map(|r| make(r, entry.stage_url.clone())),
                    comparison,
                )
            }
            CompareSpec::Values {
                title,
                live,
                staged,
            } => {
                let empty = serde_json::Value::Object(Default::default());
                let comparison = compare_revisions(
                    &title,
                    live.as_ref().unwrap_or(&empty),
                    &title,
                    staged.as_ref().unwrap_or(&empty),
                    &[],
                );
                let side = |url: Option<String>| CompareSide {
                    title: title.clone(),
                    revision_id: None,
                    created: None,
                    url,
                };
                (
                    live.map(|_| side(entry.live_url.clone())),
                    staged.map(|_| side(entry.stage_url.clone())),
                    comparison,
                )
            }
        };
        Ok(EntryComparison {
            entry,
            group_heading,
            live,
            staged,
            comparison,
        })
    }

    /// What discarding the entry `key` from stage `stage_id` would take, as
    /// the kind that claims it says. Writes nothing.
    pub async fn discard_entry_preview(
        &self,
        stage_id: Uuid,
        key: &str,
        viewer: &UserContext,
    ) -> Result<EntryDiscard> {
        let review = self
            .review(stage_id, viewer, &resolution_from(&[], false))
            .await?;
        let (group_heading, entry) =
            find_entry(&review.groups(), key).ok_or_else(|| no_entry(key))?;
        let kind = groups::kind_of(key).ok_or_else(|| no_entry(key))?;
        let goes_with = kind.discard_preview(self, &review, key).await?;
        Ok(EntryDiscard {
            entry,
            group_heading,
            goes_with,
        })
    }

    /// Discard the entry `key` from stage `stage_id` as `user`. Live is
    /// never touched. A key the kernel's own kinds name (`item:`,
    /// `url_alias:`, `menu_link:`, `deletion:`) is discarded as
    /// [`StageService::discard`] does, and the answer is its
    /// [`DiscardOutcome`](super::review::DiscardOutcome); a key another
    /// registered kind claims is discarded by that kind, and the answer is
    /// `{"discarded": key}`. The `stage_discard` tool and the discard screen
    /// both come here.
    pub async fn discard_entry(
        &self,
        stage_id: Uuid,
        key: &str,
        user: &UserContext,
    ) -> Result<serde_json::Value> {
        if DiscardTarget::parse(key).is_err()
            && let Some(kind) = groups::kind_of(key)
        {
            super::service::refuse_blog_host("discard")?;
            super::service::refuse_live(stage_id)?;
            kind.discard(self, stage_id, user, key).await?;
            return Ok(serde_json::json!({ "discarded": key }));
        }
        let outcome = self.discard(stage_id, user, key).await?;
        serde_json::to_value(outcome).context("failed to serialize the discard")
    }
}
