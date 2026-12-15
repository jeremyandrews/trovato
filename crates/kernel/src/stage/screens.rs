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
    DiscardPreview, PublishedItem, StagePublishSummary, StageRequestError, StageReview,
    StaleReview, resolution_from,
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

/// One item a publish changed, as Live had it before the publish and after.
#[derive(Debug, Clone, Serialize)]
pub struct PublishedComparison {
    /// The item, as the publish record names it.
    pub item: PublishedItem,
    /// Live's revision before the publish.
    pub before: CompareSide,
    /// Live's revision after it: the one the publish made current.
    pub after: CompareSide,
    /// Field by field, before to after.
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
    /// Every row the discard removes, for an entry of the kernel's own
    /// kinds: what [`StageService::discard_entry`] is given back to remove
    /// exactly this. `None` for a kind registered beyond them, which answers
    /// for its own discard.
    pub removes: Option<DiscardPreview>,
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
            let last_publish = self
                .recent_publishes(stage.id, Some(1))
                .await?
                .into_iter()
                .next();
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
        // One read: the review checked and the review shown are of the same
        // moment, so nothing saved between two reads can reach the confirm
        // step unchecked.
        let loaded = self.load_for_review(stage_id).await?;
        confirm_from(
            &loaded,
            stage_id,
            viewer.can(crate::content::USE_STAGES),
            reviewed,
            reviewed_fingerprint,
            chosen,
        )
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

