//! The stage publish as one pure plan.
//!
//! [`plan_publish`] decides a whole publish from a [`PublishSnapshot`]: plain
//! values describing what the stage holds, what it deletes, what Live holds
//! that the publish can touch or depend on, and what other stages hold of the
//! same entities. It returns a [`PublishPlan`]: either the publish is
//! cancelled, or it is an ordered list of [`PublishStep`]s. The database code
//! (`StageService` in `stage/mod.rs`) loads the snapshot inside the publish
//! transaction, asks for the plan, and carries out the steps in order; it
//! writes nothing the plan does not name.
//!
//! The function is synchronous, total and free of I/O, and every type here is
//! serializable, so the plan can be logged, compared and mirrored by a formal
//! model one named step at a time.
//!
//! # Guarantees
//!
//! - Steps run in phase order: config types, categories, items, dependents.
//!   Every step's references (an alias's or menu link's item) are satisfied by
//!   Live plus the steps before it.
//! - `Cancel` with any conflict yields no steps.
//! - A skipped entity, and every entity that depends on it, appears in no step.
//! - Every staged or deleted entity also touched by another stage, or changed
//!   on Live after it was staged, is reported as a conflict.
//! - Every step names an entity of the stage: a staged entity, a pending
//!   revision, a deletion the stage recorded, or an alias or menu link (on
//!   Live or on the stage) that points at an item the same plan deletes.
//! - A stage's change to a Live item is a pending revision of that item
//!   (B441), published by `PublishRevision` on the same item id; a staged
//!   copy of a Live item (a second row of its `item_group_id`) is malformed,
//!   reported as `StagedCopy` and never moved, so no item and no logical item
//!   is ever on Live twice.
//! - The published state has no reference the publish left dangling: deleting
//!   an item removes the aliases and menu links pointing at it, as deleting a
//!   Live item directly does (`Item::delete_in`), and an alias or menu link
//!   whose item will not be on Live is held on its stage and reported.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ConflictInfo, ConflictResolution, ConflictType, PublishPhase, Resolution};

// ─────────────────────────────────────────────────────────────────────────────
// The snapshot
// ─────────────────────────────────────────────────────────────────────────────

/// A config entity staged on the stage (`config_stage_association`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedConfig {
    /// Entity type, e.g. `item_type`.
    pub entity_type: String,
    /// Entity id, e.g. `blog`.
    pub entity_id: String,
    /// When the staged revision was created; `None` when it has none.
    pub staged_at: Option<i64>,
}

/// A category staged on the stage. Categories are not stageable yet, so the
/// loader never fills these; the kind exists so the plan has its phase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedCategory {
    /// Category term id.
    pub id: String,
}

/// An item row on the stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedItem {
    /// Item id.
    pub id: Uuid,
    /// The logical item it is a copy of (`item.item_group_id`).
    pub group: Uuid,
    /// When this copy was made on the stage (`item.created`).
    pub staged_at: i64,
    /// Title, for the conflict label.
    pub title: String,
}

/// A URL alias row on the stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedAlias {
    /// Alias row id.
    pub id: Uuid,
    /// The alias path, e.g. `/about`.
    pub alias: String,
    /// Language code.
    pub language: String,
    /// What it points at, e.g. `/item/{id}`.
    pub source: String,
}

/// A menu link row on the stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedMenuLink {
    /// Menu link id.
    pub id: Uuid,
    /// The path it links to.
    pub path: String,
    /// Its parent link (`menu_link.parent_id`), if any.
    #[serde(default)]
    pub parent: Option<Uuid>,
}

/// A deletion the stage recorded (`stage_deletion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deletion {
    /// Delete an item.
    Item {
        /// The item.
        id: Uuid,
        /// When the deletion was recorded.
        deleted_at: i64,
    },
    /// Delete a URL alias.
    UrlAlias {
        /// The alias row.
        id: Uuid,
    },
    /// Delete a menu link.
    MenuLink {
        /// The menu link.
        id: Uuid,
    },
    /// A record of a kind the publish does not apply (or whose id is not a
    /// UUID): it is discarded, as the publish always has.
    Other {
        /// `stage_deletion.entity_type`.
        entity_type: String,
        /// `stage_deletion.entity_id`.
        entity_id: String,
    },
}

/// An item on Live the publish depends on or touches: one the stage deletes,
/// one a staged alias or menu link points at, or a copy of a staged item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveItem {
    /// Item id.
    pub id: Uuid,
    /// Its logical item (`item_group_id`).
    pub group: Uuid,
    /// When it last changed.
    pub changed: i64,
    /// Title, for the conflict label.
    pub title: String,
}

/// A URL alias on Live pointing at an item the stage deletes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveAlias {
    /// Alias row id.
    pub id: Uuid,
    /// The alias path.
    pub alias: String,
    /// What it points at.
    pub source: String,
}

/// A menu link on Live linking to an item the stage deletes, or to one of its
/// aliases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveMenuLink {
    /// Menu link id.
    pub id: Uuid,
    /// The path it links to.
    pub path: String,
}

