//! Where each of a page of items is changed beside Live (B431): the stages
//! holding a pending revision of it, the stage it was created in, the
//! stages recording its deletion, and for each whether Live changed after it
//! was staged and whether another stage also changes it.
//!
//! [`StageService::item_stage_status`] answers for a whole page in one
//! query. The conflicts are not decided here: for each stage the rows found
//! are put into a [`PublishSnapshot`] and [`plan::detect_conflicts`], the
//! function a publish plans with, decides them, so a notice on the edit form
//! or the content list never says something the publish screen does not.
//!
//! Each answer is an entry key and a group kind, as a review's
//! [`ReviewGroup`](super::groups::ReviewGroup) entry is: a later kind of
//! staged entry reports through the same call.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use super::ConflictType;
use super::StageService;
use super::groups::kind_of;
use super::hosted::ItemDeletion;
use super::plan::{
    self, Deletion, HostedTranslation, ITEM, LiveCurrent, LiveItem, OtherStageTouch, OtherTouch,
    PendingRevision, PublishSnapshot, StagedItem,
};
use super::review::StageRequestError;
use super::review::{
    ANOTHER_STAGE, ConflictCode, ItemChange, REVISION, deletion_key, resolution_from, spoken_date,
};
use crate::models::stage::LIVE_STAGE_ID;
use crate::tap::UserContext;

/// A Live edit made after a stage's change was staged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveChange {
    /// When Live changed (Unix seconds).
    pub at: i64,
    /// The date in words, as the publish screen writes it.
    pub on: String,
    /// Who made Live's current revision, when it records them.
    pub by: Option<String>,
}

/// One stage's change to an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemStageEntry {
    /// The stage.
    pub stage_id: Uuid,
    /// Its label for a viewer who may use stages, else "another stage".
    pub stage: String,
    /// Whether `stage` is the stage's own label.
    pub named: bool,
    /// The entry's key on the stage's review: `revision:{id}`, `item:{id}`
    /// or `deletion:item:{id}`.
    pub key: String,
    /// The kind of the review group the entry is in (`items`, `deletions`).
    pub group_kind: String,
    /// The item the entry is about (the item asked for, or another item of
    /// the same logical item).
    pub item_id: Uuid,
    /// New on the stage, a change of a Live item, or a deletion of one.
    pub change: ItemChange,
    /// When it was staged.
    pub staged_at: i64,
    /// Live changed after it was staged: what the publish will ask about.
    pub live_changed: Option<LiveChange>,
    /// The conflicts the publish of this stage reports on it.
    pub conflicts: Vec<ConflictCode>,
    /// The other stages that also change it, as the conflict names them.
    pub other_stages: Vec<Uuid>,
}

impl ItemStageEntry {
    /// Whether publishing this stage will ask for a decision on it.
    pub fn needs_decision(&self) -> bool {
        !self.conflicts.is_empty()
    }
}

/// The entries of a page of items, by the item asked for.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ItemStageStatus {
    /// Each item asked for that some stage changes, with its entries in
    /// stage label order.
    pub items: HashMap<Uuid, Vec<ItemStageEntry>>,
}

impl ItemStageStatus {
    /// The entries of `item`; none when no stage changes it.
    pub fn of(&self, item: Uuid) -> &[ItemStageEntry] {
        self.items.get(&item).map_or(&[], Vec::as_slice)
    }
}

/// How many changes a stage holds, and how many need a decision: what the
/// stage indicator's review link says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct StageCounts {
    /// Entries across every group.
    pub changes: usize,
    /// Conflicts, one per decision the review page asks.
    pub decisions: usize,
}

/// One row the status query returns.
#[derive(Debug, Clone)]
struct Row_ {
    kind: String,
    stage: Uuid,
    stage_label: Option<String>,
    item_id: Uuid,
    group: Uuid,
    item_stage: Uuid,
    revision: Option<Uuid>,
    base: Option<Uuid>,
    at: i64,
    staged_title: String,
    live_title: String,
    live_changed: i64,
    current_revision: Option<Uuid>,
    live_by: Option<String>,
    /// Of a deletion: the item's translations added or changed after it was
    /// recorded, which make it a conflict, each with when it changed.
    translated_since: Vec<(Uuid, i64)>,
    /// Of a deletion: the other stages with a revision of one of the item's
    /// translations.
    translated_on: Vec<Uuid>,
}