    /// Item `item_id` as publish `publish_id` of stage `stage_id` changed
    /// it on Live: the revision Live had before, then the one it has after,
    /// in that order whatever their times (a publish makes a revision
    /// current that can be older than the Live edit it overwrote). Each cut
    /// to the fields `viewer` may see. An item the publish did not change on
    /// Live (new, or deleted and gone with its revisions) has no such
    /// comparison: not found.
    pub async fn compare_published(
        &self,
        stage_id: Uuid,
        publish_id: Uuid,
        item_id: Uuid,
        viewer: &UserContext,
        items: &ItemService,
        types: &ContentTypeRegistry,
    ) -> Result<PublishedComparison> {
        let key = format!("item:{item_id}");
        let record = self
            .publish_record(publish_id)
            .await?
            .filter(|r| r.stage_id == stage_id)
            .ok_or_else(|| no_entry(&key))?;
        let published = record
            .items
            .into_iter()
            .find(|i| i.item_id == item_id)
            .ok_or_else(|| no_entry(&key))?;
        let (Some(before), Some(after)) = (
            published.live_revision_before,
            published.live_revision_after,
        ) else {
            return Err(no_entry(&key));
        };
        let (item, revisions) = self
            .revisions_for(items, item_id, &[before, after], viewer, &key)
            .await?;
        let side = |id: Uuid| {
            revisions
                .iter()
                .find(|r| r.id == id)
                .ok_or_else(|| no_entry(&key))
        };
        let (from, to) = (side(before)?, side(after)?);
        let definitions = types
            .get(&item.item_type)
            .map(|t| t.fields)
            .unwrap_or_default();
        let comparison = compare_revisions(
            &from.title,
            &from.fields,
            &to.title,
            &to.fields,
            &definitions,
        );
        let make = |r: &StagedRevision, url: Option<String>| CompareSide {
            title: r.title.clone(),
            revision_id: Some(r.id),
            created: Some(r.created),
            url,
        };
        Ok(PublishedComparison {
            before: make(from, None),
            after: make(to, Some(groups::live_item_url(item_id))),
            item: published,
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
        let (goes_with, removes) = match groups::owner_of(key) {
            groups::Owner::Registered(kind) => {
                (kind.discard_preview(self, &review, key).await?, None)
            }
            groups::Owner::Kernel => {
                let preview = self.discard_preview(stage_id, key).await?;
                (
                    groups::describe_discard(&review, key, &preview),
                    Some(preview),
                )
            }
        };
        Ok(EntryDiscard {
            entry,
            group_heading,
            goes_with,
            removes,
        })
    }

    /// Discard the entry `key` from stage `stage_id` as `user`. Live is
    /// never touched. Who answers is [`groups::owner_of`]'s: a key the
    /// kernel's own kinds claim (`item:`, `revision:`, `url_alias:`,
    /// `menu_link:`, `deletion:`), or no kind, is discarded as
    /// [`StageService::discard`] does, and the answer is its
    /// [`DiscardOutcome`](super::review::DiscardOutcome); a key a kind
    /// registered beyond them claims is discarded by that kind, and the
    /// answer is `{"discarded": key}`. `expected`, an
    /// [`EntryDiscard::removes`] shown before, makes the kernel's discard
    /// remove exactly that or nothing ([`super::review::DiscardChanged`]). The `stage_discard` tool and the discard screen
    /// both come here.
    pub async fn discard_entry(
        &self,
        stage_id: Uuid,
        key: &str,
        user: &UserContext,
        expected: Option<&DiscardPreview>,
    ) -> Result<serde_json::Value> {
        if let groups::Owner::Registered(kind) = groups::owner_of(key) {
            super::service::refuse_site_host("discard")?;
            super::service::refuse_live(stage_id)?;
            kind.discard(self, stage_id, user, key).await?;
            return Ok(serde_json::json!({ "discarded": key }));
        }
        let outcome = self
            .discard_expecting(stage_id, user, key, expected)
            .await?;
        serde_json::to_value(outcome).context("failed to serialize the discard")
    }
}

/// The confirm step on one read of the stage: the review under `reviewed`
/// is checked against `reviewed_fingerprint`, and the review under `chosen`
/// is planned from the same rows. A mismatch is a [`StaleReview`] carrying
/// the review under `chosen`.
fn confirm_from(
    loaded: &super::service::Loaded,
    stage_id: Uuid,
    sees_stages: bool,
    reviewed: &ConflictResolution,
    reviewed_fingerprint: &str,
    chosen: &ConflictResolution,
) -> Result<StageReview> {
    let then = loaded.review(stage_id, reviewed, sees_stages);
    let now = if reviewed == chosen {
        then.clone()
    } else {
        loaded.review(stage_id, chosen, sees_stages)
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::stage::plan::{LiveCurrent, LiveItem, LiveState, PendingRevision, PublishSnapshot};

    /// A Live item whose pending revision started from a revision Live has
    /// since replaced: one conflict, so Skip and Overwrite plan differently.
    fn loaded() -> super::super::service::Loaded {
        let live = Uuid::from_u128(1);
        let snapshot = PublishSnapshot {
            stage_id: Uuid::from_u128(99),
            revisions: vec![PendingRevision {
                item: live,
                group: live,
                revision: Uuid::from_u128(10),
                base: Some(Uuid::from_u128(20)),
                staged_at: 100,
                title: "Page".into(),
            }],
            live: LiveState {
                items: vec![LiveItem {
                    id: live,
                    group: live,
                    changed: 200,
                    title: "Page".into(),
                }],
                current: vec![LiveCurrent {
                    item: live,
                    revision: Some(Uuid::from_u128(21)),
                }],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        super::super::service::Loaded {
            snapshot,
            details: Default::default(),
        }
    }

    #[test]
    fn the_confirm_step_checks_and_shows_one_read_of_the_stage() {
        let loaded = loaded();
        let stage = Uuid::from_u128(99);
        let skip = resolution_from(&[], false);
        let overwrite = resolution_from(&[format!("item:{}", Uuid::from_u128(1))], false);
        let reviewed = loaded.review(stage, &skip, true);

        // Choices changed since the review: the review checked and the
        // review shown are both of this one read.
        let shown = confirm_from(
            &loaded,
            stage,
            true,
            &skip,
            &reviewed.fingerprint,
            &overwrite,
        )
        .expect("the review is current");
        assert_eq!(
            shown.fingerprint,
            loaded.review(stage, &overwrite, true).fingerprint
        );
        assert_ne!(shown.fingerprint, reviewed.fingerprint);

        // A fingerprint this read does not give is stale, and the review
        // carried back is the stage as read, under the new choices.
        let err = confirm_from(&loaded, stage, true, &skip, "not-this-one", &overwrite)
            .expect_err("stale");
        let stale = err.downcast_ref::<StaleReview>().expect("a stale review");
        assert_eq!(stale.review.fingerprint, shown.fingerprint);
    }
}