/// The newest Live revision of a config entity the stage also stages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveConfig {
    /// Entity type.
    pub entity_type: String,
    /// Entity id.
    pub entity_id: String,
    /// When its newest Live revision was created.
    pub changed: i64,
}

/// A revision of an existing item pending in the stage
/// (`stage_item_revision`, B441): what a publish makes the item's current
/// revision, on the same item id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRevision {
    /// The item.
    pub item: Uuid,
    /// Its logical item (`item.item_group_id`), for other stages' touches.
    pub group: Uuid,
    /// The revision pending in the stage.
    pub revision: Uuid,
    /// The item's current revision when the stage first edited it; `None`
    /// when that revision is gone.
    pub base: Option<Uuid>,
    /// When the stage first edited it.
    pub staged_at: i64,
    /// The pending revision's title, for the conflict label.
    pub title: String,
}

/// The current revision of a Live item the stage has a pending revision of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveCurrent {
    /// The item.
    pub item: Uuid,
    /// Its current revision.
    pub revision: Option<Uuid>,
}

/// What Live (the publish target) holds that the plan needs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveState {
    /// Items.
    pub items: Vec<LiveItem>,
    /// Aliases.
    pub aliases: Vec<LiveAlias>,
    /// Menu links.
    pub menu_links: Vec<LiveMenuLink>,
    /// Config entities.
    pub config: Vec<LiveConfig>,
    /// The current revision of each Live item the stage has a pending
    /// revision of (B441).
    #[serde(default)]
    pub current: Vec<LiveCurrent>,
}

/// One thing another stage holds of an entity this stage also touches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OtherTouch {
    /// A copy of, a deletion of, or a pending revision of (B441) the logical
    /// item `group`.
    ItemGroup {
        /// The `item_group_id`.
        group: Uuid,
    },
    /// An alias with this path and language.
    Alias {
        /// Alias path.
        alias: String,
        /// Language code.
        language: String,
    },
    /// A staged config entity.
    Config {
        /// Entity type.
        entity_type: String,
        /// Entity id.
        entity_id: String,
    },
}

/// Another stage touching an entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherStageTouch {
    /// The other stage.
    pub stage_id: Uuid,
    /// What it touches.
    pub touch: OtherTouch,
}

/// Everything the publish decision depends on, as plain values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishSnapshot {
    /// The stage being published.
    pub stage_id: Uuid,
    /// Staged config entities.
    pub config: Vec<StagedConfig>,
    /// Staged categories (always empty today).
    pub categories: Vec<StagedCategory>,
    /// Staged items.
    pub items: Vec<StagedItem>,
    /// Staged URL aliases.
    pub aliases: Vec<StagedAlias>,
    /// Staged menu links.
    pub menu_links: Vec<StagedMenuLink>,
    /// The stage's deletion records.
    pub deletions: Vec<Deletion>,
    /// What Live holds that the plan needs.
    pub live: LiveState,
    /// What other stages hold of the same entities.
    pub other_stages: Vec<OtherStageTouch>,
    /// The stage's pending revisions of existing items (B441).
    #[serde(default)]
    pub revisions: Vec<PendingRevision>,
}

// ─────────────────────────────────────────────────────────────────────────────
// The plan
// ─────────────────────────────────────────────────────────────────────────────

/// One write of a publish.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum PublishStep {
    /// Publish a config entity. Config is not stageable yet: never planned.
    PublishConfig {
        /// Entity type.
        entity_type: String,
        /// Entity id.
        entity_id: String,
    },
    /// Publish a category. Categories are not stageable yet: never planned.
    PublishCategory {
        /// Category term id.
        id: String,
    },
    /// Move a staged item to Live.
    MoveItem {
        /// The item.
        id: Uuid,
    },
    /// Delete an item and the stage's deletion record of it.
    DeleteItem {
        /// The item.
        id: Uuid,
    },
    /// Delete a URL alias, and the stage's deletion record of it if any.
    DeleteAlias {
        /// The alias row.
        id: Uuid,
    },
    /// Delete a menu link, and the stage's deletion record of it if any. Its
    /// children, on any stage, are handed to its own parent, as
    /// `MenuLink::delete_in` does for every menu link delete; that is part of
    /// what this step means, not a write beside it.
    DeleteMenuLink {
        /// The menu link.
        id: Uuid,
    },
    /// Move a staged URL alias to Live.
    MoveAlias {
        /// The alias row.
        id: Uuid,
    },
    /// Move a staged menu link to Live.
    MoveMenuLink {
        /// The menu link.
        id: Uuid,
    },
    /// Drop a deletion record of a kind the publish does not apply.
    DiscardDeletion {
        /// `stage_deletion.entity_type`.
        entity_type: String,
        /// `stage_deletion.entity_id`.
        entity_id: String,
    },
    /// Make the stage's pending revision of a Live item its current revision,
    /// on the same item id, and drop the stage's pointer to it (B441).
    PublishRevision {
        /// The item.
        item: Uuid,
        /// The revision that becomes current.
        revision: Uuid,
    },
}