/// The rows of every stage that changes any item of the logical items of
/// `$1`: pending revisions, deletion records and new items, each with its
/// item, its item's current revision's author, and the stage's label.
const STATUS_SQL: &str = "\
WITH g AS (SELECT DISTINCT item_group_id FROM item WHERE id = ANY($1)), \
m AS (SELECT i.id, i.item_group_id, i.stage_id, i.changed, i.title, i.created, \
      i.current_revision_id FROM item i JOIN g ON g.item_group_id = i.item_group_id), \
t AS ( \
  SELECT 'revision' AS kind, p.stage_id AS stage, p.item_id, p.revision_id, \
         p.base_revision_id, p.staged_at AS at, r.title AS staged_title, \
         NULL::text AS base_version, NULL::jsonb AS translations, \
         NULL::uuid[] AS translated_on \
  FROM stage_item_revision p JOIN m ON m.id = p.item_id \
  JOIN item_revision r ON r.id = p.revision_id \
  UNION ALL \
  SELECT 'deletion', sd.stage_id, m.id, NULL, sd.base_revision_id, sd.deleted_at, m.title, \
         sd.base_version, \
         (SELECT jsonb_agg(jsonb_build_array(w.id, w.current_revision_id, w.changed) ORDER BY w.id) \
          FROM item w WHERE w.kind = 8 AND w.host_id = m.id), \
         ARRAY(SELECT DISTINCT p.stage_id FROM stage_item_revision p \
               JOIN item w ON w.id = p.item_id \
               WHERE w.kind = 8 AND w.host_id = m.id AND p.stage_id <> sd.stage_id) \
  FROM stage_deletion sd JOIN m ON sd.entity_type = 'item' AND sd.entity_id = m.id::text \
  UNION ALL \
  SELECT 'item', m.stage_id, m.id, NULL, NULL, m.created, m.title, NULL, NULL, NULL \
  FROM m WHERE m.stage_id <> $2) \
SELECT t.kind, t.stage, ct.label AS stage_label, t.item_id, m.item_group_id, \
       m.stage_id AS item_stage, t.revision_id, t.base_revision_id, t.at, t.staged_title, \
       m.title AS live_title, m.changed AS live_changed, m.current_revision_id, u.name AS live_by, \
       t.base_version, t.translations, t.translated_on \
FROM t JOIN m ON m.id = t.item_id \
LEFT JOIN category_tag ct ON ct.id = t.stage AND ct.category_id = 'stages' \
LEFT JOIN item_revision cr ON cr.id = m.current_revision_id \
LEFT JOIN users u ON u.id = cr.author_id \
ORDER BY t.stage, t.item_id, t.kind";

impl StageService {
    /// Where each of `item_ids` is changed beside Live, for `viewer`: the
    /// stages holding a pending revision of it, the stage it is new in, and
    /// the stages recording its deletion; for each, whether Live changed
    /// after it was staged and which other stages also change it. One
    /// query, whatever the number of items; a stage is named only to a
    /// viewer who may use stages.
    ///
    /// The conflicts are [`plan::detect_conflicts`]'s, on a snapshot of
    /// each stage limited to these items, so they are the ones the stage's
    /// publish reports for them.
    pub async fn item_stage_status(
        &self,
        item_ids: &[Uuid],
        viewer: &UserContext,
    ) -> Result<ItemStageStatus> {
        if item_ids.is_empty() {
            return Ok(ItemStageStatus::default());
        }
        let rows = sqlx::query(STATUS_SQL)
            .bind(item_ids)
            .bind(LIVE_STAGE_ID)
            .fetch_all(&self.pool)
            .await
            .context("failed to read where the items are staged")?;
        let rows: Vec<Row_> = rows
            .iter()
            .map(|r| Row_ {
                translated_since: translated_since(
                    &ItemDeletion {
                        item: r.get("item_id"),
                        deleted_at: r.get("at"),
                        based: r.get::<Option<Uuid>, _>("base_revision_id").is_some(),
                        translations: r.get("base_version"),
                    },
                    r.get("translations"),
                ),
                translated_on: r
                    .get::<Option<Vec<Uuid>>, _>("translated_on")
                    .unwrap_or_default(),
                kind: r.get("kind"),
                stage: r.get("stage"),
                stage_label: r.get("stage_label"),
                item_id: r.get("item_id"),
                group: r.get("item_group_id"),
                item_stage: r.get("item_stage"),
                revision: r.get("revision_id"),
                base: r.get("base_revision_id"),
                at: r.get("at"),
                staged_title: r.get("staged_title"),
                live_title: r.get("live_title"),
                live_changed: r.get("live_changed"),
                current_revision: r.get("current_revision_id"),
                live_by: r.get("live_by"),
            })
            .collect();
        Ok(status_of(
            item_ids,
            &rows,
            viewer.can(crate::content::USE_STAGES),
            chrono::Utc::now().timestamp(),
        ))
    }