impl PublishStep {
    /// The phase this step belongs to.
    pub fn phase(&self) -> PublishPhase {
        match self {
            PublishStep::PublishConfig { .. } => PublishPhase::ConfigTypes,
            PublishStep::PublishCategory { .. } => PublishPhase::Categories,
            PublishStep::MoveItem { .. }
            | PublishStep::DeleteItem { .. }
            | PublishStep::PublishRevision { .. } => PublishPhase::Items,
            PublishStep::DeleteAlias { .. }
            | PublishStep::DeleteMenuLink { .. }
            | PublishStep::MoveAlias { .. }
            | PublishStep::MoveMenuLink { .. }
            | PublishStep::DiscardDeletion { .. } => PublishPhase::Dependents,
        }
    }
}

/// What a publish does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PublishPlan {
    /// The resolution was Cancel and there were conflicts: nothing is written.
    Cancelled {
        /// The conflicts.
        conflicts: Vec<ConflictInfo>,
    },
    /// The writes to make, in order.
    Writes {
        /// The conflicts (reported; resolved by the resolution).
        conflicts: Vec<ConflictInfo>,
        /// The steps, in the order they run.
        steps: Vec<PublishStep>,
    },
}

impl PublishPlan {
    /// The conflicts, whichever the outcome.
    pub fn conflicts(&self) -> &[ConflictInfo] {
        match self {
            PublishPlan::Cancelled { conflicts } | PublishPlan::Writes { conflicts, .. } => {
                conflicts
            }
        }
    }

    /// The steps: none when cancelled.
    pub fn steps(&self) -> &[PublishStep] {
        match self {
            PublishPlan::Cancelled { .. } => &[],
            PublishPlan::Writes { steps, .. } => steps,
        }
    }
}

/// Conflict entity type of an item.
pub const ITEM: &str = "item";
/// Conflict entity type of a URL alias (whose entity id is the alias path).
pub const URL_ALIAS: &str = "url_alias";
/// Conflict entity type of a menu link.
pub const MENU_LINK: &str = "menu_link";

// ─────────────────────────────────────────────────────────────────────────────
// plan_publish
// ─────────────────────────────────────────────────────────────────────────────

/// Decide a publish: the conflicts, and either a cancel or the ordered writes.
///
/// The resolution applies to every conflict reported, the held references
/// included: the references held under the snapshot's own conflicts are
/// found first, and the dependents are then planned again with whatever the
/// resolution skips among all of them. Held references never name an item,
/// so the items phase is the same in both passes.
pub fn plan_publish(snapshot: &PublishSnapshot, resolution: &ConflictResolution) -> PublishPlan {
    let mut conflicts = detect_conflicts(snapshot);
    let first_skipped = skipped_entities(&conflicts, resolution);
    let items = plan_items(snapshot, &first_skipped);
    let first = plan_dependents(snapshot, &first_skipped, &items);
    conflicts.extend(first.held.iter().cloned());

    if matches!(resolution, ConflictResolution::Cancel) && !conflicts.is_empty() {
        return PublishPlan::Cancelled { conflicts };
    }
    // A snapshot that still holds a copy of a Live item is malformed (B441:
    // a stage holds revisions, never copies), and is refused whole, whatever
    // the resolution: the plan names the conflicts and writes nothing, so
    // nothing in the stage is published until the copy is gone.
    if conflicts
        .iter()
        .any(|c| matches!(c.conflict_type, ConflictType::StagedCopy { .. }))
    {
        return PublishPlan::Writes {
            conflicts,
            steps: Vec::new(),
        };
    }

    // A second pass only when the resolution skips a held reference.
    let skipped = skipped_entities(&conflicts, resolution);
    let dependents = if skipped == first_skipped {
        first
    } else {
        plan_dependents(snapshot, &skipped, &items)
    };
    let mut steps = Vec::new();
    steps.extend(items.steps);
    steps.extend(dependents.steps);
    PublishPlan::Writes { conflicts, steps }
}

// ── Conflicts ───────────────────────────────────────────────────────────────

/// Every conflict the snapshot shows, before any resolution: config, aliases,
/// then items. References held back are added by `plan_dependents`.
pub fn detect_conflicts(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    let index = SnapshotIndex::of(snapshot);
    let mut conflicts = Vec::new();
    conflicts.extend(config_cross_stage(snapshot, &index));
    conflicts.extend(config_live_modified(snapshot, &index));
    conflicts.extend(alias_cross_stage(snapshot, &index));
    conflicts.extend(item_cross_stage(snapshot, &index));
    conflicts.extend(item_live_modified(snapshot, &index));
    conflicts.extend(revision_cross_stage(snapshot, &index));
    conflicts.extend(revision_live_modified(snapshot, &index));
    conflicts.extend(staged_copies(snapshot, &index));
    conflicts.extend(revision_missing(snapshot, &index));
    conflicts
}

/// The snapshot's lookups, built once so detection is linear in its size.
struct SnapshotIndex<'a> {
    /// The other stages touching each entity, sorted.
    others: BTreeMap<&'a OtherTouch, BTreeSet<Uuid>>,
    /// Live items by id.
    live_items: HashMap<Uuid, &'a LiveItem>,
    /// Live items by logical item.
    live_groups: HashMap<Uuid, Vec<&'a LiveItem>>,
    /// The newest Live revision of each config entity.
    live_config: HashMap<(&'a str, &'a str), i64>,
    /// The current revision of each Live item with a pending revision.
    live_current: HashMap<Uuid, Option<Uuid>>,
    /// How many of the stage's own items share each logical item.
    staged_groups: HashMap<Uuid, usize>,
}

impl<'a> SnapshotIndex<'a> {
    /// Index `snapshot`.
    fn of(snapshot: &'a PublishSnapshot) -> Self {
        let mut others: BTreeMap<&OtherTouch, BTreeSet<Uuid>> = BTreeMap::new();
        for o in &snapshot.other_stages {
            if o.stage_id != snapshot.stage_id {
                others.entry(&o.touch).or_default().insert(o.stage_id);
            }
        }
        let mut live_groups: HashMap<Uuid, Vec<&LiveItem>> = HashMap::new();
        for l in &snapshot.live.items {
            live_groups.entry(l.group).or_default().push(l);
        }
        let mut live_config: HashMap<(&str, &str), i64> = HashMap::new();
        for l in &snapshot.live.config {
            let changed = live_config
                .entry((l.entity_type.as_str(), l.entity_id.as_str()))
                .or_insert(l.changed);
            *changed = (*changed).max(l.changed);
        }
        let mut staged_groups: HashMap<Uuid, usize> = HashMap::new();
        for i in &snapshot.items {
            *staged_groups.entry(i.group).or_default() += 1;
        }
        Self {
            others,
            staged_groups,
            live_items: snapshot.live.items.iter().map(|l| (l.id, l)).collect(),
            live_groups,
            live_config,
            live_current: snapshot
                .live
                .current
                .iter()
                .map(|c| (c.item, c.revision))
                .collect(),
        }
    }

    /// The other stages that touch `touch`, sorted and without repeats.
    fn other_stages_touching(&self, touch: &OtherTouch) -> Vec<Uuid> {
        self.others
            .get(touch)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }
}

/// Staged config entities another stage also stages.
fn config_cross_stage(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    snapshot
        .config
        .iter()
        .filter_map(|c| {
            let touch = OtherTouch::Config {
                entity_type: c.entity_type.clone(),
                entity_id: c.entity_id.clone(),
            };
            let other_stages = index.other_stages_touching(&touch);
            (!other_stages.is_empty()).then(|| {
                ConflictInfo::new(
                    &c.entity_type,
                    &c.entity_id,
                    ConflictType::CrossStage { other_stages },
                )
            })
        })
        .collect()
}

/// Staged config entities whose Live revision is newer than the staged one.
fn config_live_modified(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    snapshot
        .config
        .iter()
        .filter_map(|c| {
            let staged_at = c.staged_at?;
            let live_changed = *index
                .live_config
                .get(&(c.entity_type.as_str(), c.entity_id.as_str()))?;
            (live_changed > staged_at).then(|| {
                ConflictInfo::new(
                    &c.entity_type,
                    &c.entity_id,
                    ConflictType::LiveModified {
                        staged_at,
                        live_changed,
                    },
                )
            })
        })
        .collect()
}

/// Staged aliases whose path and language another stage also has: one
/// conflict per path and language.
fn alias_cross_stage(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    let keys: BTreeSet<(String, String)> = snapshot
        .aliases
        .iter()
        .map(|a| (a.alias.clone(), a.language.clone()))
        .collect();
    keys.into_iter()
        .filter_map(|(alias, language)| {
            let touch = OtherTouch::Alias {
                alias: alias.clone(),
                language,
            };
            let other_stages = index.other_stages_touching(&touch);
            (!other_stages.is_empty()).then(|| {
                ConflictInfo::new(URL_ALIAS, &alias, ConflictType::CrossStage { other_stages })
                    .with_label(format!("URL alias: {alias}"))
            })
        })
        .collect()
}

/// The items the stage deletes, with when each deletion was recorded.
fn item_deletions(snapshot: &PublishSnapshot) -> Vec<(Uuid, i64)> {
    snapshot
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::Item { id, deleted_at } => Some((*id, *deleted_at)),
            _ => None,
        })
        .collect()
}