    /// How many changes `stage_id` holds and how many need a decision, as
    /// its review page counts them (every conflict skipped). `None` when
    /// there is no review to open: Live, a stage that does not exist, or a
    /// review refused here (on a site's own host), so a caller never offers
    /// a review that would be refused as an empty one.
    pub async fn stage_counts(
        &self,
        stage_id: Uuid,
        viewer: &UserContext,
    ) -> Result<Option<StageCounts>> {
        if stage_id == LIVE_STAGE_ID {
            return Ok(None);
        }
        let review = match self
            .review(stage_id, viewer, &resolution_from(&[], false))
            .await
        {
            Ok(review) => review,
            Err(e)
                if matches!(
                    e.downcast_ref::<StageRequestError>(),
                    Some(StageRequestError::NotFound(_) | StageRequestError::Refused(_))
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let groups = review.groups();
        Ok(Some(StageCounts {
            changes: groups.iter().map(|g| g.entries.len()).sum(),
            decisions: review.summary(&groups).conflicts,
        }))
    }
}

/// The translations of `translations` (a list of `[id, current revision,
/// changed]`) that `deletion` does not know as they are, with when each changed.
fn translated_since(
    deletion: &ItemDeletion,
    translations: Option<serde_json::Value>,
) -> Vec<(Uuid, i64)> {
    let translations: Vec<(Uuid, Option<Uuid>, i64)> = translations
        .and_then(|t| serde_json::from_value(t).ok())
        .unwrap_or_default();
    translations
        .into_iter()
        .filter(|(id, revision, changed)| deletion.precedes(*id, *revision, *changed))
        .map(|(id, _, changed)| (id, changed))
        .collect()
}

/// The status of `item_ids` from the query's `rows`, deciding each stage's
/// conflicts with the publish's own rules. `named` says whether the viewer
/// may see stage names; `now` is for the dates in words.
fn status_of(item_ids: &[Uuid], rows: &[Row_], named: bool, now: i64) -> ItemStageStatus {
    // Live's side, shared by every stage's snapshot.
    let mut live_items: BTreeMap<Uuid, LiveItem> = BTreeMap::new();
    for r in rows {
        if r.item_stage == LIVE_STAGE_ID {
            live_items.entry(r.item_id).or_insert_with(|| LiveItem {
                id: r.item_id,
                group: r.group,
                changed: r.live_changed,
                title: r.live_title.clone(),
            });
        }
    }
    let stages: BTreeSet<Uuid> = rows
        .iter()
        .map(|r| r.stage)
        .filter(|s| *s != LIVE_STAGE_ID)
        .collect();

    // The items asked for, by logical item: an entry about any item of the
    // group is reported for each.
    let mut asked_by_group: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for id in item_ids {
        if let Some(r) = rows.iter().find(|r| r.item_id == *id) {
            asked_by_group.entry(r.group).or_default().push(*id);
        }
    }

    let mut out = ItemStageStatus::default();
    for stage in stages {
        let mine: Vec<&Row_> = rows.iter().filter(|r| r.stage == stage).collect();
        // A stage that no longer exists has nothing to publish.
        let Some(label) = mine.iter().find_map(|r| r.stage_label.clone()) else {
            continue;
        };
        let snapshot = snapshot_of(stage, &mine, rows, &live_items);
        let only_translated = plan::only_translated_since(&snapshot);
        let conflicts = plan::detect_conflicts(&snapshot);
        let mut codes: HashMap<Uuid, Vec<(ConflictCode, Option<Vec<Uuid>>)>> = HashMap::new();
        for c in conflicts.iter().filter(|c| c.entity_type == ITEM) {
            let Ok(id) = Uuid::parse_str(&c.entity_id) else {
                continue;
            };
            let entry = match &c.conflict_type {
                ConflictType::CrossStage { other_stages } => {
                    (ConflictCode::CrossStage, Some(other_stages.clone()))
                }
                ConflictType::LiveModified { .. } => (ConflictCode::LiveModified, None),
                ConflictType::MissingTarget { .. } => (ConflictCode::MissingTarget, None),
                ConflictType::NeededBySkipped { .. } => (ConflictCode::NeededBySkipped, None),
            };
            codes.entry(id).or_default().push(entry);
        }
        for r in mine {
            let (key, change) = match r.kind.as_str() {
                "revision" => (format!("{REVISION}:{}", r.item_id), ItemChange::Changed),
                "deletion" => (
                    deletion_key(ITEM, &r.item_id.to_string()),
                    ItemChange::Deleted,
                ),
                _ => (format!("{ITEM}:{}", r.item_id), ItemChange::New),
            };
            let found = codes.get(&r.item_id).cloned().unwrap_or_default();
            let mut conflict_codes: Vec<ConflictCode> = found.iter().map(|(c, _)| *c).collect();
            conflict_codes.sort();
            conflict_codes.dedup();
            let mut other_stages: Vec<Uuid> = found
                .iter()
                .filter_map(|(_, o)| o.clone())
                .flatten()
                .collect();
            other_stages.sort();
            other_stages.dedup();
            let live_changed = conflict_codes
                .contains(&ConflictCode::LiveModified)
                .then(|| live_items.get(&r.item_id))
                .flatten()
                .map(|live| {
                    // The item's own author did not make a later translation.
                    let translated = r
                        .translated_since
                        .iter()
                        .map(|(_, at)| *at)
                        .max()
                        .filter(|_| only_translated.contains(&r.item_id));
                    let at = translated.unwrap_or(live.changed);
                    LiveChange {
                        at,
                        on: spoken_date(at, now),
                        by: r.live_by.clone().filter(|_| translated.is_none()),
                    }
                });
            let entry = ItemStageEntry {
                stage_id: stage,
                stage: if named {
                    label.clone()
                } else {
                    ANOTHER_STAGE.to_string()
                },
                named,
                group_kind: kind_of(&key)
                    .map(|k| k.kind().to_string())
                    .unwrap_or_default(),
                key,
                item_id: r.item_id,
                change,
                staged_at: r.at,
                live_changed,
                conflicts: conflict_codes,
                other_stages,
            };
            for asked in asked_by_group.get(&r.group).into_iter().flatten() {
                out.items.entry(*asked).or_default().push(entry.clone());
            }
        }
    }
    for entries in out.items.values_mut() {
        entries.sort_by(|a, b| a.stage.cmp(&b.stage).then(a.key.cmp(&b.key)));
    }
    out
}

/// What publishing `stage` would read of these items, as the publish loads
/// it (`execute::load`), limited to the rows of the query: the stage's new
/// items, pending revisions and deletions, Live's items, the current
/// revision of each Live item it revises, and the other stages' revisions
/// and deletions of the same logical items.
fn snapshot_of(
    stage: Uuid,
    mine: &[&Row_],
    rows: &[Row_],
    live_items: &BTreeMap<Uuid, LiveItem>,
) -> PublishSnapshot {
    let mut snapshot = PublishSnapshot {
        stage_id: stage,
        ..PublishSnapshot::default()
    };
    let mut current_of: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    for r in mine {
        match r.kind.as_str() {
            "revision" => {
                if let Some(revision) = r.revision {
                    snapshot.revisions.push(PendingRevision {
                        item: r.item_id,
                        group: r.group,
                        revision,
                        base: r.base,
                        staged_at: r.at,
                        title: r.staged_title.clone(),
                    });
                }
                if r.item_stage == LIVE_STAGE_ID && current_of.insert(r.item_id) {
                    snapshot.live.current.push(LiveCurrent {
                        item: r.item_id,
                        revision: r.current_revision,
                    });
                }
            }
            "deletion" => {
                snapshot.deletions.push(Deletion::Item {
                    id: r.item_id,
                    deleted_at: r.at,
                    base: r.base,
                });
                snapshot
                    .translations
                    .extend(r.translated_since.iter().map(|(id, _)| HostedTranslation {
                        original: r.item_id,
                        id: *id,
                        since_deletion: true,
                        ..HostedTranslation::default()
                    }));
                // A deletion against a known revision (B432) is checked by
                // the item's current one, as the publish loads it.
                if r.base.is_some() && r.item_stage == LIVE_STAGE_ID && current_of.insert(r.item_id)
                {
                    snapshot.live.current.push(LiveCurrent {
                        item: r.item_id,
                        revision: r.current_revision,
                    });
                }
            }
            _ => snapshot.items.push(StagedItem {
                id: r.item_id,
                group: r.group,
                staged_at: r.at,
                title: r.staged_title.clone(),
            }),
        }
    }
    snapshot.live.items = live_items.values().cloned().collect();
    let mut touches: BTreeSet<(Uuid, Uuid)> = BTreeSet::new();
    for r in rows {
        if r.stage != stage
            && r.stage != LIVE_STAGE_ID
            && (r.kind == "revision" || r.kind == "deletion")
        {
            touches.insert((r.stage, r.group));
        }
        if r.stage == stage {
            touches.extend(
                r.translated_on
                    .iter()
                    .filter(|other| **other != LIVE_STAGE_ID)
                    .map(|other| (*other, r.group)),
            );
        }
    }
    snapshot.other_stages = touches
        .into_iter()
        .map(|(stage_id, group)| OtherStageTouch {
            stage_id,
            touch: OtherTouch::ItemGroup { group },
        })
        .collect();
    snapshot
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn row(kind: &str, stage: Uuid, item: Uuid, at: i64) -> Row_ {
        Row_ {
            kind: kind.to_string(),
            stage,
            stage_label: Some(format!("Stage {}", &stage.simple().to_string()[..4])),
            item_id: item,
            group: item,
            item_stage: LIVE_STAGE_ID,
            revision: Some(Uuid::now_v7()),
            base: None,
            at,
            staged_title: "Title".to_string(),
            live_title: "Title".to_string(),
            live_changed: 100,
            current_revision: None,
            live_by: Some("anna".to_string()),
            translated_since: Vec::new(),
            translated_on: Vec::new(),
        }
    }

    #[test]
    fn a_deletion_whose_item_was_translated_since_is_in_conflict() {
        let (stage, other) = (Uuid::now_v7(), Uuid::now_v7());
        let item = Uuid::now_v7();
        let mut deletion = row("deletion", stage, item, 500);
        deletion.translated_since = vec![(Uuid::now_v7(), 550)];
        let status = status_of(&[item], &[deletion.clone()], true, 600);
        assert_eq!(
            status.of(item)[0].conflicts,
            vec![ConflictCode::LiveModified]
        );
        // When the words changed, by nobody rather than by the item's author.
        let live = status.of(item)[0].live_changed.clone().unwrap();
        assert_eq!((live.at, live.by), (550, None));
        deletion.translated_since.clear();
        deletion.translated_on = vec![other];
        let status = status_of(&[item], &[deletion], true, 600);
        let entry = &status.of(item)[0];
        assert_eq!(entry.conflicts, vec![ConflictCode::CrossStage]);
        assert_eq!(entry.other_stages, vec![other]);
    }

    #[test]
    fn a_revision_whose_base_is_not_live_current_is_live_modified() {
        let stage = Uuid::now_v7();
        let item = Uuid::now_v7();
        let mut r = row("revision", stage, item, 50);
        r.base = Some(Uuid::now_v7());
        r.current_revision = Some(Uuid::now_v7());
        let status = status_of(&[item], &[r], true, 200);
        let entries = status.of(item);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].conflicts, vec![ConflictCode::LiveModified]);
        let live = entries[0].live_changed.as_ref().unwrap();
        assert_eq!(live.at, 100);
        assert_eq!(live.by.as_deref(), Some("anna"));
        assert_eq!(entries[0].group_kind, "items");
        assert_eq!(entries[0].key, format!("revision:{item}"));
    }