/// Staged and deleted items whose logical item another stage also touches.
fn item_cross_stage(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    let staged = snapshot
        .items
        .iter()
        .map(|i| (i.id, Some(i.group), i.title.clone()));
    let deleted = item_deletions(snapshot).into_iter().map(|(id, _)| {
        let live = index.live_items.get(&id);
        (
            id,
            live.map(|l| l.group),
            live.map(|l| l.title.clone()).unwrap_or_default(),
        )
    });
    staged
        .chain(deleted)
        .filter_map(|(id, group, title)| {
            let other_stages =
                index.other_stages_touching(&OtherTouch::ItemGroup { group: group? });
            (!other_stages.is_empty()).then(|| item_conflict(id, &title, other_stages))
        })
        .collect()
}

/// A cross stage conflict on item `id`.
fn item_conflict(id: Uuid, title: &str, other_stages: Vec<Uuid>) -> ConflictInfo {
    let conflict = ConflictInfo::new(
        ITEM,
        id.to_string(),
        ConflictType::CrossStage { other_stages },
    );
    if title.is_empty() {
        conflict
    } else {
        conflict.with_label(title)
    }
}

/// Staged items whose Live copy changed after the copy was staged, and
/// deleted items changed on Live after the deletion was recorded.
///
/// Times are whole seconds, so a Live edit in the same second as the staging
/// counts as after it: a needless report costs the editor one Overwrite,
/// where a missed one loses the Live edit.
fn item_live_modified(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    let staged = snapshot.items.iter().filter_map(|s| {
        let live_changed = index
            .live_groups
            .get(&s.group)?
            .iter()
            .filter(|l| l.id != s.id)
            .map(|l| l.changed)
            .max()?;
        (live_changed >= s.staged_at).then(|| (s.id, s.title.clone(), s.staged_at, live_changed))
    });
    let deleted = item_deletions(snapshot)
        .into_iter()
        .filter_map(|(id, deleted_at)| {
            let live = index.live_items.get(&id)?;
            (live.changed >= deleted_at).then(|| (id, live.title.clone(), deleted_at, live.changed))
        });
    staged
        .chain(deleted.collect::<Vec<_>>())
        .map(|(id, title, staged_at, live_changed)| {
            let conflict = ConflictInfo::new(
                ITEM,
                id.to_string(),
                ConflictType::LiveModified {
                    staged_at,
                    live_changed,
                },
            );
            if title.is_empty() {
                conflict
            } else {
                conflict.with_label(title)
            }
        })
        .collect()
}

/// A conflict on item `id` labelled with `title` when it has one.
fn labelled(id: Uuid, title: &str, conflict_type: ConflictType) -> ConflictInfo {
    let conflict = ConflictInfo::new(ITEM, id.to_string(), conflict_type);
    if title.is_empty() {
        conflict
    } else {
        conflict.with_label(title)
    }
}

/// Pending revisions of items another stage also touches (a pending
/// revision, a copy or a deletion of the same logical item).
fn revision_cross_stage(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    snapshot
        .revisions
        .iter()
        .filter_map(|r| {
            let other_stages =
                index.other_stages_touching(&OtherTouch::ItemGroup { group: r.group });
            (!other_stages.is_empty()).then(|| item_conflict(r.item, &r.title, other_stages))
        })
        .collect()
}

/// Pending revisions whose item's current revision on Live is not the one
/// the stage started from: Live was saved after the stage's first edit.
/// Decided by revision ids, not by times; the times are for the report.
fn revision_live_modified(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    snapshot
        .revisions
        .iter()
        .filter_map(|r| {
            let current = index.live_current.get(&r.item)?;
            (*current != r.base).then(|| {
                let live_changed = index.live_items.get(&r.item).map_or(0, |l| l.changed);
                labelled(
                    r.item,
                    &r.title,
                    ConflictType::LiveModified {
                        staged_at: r.staged_at,
                        live_changed,
                    },
                )
            })
        })
        .collect()
}

/// Pending revisions of items not on Live (gone, or never there): nothing to
/// make current, so each is held and reported.
fn revision_missing(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    snapshot
        .revisions
        .iter()
        .filter(|r| !index.live_items.contains_key(&r.item))
        .map(|r| {
            labelled(
                r.item,
                &r.title,
                ConflictType::MissingTarget {
                    target: format!("/item/{}", r.item),
                },
            )
        })
        .collect()
}

/// The item a staged item is a copy of, if it is one: a Live row of its
/// logical item that is not itself, or, when no Live row has it, the logical
/// item another of the stage's items shares with it (the item whose id names
/// the group is the original and is no copy). A stage change to an existing
/// item is a pending revision (B441); a copy is malformed and never moves, so
/// one publish never puts two rows of one logical item on Live.
fn copy_of(index: &SnapshotIndex<'_>, staged: &StagedItem) -> Option<Uuid> {
    if let Some(live) = index.live_groups.get(&staged.group).and_then(|rows| {
        rows.iter()
            .filter(|l| l.id != staged.id)
            .min_by_key(|l| l.id)
    }) {
        return Some(live.id);
    }
    let shared = index.staged_groups.get(&staged.group).copied().unwrap_or(0) > 1;
    (shared && staged.id != staged.group).then_some(staged.group)
}

/// Staged items that are copies of Live items: each reported, and held
/// whatever the resolution.
fn staged_copies(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    snapshot
        .items
        .iter()
        .filter_map(|s| {
            let copied = copy_of(index, s)?;
            Some(labelled(
                s.id,
                &s.title,
                ConflictType::StagedCopy { live_item: copied },
            ))
        })
        .collect()
}

// ── Resolution ──────────────────────────────────────────────────────────────

/// The conflicted entities the resolution skips, as `(entity_type, entity_id)`.
pub fn skipped_entities(
    conflicts: &[ConflictInfo],
    resolution: &ConflictResolution,
) -> BTreeSet<(String, String)> {
    conflicts
        .iter()
        .filter(|c| {
            resolution.resolution_for(&c.entity_type, &c.entity_id) == Some(Resolution::Skip)
        })
        .map(|c| (c.entity_type.clone(), c.entity_id.clone()))
        .collect()
}

/// Whether item `id` is skipped.
fn item_skipped(skipped: &BTreeSet<(String, String)>, id: Uuid) -> bool {
    skipped.contains(&(ITEM.to_string(), id.to_string()))
}

/// Whether alias path `alias` is skipped.
fn alias_skipped(skipped: &BTreeSet<(String, String)>, alias: &str) -> bool {
    skipped.contains(&(URL_ALIAS.to_string(), alias.to_string()))
}

// ── References ──────────────────────────────────────────────────────────────

/// The item a path points at: `/item/{id}` with `id` hyphenated or simple,
/// all lower case or all upper case ([`item_paths`]). The item route accepts
/// each of these, so each is a reference to the item.
pub fn item_of_path(path: &str) -> Option<Uuid> {
    let rest = path.strip_prefix("/item/")?;
    let id = Uuid::parse_str(rest).ok()?;
    item_paths(id).contains(&path.to_string()).then_some(id)
}

/// Every path [`item_of_path`] reads as item `id`: the canonical
/// `/item/{id}` first.
pub fn item_paths(id: Uuid) -> [String; 4] {
    let hyphenated = id.hyphenated().to_string();
    let simple = id.simple().to_string();
    [
        format!("/item/{hyphenated}"),
        format!("/item/{}", hyphenated.to_uppercase()),
        format!("/item/{simple}"),
        format!("/item/{}", simple.to_uppercase()),
    ]
}

// ── Items phase ─────────────────────────────────────────────────────────────

/// The items phase, and what it leaves on Live.
#[derive(Debug, Clone, Default)]
struct ItemsPlan {
    /// MoveItem steps, then PublishRevision steps, then DeleteItem steps.
    steps: Vec<PublishStep>,
    /// Staged items moved to Live.
    moved: BTreeSet<Uuid>,
    /// Items deleted.
    deleted: BTreeSet<Uuid>,
}

/// Move every staged item, publish every pending revision and delete every
/// item the stage deletes, except skipped ones. A staged copy of a Live item
/// is refused: it never moves, whatever the resolution, and is reported
/// ([`ConflictType::StagedCopy`]). A pending revision publishes only onto an
/// item on Live that this plan does not delete.
fn plan_items(snapshot: &PublishSnapshot, skipped: &BTreeSet<(String, String)>) -> ItemsPlan {
    let index = SnapshotIndex::of(snapshot);
    let moved: BTreeSet<Uuid> = snapshot
        .items
        .iter()
        .filter(|i| copy_of(&index, i).is_none())
        .map(|i| i.id)
        .filter(|id| !item_skipped(skipped, *id))
        .collect();
    let deleted: BTreeSet<Uuid> = item_deletions(snapshot)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| !item_skipped(skipped, *id))
        .collect();
    let revisions: BTreeMap<Uuid, Uuid> = snapshot
        .revisions
        .iter()
        .filter(|r| !item_skipped(skipped, r.item))
        .filter(|r| index.live_items.contains_key(&r.item) && !deleted.contains(&r.item))
        .map(|r| (r.item, r.revision))
        .collect();
    let steps = moved
        .iter()
        .map(|id| PublishStep::MoveItem { id: *id })
        .chain(
            revisions
                .iter()
                .map(|(item, revision)| PublishStep::PublishRevision {
                    item: *item,
                    revision: *revision,
                }),
        )
        .chain(deleted.iter().map(|id| PublishStep::DeleteItem { id: *id }))
        .collect();
    ItemsPlan {
        steps,
        moved,
        deleted,
    }
}

/// The items on Live once the items phase has run.
fn items_after(snapshot: &PublishSnapshot, items: &ItemsPlan) -> BTreeSet<Uuid> {
    snapshot
        .live
        .items
        .iter()
        .map(|i| i.id)
        .chain(items.moved.iter().copied())
        .filter(|id| !items.deleted.contains(id))
        .collect()
}

// ── Dependents phase ────────────────────────────────────────────────────────