    #[test]
    fn two_stages_revising_one_item_conflict_with_each_other_and_names_hide() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let item = Uuid::now_v7();
        let base = Uuid::now_v7();
        let mut ra = row("revision", a, item, 50);
        let mut rb = row("revision", b, item, 60);
        for r in [&mut ra, &mut rb] {
            r.base = Some(base);
            r.current_revision = Some(base);
        }
        let status = status_of(&[item], &[ra, rb], false, 200);
        let entries = status.of(item);
        assert_eq!(entries.len(), 2);
        for e in entries {
            assert_eq!(e.conflicts, vec![ConflictCode::CrossStage]);
            assert_eq!(e.stage, ANOTHER_STAGE);
            assert!(e.live_changed.is_none());
        }
        let of_a = entries.iter().find(|e| e.stage_id == a).unwrap();
        assert_eq!(of_a.other_stages, vec![b]);
    }

    #[test]
    fn a_deletion_is_a_deletions_entry_and_an_item_on_a_stage_is_new() {
        let stage = Uuid::now_v7();
        let (doomed, new) = (Uuid::now_v7(), Uuid::now_v7());
        let deletion = row("deletion", stage, doomed, 500);
        let mut created = row("item", stage, new, 40);
        created.item_stage = stage;
        let status = status_of(&[doomed, new], &[deletion, created], true, 600);
        let d = &status.of(doomed)[0];
        assert_eq!(d.change, ItemChange::Deleted);
        assert_eq!(d.group_kind, "deletions");
        assert!(d.conflicts.is_empty(), "Live changed before the deletion");
        let n = &status.of(new)[0];
        assert_eq!(n.change, ItemChange::New);
        assert_eq!(n.key, format!("item:{new}"));
    }
}