/// The dependents phase, and the references it holds back.
#[derive(Debug, Clone, Default)]
struct DependentsPlan {
    /// Deletes, then moves, then discarded records.
    steps: Vec<PublishStep>,
    /// One conflict per reference held on the stage because its target will
    /// not be on Live.
    held: Vec<ConflictInfo>,
}

/// Whether staged menu link `id` is skipped.
fn menu_link_skipped(skipped: &BTreeSet<(String, String)>, id: Uuid) -> bool {
    skipped.contains(&(MENU_LINK.to_string(), id.to_string()))
}

/// What points at the deleted items: the aliases (Live and staged) whose
/// source is a deleted item's path, and the menu links (Live and staged) to
/// such a path or to one of those aliases. `Item::delete_in` removes the same.
/// A staged alias or menu link the resolution skips is left alone: Skip
/// leaves it where it is, and it stays on its stage.
fn cascade_of_deletions(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
    deleted: &BTreeSet<Uuid>,
) -> (BTreeSet<Uuid>, BTreeSet<Uuid>) {
    let points_at_deleted = |path: &str| item_of_path(path).is_some_and(|id| deleted.contains(&id));
    let live_aliases = snapshot
        .live
        .aliases
        .iter()
        .filter(|a| points_at_deleted(&a.source))
        .map(|a| (a.id, a.alias.clone()));
    let staged_aliases = snapshot
        .aliases
        .iter()
        .filter(|a| points_at_deleted(&a.source) && !alias_skipped(skipped, &a.alias))
        .map(|a| (a.id, a.alias.clone()));
    let aliases: Vec<(Uuid, String)> = live_aliases.chain(staged_aliases).collect();

    let alias_paths: BTreeSet<&str> = aliases.iter().map(|(_, alias)| alias.as_str()).collect();
    let links: BTreeSet<Uuid> = snapshot
        .live
        .menu_links
        .iter()
        .map(|l| (l.id, l.path.as_str()))
        .chain(
            snapshot
                .menu_links
                .iter()
                .filter(|l| !menu_link_skipped(skipped, l.id))
                .map(|l| (l.id, l.path.as_str())),
        )
        .filter(|(_, path)| points_at_deleted(path) || alias_paths.contains(path))
        .map(|(id, _)| id)
        .collect();
    (aliases.into_iter().map(|(id, _)| id).collect(), links)
}

/// Why a staged dependent does not move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unmoved {
    /// Skipped, or depends on something skipped: silently left on the stage.
    Skipped,
    /// Its target will not be on Live: left on the stage and reported.
    Held,
}

/// Whether a staged alias moves, given the items on Live after the items
/// phase. `None` means it moves.
fn alias_fate(
    alias: &StagedAlias,
    skipped: &BTreeSet<(String, String)>,
    live_after: &BTreeSet<Uuid>,
) -> Option<Unmoved> {
    if alias_skipped(skipped, &alias.alias) {
        return Some(Unmoved::Skipped);
    }
    let item = item_of_path(&alias.source)?;
    if item_skipped(skipped, item) {
        Some(Unmoved::Skipped)
    } else if live_after.contains(&item) {
        None
    } else {
        Some(Unmoved::Held)
    }
}

/// Whether a staged menu link moves, leaving its parent aside. It depends on
/// its item, and on any staged alias whose path it links to.
fn menu_link_fate(
    link: &StagedMenuLink,
    skipped: &BTreeSet<(String, String)>,
    live_after: &BTreeSet<Uuid>,
    unmoved_aliases: &BTreeMap<String, Unmoved>,
) -> Option<Unmoved> {
    if menu_link_skipped(skipped, link.id) {
        return Some(Unmoved::Skipped);
    }
    if let Some(fate) = unmoved_aliases.get(&link.path) {
        return Some(*fate);
    }
    let item = item_of_path(&link.path)?;
    if item_skipped(skipped, item) {
        Some(Unmoved::Skipped)
    } else if live_after.contains(&item) {
        None
    } else {
        Some(Unmoved::Held)
    }
}

/// The staged link a staged menu link will hang under once the plan's
/// deletes have run: its parent, or, past a deleted staged parent, that
/// parent's own parent (`MenuLink::delete_in` promotes children so). `None`
/// when it hangs under no staged link.
fn staged_parent(
    link: &StagedMenuLink,
    links: &HashMap<Uuid, &StagedMenuLink>,
    deleted: &BTreeSet<Uuid>,
) -> Option<Uuid> {
    let mut parent = link.parent;
    // At most one step per staged link, so a cycle in bad data still ends.
    for _ in 0..=links.len() {
        let id = parent?;
        let row = links.get(&id)?;
        if !deleted.contains(&id) {
            return Some(id);
        }
        parent = row.parent;
    }
    None
}

/// The fate of every staged menu link not deleted: its own, or its staged
/// parent's when that does not move (a child never reaches Live under a
/// parent left on the stage). `None` means it moves.
fn menu_link_fates(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
    live_after: &BTreeSet<Uuid>,
    unmoved_aliases: &BTreeMap<String, Unmoved>,
    deleted: &BTreeSet<Uuid>,
) -> BTreeMap<Uuid, Option<Unmoved>> {
    let links: HashMap<Uuid, &StagedMenuLink> =
        snapshot.menu_links.iter().map(|l| (l.id, l)).collect();
    let mut fates: BTreeMap<Uuid, Option<Unmoved>> = snapshot
        .menu_links
        .iter()
        .filter(|l| !deleted.contains(&l.id))
        .map(|l| {
            (
                l.id,
                menu_link_fate(l, skipped, live_after, unmoved_aliases),
            )
        })
        .collect();
    // Pass a parent's fate down one level per round.
    for _ in 0..=fates.len() {
        let mut changed = false;
        for link in &snapshot.menu_links {
            if fates.get(&link.id) != Some(&None) {
                continue;
            }
            let inherited =
                staged_parent(link, &links, deleted).and_then(|p| fates.get(&p).copied().flatten());
            if let Some(fate) = inherited {
                fates.insert(link.id, Some(fate));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    fates
}

/// How many moved staged links a link hangs under, so parents move first.
fn menu_link_depth(
    link: &StagedMenuLink,
    links: &HashMap<Uuid, &StagedMenuLink>,
    deleted: &BTreeSet<Uuid>,
) -> usize {
    let mut depth = 0;
    let mut current = link;
    while depth < links.len() {
        let Some(parent) = staged_parent(current, links, deleted) else {
            break;
        };
        depth += 1;
        current = links[&parent];
    }
    depth
}

/// The conflict reporting a held reference.
fn held_conflict(entity_type: &str, entity_id: String, target: &str) -> ConflictInfo {
    ConflictInfo::new(
        entity_type,
        entity_id,
        ConflictType::MissingTarget {
            target: target.to_string(),
        },
    )
}

/// Delete what the deleted items leave dangling and what the stage deleted,
/// then move every staged alias and menu link that is not skipped, not
/// deleted and whose target (and staged parent) will be on Live.
fn plan_dependents(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
    items: &ItemsPlan,
) -> DependentsPlan {
    let (mut delete_aliases, mut delete_links) =
        cascade_of_deletions(snapshot, skipped, &items.deleted);
    let mut discards = Vec::new();
    for deletion in &snapshot.deletions {
        match deletion {
            Deletion::Item { .. } => {}
            Deletion::UrlAlias { id } => {
                delete_aliases.insert(*id);
            }
            Deletion::MenuLink { id } => {
                delete_links.insert(*id);
            }
            Deletion::Other {
                entity_type,
                entity_id,
            } => discards.push(PublishStep::DiscardDeletion {
                entity_type: entity_type.clone(),
                entity_id: entity_id.clone(),
            }),
        }
    }

    let live_after = items_after(snapshot, items);
    let mut held = Vec::new();

    let mut move_aliases = BTreeSet::new();
    let mut unmoved_aliases: BTreeMap<String, Unmoved> = BTreeMap::new();
    for alias in snapshot
        .aliases
        .iter()
        .filter(|a| !delete_aliases.contains(&a.id))
    {
        match alias_fate(alias, skipped, &live_after) {
            None => {
                move_aliases.insert(alias.id);
            }
            Some(fate) => {
                if fate == Unmoved::Held {
                    held.push(held_conflict(URL_ALIAS, alias.alias.clone(), &alias.source));
                }
                let entry = unmoved_aliases.entry(alias.alias.clone()).or_insert(fate);
                if fate == Unmoved::Held {
                    *entry = Unmoved::Held;
                }
            }
        }
    }

    let fates = menu_link_fates(
        snapshot,
        skipped,
        &live_after,
        &unmoved_aliases,
        &delete_links,
    );
    let links: HashMap<Uuid, &StagedMenuLink> =
        snapshot.menu_links.iter().map(|l| (l.id, l)).collect();
    let mut move_links = Vec::new();
    for link in &snapshot.menu_links {
        match fates.get(&link.id) {
            Some(None) => move_links.push((menu_link_depth(link, &links, &delete_links), link.id)),
            Some(Some(Unmoved::Held)) => {
                held.push(held_conflict(MENU_LINK, link.id.to_string(), &link.path));
            }
            Some(Some(Unmoved::Skipped)) | None => {}
        }
    }
    move_links.sort();

    let steps = delete_aliases
        .into_iter()
        .map(|id| PublishStep::DeleteAlias { id })
        .chain(
            delete_links
                .into_iter()
                .map(|id| PublishStep::DeleteMenuLink { id }),
        )
        .chain(
            move_aliases
                .into_iter()
                .map(|id| PublishStep::MoveAlias { id }),
        )
        .chain(
            move_links
                .into_iter()
                .map(|(_, id)| PublishStep::MoveMenuLink { id }),
        )
        .chain(discards)
        .collect();
    DependentsPlan { steps, held }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
