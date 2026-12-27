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
//!   That holds for a Live alias or menu link too (B400f): when the resolution
//!   skips one, the deletion of the item it leads to is held back and
//!   reported ([`ConflictType::NeededBySkipped`]) and the item is planned as
//!   skipped, because deleting the item would take the row with it.
//!   And an item whose deletion is skipped or held keeps every alias and menu
//!   link its deletion would have taken, the ones the stage deletes in records
//!   of their own among them. A menu link through an alias that stays because
//!   it is skipped stays too, when another item's deletion takes an alias of
//!   the same path.
//! - A menu link reaches Live only at the top level or under a link that is on
//!   Live by then: one whose parent stays on the stage, is on another stage or
//!   hangs in a loop is held and reported, with what hangs under it.
//! - Every staged or deleted entity also touched by another stage, or changed
//!   on Live after it was staged, is reported as a conflict.
//! - Every step names an entity of the stage: a staged entity, a pending
//!   revision, a deletion the stage recorded, or an alias or menu link (on
//!   Live or on the stage) that points at an item the same plan deletes.
//! - A stage's change to a Live item is a pending revision of that item
//!   (B441), published by `PublishRevision` on the same item id. An item row
//!   on the stage is a new item, published by `MoveItem`.
//! - The published state has no reference the publish left dangling: deleting
//!   an item removes the aliases and menu links pointing at it, as deleting a
//!   Live item directly does (`Item::delete_in`), and an alias or menu link
//!   whose item will not be on Live is held on its stage and reported.
//!
//! These are proven of a Lean model that mirrors this file function for
//! function (`verification/Trovato/StagePublish.lean`, B400f), and
//! `stage_publish_lean_differential_test` compares the two on generated
//! snapshots. A change here changes the model with it.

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

/// An item row on the stage: an item created in it, which Live does not
/// have yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedItem {
    /// Item id.
    pub id: Uuid,
    /// Its logical item (`item.item_group_id`), for other stages' touches.
    pub group: Uuid,
    /// When it was created on the stage (`item.created`).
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
    /// The site the row is on (`tenant_id`); `None` in a snapshot recorded
    /// before rows named their site, which matches any site.
    #[serde(default)]
    pub tenant: Option<Uuid>,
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
    /// The site the row is on (`tenant_id`); `None` in a snapshot recorded
    /// before rows named their site, which matches any site.
    #[serde(default)]
    pub tenant: Option<Uuid>,
}

/// A menu link above one the stage holds that is not on the stage itself: a
/// staged link's parent on Live, that link's own parent, and so on up. The
/// database keeps every parent on Live or on the link's own stage (the
/// `menu_link_parent` trigger), so `live` is false only for data from before
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentLink {
    /// Menu link id.
    pub id: Uuid,
    /// Its own parent link, if any.
    #[serde(default)]
    pub parent: Option<Uuid>,
    /// Whether it is on Live.
    pub live: bool,
    /// Its title, for the report.
    #[serde(default)]
    pub title: String,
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
        /// The item's current revision on Live when the deletion was
        /// recorded, when the deletion knows it (an undo deletes an item its
        /// publish created, B432). With one, the live modified check is by
        /// revision ids, as for a pending revision: Live's current revision
        /// is no longer this one. Without, it is by time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<Uuid>,
    },
    /// Delete a URL alias.
    UrlAlias {
        /// The alias row.
        id: Uuid,
        /// The row's version ([`LiveRow::version`]) when the deletion was
        /// recorded, when the deletion knows it (an undo deletes an alias
        /// its publish made, B432). With one, a Live row of another version
        /// is a live modified conflict; without, the row is deleted as it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Delete a menu link.
    MenuLink {
        /// The menu link.
        id: Uuid,
        /// As for [`Deletion::UrlAlias`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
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
/// one a staged alias or menu link points at, or one the stage has a pending
/// revision of.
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
    /// The site the row is on (`tenant_id`); `None` in a snapshot recorded
    /// before rows named their site, which matches any site.
    #[serde(default)]
    pub tenant: Option<Uuid>,
}

/// A menu link on Live linking to an item the stage deletes, or to one of its
/// aliases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveMenuLink {
    /// Menu link id.
    pub id: Uuid,
    /// The path it links to.
    pub path: String,
    /// The site the row is on (`tenant_id`); `None` in a snapshot recorded
    /// before rows named their site, which matches any site.
    #[serde(default)]
    pub tenant: Option<Uuid>,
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

/// A Live URL alias or menu link a based deletion names (B432), with the
/// version of its row: a digest of its columns other than its stage and its
/// times, so an edit in place (another path, title or parent) changes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveRow {
    /// `url_alias` or `menu_link`.
    pub entity_type: String,
    /// The row.
    pub id: Uuid,
    /// Its version.
    pub version: String,
    /// Its alias path or link title, for the conflict label.
    pub label: String,
    /// When it last changed.
    pub changed: i64,
    /// The site the row is on (`tenant_id`); `None` in a snapshot recorded
    /// before rows named their site, which matches any site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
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
    /// revision of (B441), or deletes with a base revision (B432).
    #[serde(default)]
    pub current: Vec<LiveCurrent>,
    /// The Live rows of every URL alias and menu link deletion with a base
    /// (B432), as they are now; a row not listed is not on Live.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<LiveRow>,
}

/// One thing another stage holds of an entity this stage also touches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OtherTouch {
    /// A deletion of, or a pending revision of (B441), the logical item
    /// `group`.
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
    /// The menu links above the staged ones that are not on the stage. A
    /// parent in neither list is taken to be nowhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<ParentLink>,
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
/// What the snapshot's own conflicts skip is found first, and with it the
/// deletions a skipped Live row needs held (`needed_by_skipped`), which are
/// planned as skipped whatever the resolution says of them. The resolution
/// applies to every conflict reported, the held references included: the
/// references held under those are found next, and the dependents are then
/// planned again with whatever the resolution skips among all of them. Held
/// references never name an item, so the items phase is the same in both
/// passes.
pub fn plan_publish(snapshot: &PublishSnapshot, resolution: &ConflictResolution) -> PublishPlan {
    let mut conflicts = detect_conflicts(snapshot);
    let needed = needed_by_skipped(snapshot, &skipped_entities(&conflicts, resolution));
    let needed_keys: BTreeSet<(String, String)> = needed
        .iter()
        .map(|c| (c.entity_type.clone(), c.entity_id.clone()))
        .collect();
    conflicts.extend(needed);
    let unwritten = |conflicts: &[ConflictInfo]| {
        let mut skipped = skipped_entities(conflicts, resolution);
        skipped.extend(needed_keys.iter().cloned());
        skipped
    };
    let first_skipped = unwritten(&conflicts);
    let items = plan_items(snapshot, &first_skipped);
    let first = plan_dependents(snapshot, &first_skipped, &items);
    conflicts.extend(first.held.iter().cloned());

    if matches!(resolution, ConflictResolution::Cancel) && !conflicts.is_empty() {
        return PublishPlan::Cancelled { conflicts };
    }
    // A second pass only when the resolution skips a held reference.
    let skipped = unwritten(&conflicts);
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
    conflicts.extend(row_live_modified(snapshot));
    conflicts.extend(revision_cross_stage(snapshot, &index));
    conflicts.extend(revision_live_modified(snapshot, &index));
    conflicts.extend(revision_missing(snapshot, &index));
    conflicts
}

/// The snapshot's lookups, built once so detection is linear in its size.
struct SnapshotIndex<'a> {
    /// The other stages touching each entity, sorted.
    others: BTreeMap<&'a OtherTouch, BTreeSet<Uuid>>,
    /// Live items by id.
    live_items: HashMap<Uuid, &'a LiveItem>,
    /// The newest Live revision of each config entity.
    live_config: HashMap<(&'a str, &'a str), i64>,
    /// The current revision of each Live item with a pending revision.
    live_current: HashMap<Uuid, Option<Uuid>>,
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
        let mut live_config: HashMap<(&str, &str), i64> = HashMap::new();
        for l in &snapshot.live.config {
            let changed = live_config
                .entry((l.entity_type.as_str(), l.entity_id.as_str()))
                .or_insert(l.changed);
            *changed = (*changed).max(l.changed);
        }
        Self {
            others,
            live_items: snapshot.live.items.iter().map(|l| (l.id, l)).collect(),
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
    item_deletions_with_base(snapshot)
        .into_iter()
        .map(|(id, deleted_at, _)| (id, deleted_at))
        .collect()
}

/// The items the stage deletes, with when each deletion was recorded and
/// the Live revision it was recorded against, when it names one.
fn item_deletions_with_base(snapshot: &PublishSnapshot) -> Vec<(Uuid, i64, Option<Uuid>)> {
    snapshot
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::Item {
                id,
                deleted_at,
                base,
            } => Some((*id, *deleted_at, *base)),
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

/// Deleted items changed on Live after the deletion was recorded.
///
/// A deletion that names the Live revision it was recorded against (B432)
/// is decided by revision ids: Live's current revision is not that one, or
/// is not known. Any other is decided by time, in whole seconds, so a Live
/// edit in the same second as the deletion counts as after it: a needless
/// report costs the editor one Overwrite, where a missed one loses the Live
/// edit.
fn item_live_modified(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    item_deletions_with_base(snapshot)
        .into_iter()
        .filter_map(|(id, deleted_at, base)| {
            let live = index.live_items.get(&id);
            let modified = match (live, base) {
                (Some(_), Some(base)) => {
                    index
                        .live_current
                        .get(&id)
                        .is_none_or(|current| *current != Some(base))
                        || based_dependents_changed(snapshot, id)
                }
                // Not on Live, its delete still takes what points at it.
                (None, Some(_)) => based_dependents_changed(snapshot, id),
                (Some(live), None) => live.changed >= deleted_at,
                (None, None) => false,
            };
            modified.then(|| {
                let (title, live_changed) = match live {
                    Some(live) => (live.title.as_str(), live.changed),
                    None => (
                        snapshot
                            .items
                            .iter()
                            .find(|i| i.id == id)
                            .map_or("", |i| i.title.as_str()),
                        0,
                    ),
                };
                labelled(
                    id,
                    title,
                    ConflictType::LiveModified {
                        staged_at: deleted_at,
                        live_changed,
                    },
                )
            })
        })
        .collect()
}

/// Whether deleting item `id` under a based deletion would take a Live
/// alias or menu link with it that the stage does not delete as it was:
/// one made after the deletion was recorded, or one the stage deletes whose
/// row changed since ([`row_live_modified`]). Deleting the item takes every
/// alias and link pointing at it, so either is a Live change the deletion
/// would lose.
fn based_dependents_changed(snapshot: &PublishSnapshot, id: Uuid) -> bool {
    let deleted = BTreeSet::from([id]);
    let (aliases, links) = cascade_of_deletions(snapshot, &BTreeSet::new(), &deleted);
    let staged_alias: BTreeSet<Uuid> = snapshot.aliases.iter().map(|a| a.id).collect();
    let staged_link: BTreeSet<Uuid> = snapshot.menu_links.iter().map(|l| l.id).collect();
    let modified = modified_rows(snapshot);
    let kept = |entity: &str, row: Uuid| {
        snapshot.deletions.iter().any(|d| match d {
            Deletion::UrlAlias { id, base: Some(_) } => {
                entity == URL_ALIAS && *id == row && !modified.contains(&(URL_ALIAS, row))
            }
            Deletion::MenuLink { id, base: Some(_) } => {
                entity == MENU_LINK && *id == row && !modified.contains(&(MENU_LINK, row))
            }
            _ => false,
        })
    };
    aliases
        .iter()
        .filter(|a| !staged_alias.contains(a))
        .any(|a| !kept(URL_ALIAS, *a))
        || links
            .iter()
            .filter(|l| !staged_link.contains(l))
            .any(|l| !kept(MENU_LINK, *l))
}

/// The based URL alias and menu link deletions whose Live row is of another
/// version than the one recorded.
fn modified_rows(snapshot: &PublishSnapshot) -> BTreeSet<(&'static str, Uuid)> {
    let live: HashMap<(&str, Uuid), &LiveRow> = snapshot
        .live
        .rows
        .iter()
        .map(|r| ((r.entity_type.as_str(), r.id), r))
        .collect();
    snapshot
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::UrlAlias { id, base: Some(b) } => Some((URL_ALIAS, *id, b)),
            Deletion::MenuLink { id, base: Some(b) } => Some((MENU_LINK, *id, b)),
            _ => None,
        })
        .filter(|(entity, id, base)| {
            live.get(&(*entity, *id))
                .is_some_and(|r| r.version != **base)
        })
        .map(|(entity, id, _)| (entity, id))
        .collect()
}

/// Based URL alias and menu link deletions (B432) whose Live row changed
/// since the deletion was recorded: each a live modified conflict on the
/// row, keyed by its id. A row no longer on Live is not one: there is
/// nothing left to lose.
fn row_live_modified(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    let modified = modified_rows(snapshot);
    snapshot
        .live
        .rows
        .iter()
        .filter(|r| {
            modified
                .iter()
                .any(|(entity, id)| *entity == r.entity_type && *id == r.id)
        })
        .map(|r| {
            let label = if r.entity_type == URL_ALIAS {
                format!("URL alias: {}", r.label)
            } else {
                format!("Menu link: {}", r.label)
            };
            ConflictInfo::new(
                r.entity_type.as_str(),
                r.id.to_string(),
                ConflictType::LiveModified {
                    staged_at: 0,
                    live_changed: r.changed,
                },
            )
            .with_label(label)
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
/// revision or a deletion of the same logical item).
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

/// The item deletions the publish holds back because a skipped Live row needs
/// the item (B400f), each as the conflict that reports it.
///
/// An item the stage deletes is needed when its delete would take a Live
/// alias or menu link in `skipped` with it ([`cascade_of_deletions`]): an
/// alias to it, a menu link to it, or a menu link to one of its aliases.
/// `skipped` holds what the resolution skips of the snapshot's own conflicts;
/// under Cancel it is empty, and so is this.
fn needed_by_skipped(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
) -> Vec<ConflictInfo> {
    let live_items: HashMap<Uuid, &LiveItem> =
        snapshot.live.items.iter().map(|l| (l.id, l)).collect();
    let skips = |entity: &str, id: Uuid| skipped.contains(&(entity.to_string(), id.to_string()));
    let skipped_aliases: BTreeSet<Uuid> = snapshot
        .live
        .aliases
        .iter()
        .map(|a| a.id)
        .filter(|id| skips(URL_ALIAS, *id))
        .collect();
    let skipped_links: BTreeSet<Uuid> = snapshot
        .live
        .menu_links
        .iter()
        .map(|l| l.id)
        .filter(|id| skips(MENU_LINK, *id))
        .collect();
    if skipped_aliases.is_empty() && skipped_links.is_empty() {
        return Vec::new();
    }
    let deleted: BTreeSet<Uuid> = item_deletions(snapshot)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let leads_to = |path: &str| item_of_path(path).filter(|item| deleted.contains(item));

    // The aliases deleting one of these items would take, by path.
    let mut by_path: HashMap<&str, Vec<(Option<Uuid>, Uuid)>> = HashMap::new();
    let live = snapshot
        .live
        .aliases
        .iter()
        .map(|a| (a.alias.as_str(), a.tenant, a.source.as_str()));
    let staged = snapshot
        .aliases
        .iter()
        .filter(|a| !alias_skipped(skipped, &a.alias))
        .map(|a| (a.alias.as_str(), a.tenant, a.source.as_str()));
    for (path, tenant, source) in live.chain(staged) {
        if let Some(item) = leads_to(source) {
            by_path.entry(path).or_default().push((tenant, item));
        }
    }

    // For each item, the skipped rows its deletion would take: aliases, then
    // menu links, each by id.
    let mut taken: BTreeMap<Uuid, BTreeSet<(u8, Uuid)>> = BTreeMap::new();
    for alias in &snapshot.live.aliases {
        if skipped_aliases.contains(&alias.id)
            && let Some(item) = leads_to(&alias.source)
        {
            taken.entry(item).or_default().insert((0, alias.id));
        }
    }
    for link in &snapshot.live.menu_links {
        if !skipped_links.contains(&link.id) {
            continue;
        }
        let through = by_path
            .get(link.path.as_str())
            .filter(|_| through_alias(&link.path))
            .into_iter()
            .flatten()
            .filter(|(tenant, _)| same_site(*tenant, link.tenant))
            .map(|(_, item)| *item);
        for item in leads_to(&link.path).into_iter().chain(through) {
            taken.entry(item).or_default().insert((1, link.id));
        }
    }

    taken
        .into_iter()
        .map(|(item, rows)| {
            let rows = rows
                .into_iter()
                .map(|(kind, id)| format!("{}:{id}", [URL_ALIAS, MENU_LINK][usize::from(kind)]))
                .collect();
            labelled(
                item,
                live_items.get(&item).map_or("", |l| l.title.as_str()),
                ConflictType::NeededBySkipped { rows },
            )
        })
        .collect()
}

/// The Live aliases and menu links that stay because an item stays (B400f),
/// with that item: its aliases, the menu links to it, and those through one of
/// these aliases. `kept` are items whose deletion the stage recorded and the
/// publish does not carry out, so a deletion the stage recorded of one of
/// these rows is not carried out either. A staged alias is not on Live, so no
/// Live link leads to the item through one.
pub fn rows_of_kept_items(
    snapshot: &PublishSnapshot,
    kept: &BTreeSet<Uuid>,
) -> BTreeMap<(&'static str, Uuid), Uuid> {
    let mut rows = BTreeMap::new();
    let kept_at = |path: &str| item_of_path(path).filter(|item| kept.contains(item));
    let aliases: Vec<(&LiveAlias, Uuid)> = snapshot
        .live
        .aliases
        .iter()
        .filter_map(|a| Some((a, kept_at(&a.source)?)))
        .collect();
    for (alias, item) in &aliases {
        rows.insert((URL_ALIAS, alias.id), *item);
    }
    for link in &snapshot.live.menu_links {
        let through = || {
            aliases
                .iter()
                .find(|(a, _)| {
                    through_alias(&link.path)
                        && a.alias == link.path
                        && same_site(a.tenant, link.tenant)
                })
                .map(|(_, item)| *item)
        };
        if let Some(item) = kept_at(&link.path).or_else(through) {
            rows.insert((MENU_LINK, link.id), item);
        }
    }
    rows
}

// ── References ──────────────────────────────────────────────────────────────

/// Whether two rows are on one site, or either does not say which it is on.
fn same_site(a: Option<Uuid>, b: Option<Uuid>) -> bool {
    a.is_none() || b.is_none() || a == b
}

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
/// item the stage deletes, except skipped ones. A pending revision publishes
/// only onto an item on Live that this plan does not delete.
fn plan_items(snapshot: &PublishSnapshot, skipped: &BTreeSet<(String, String)>) -> ItemsPlan {
    let live: BTreeSet<Uuid> = snapshot.live.items.iter().map(|l| l.id).collect();
    let moved: BTreeSet<Uuid> = snapshot
        .items
        .iter()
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
        .filter(|r| live.contains(&r.item) && !deleted.contains(&r.item))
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

/// Whether a menu link with `path` can lead through an alias: the path of an
/// item is served as that item, whatever alias is spelled like it
/// (`middleware::path_alias` never looks one up under `/item`).
fn through_alias(path: &str) -> bool {
    item_of_path(path).is_none()
}

/// The menu links through an alias that stays because the resolution skips it
/// or its item. One path can be the alias of several items, one per language,
/// so another item's deletion takes an alias of the same path; the link still
/// depends on the one that stays, and stays with it (B400f).
///
/// A Live alias whose recorded deletion is skipped keeps every such link. A
/// staged alias keeps staged links alone: it does not reach Live, so it gives
/// a Live link nothing to lead to.
fn links_of_aliases_that_stay(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
) -> BTreeSet<Uuid> {
    let live: Vec<&LiveRow> = snapshot
        .live
        .rows
        .iter()
        .filter(|r| {
            r.entity_type == URL_ALIAS
                && skipped.contains(&(URL_ALIAS.to_string(), r.id.to_string()))
        })
        .collect();
    let staged: Vec<&StagedAlias> = snapshot
        .aliases
        .iter()
        .filter(|a| {
            alias_skipped(skipped, &a.alias)
                || item_of_path(&a.source).is_some_and(|item| item_skipped(skipped, item))
        })
        .collect();
    let on_live = |path: &str, tenant: Option<Uuid>| {
        through_alias(path)
            && live
                .iter()
                .any(|r| r.label == path && same_site(r.tenant, tenant))
    };
    let on_stage = |l: &StagedMenuLink| {
        through_alias(&l.path)
            && staged
                .iter()
                .any(|a| a.alias == l.path && same_site(a.tenant, l.tenant))
    };
    let live_links = snapshot.live.menu_links.iter();
    let staged_links = snapshot.menu_links.iter();
    live_links
        .filter(|l| on_live(&l.path, l.tenant))
        .map(|l| l.id)
        .chain(
            staged_links
                .filter(|l| on_live(&l.path, l.tenant) || on_stage(l))
                .map(|l| l.id),
        )
        .collect()
}

/// What points at the deleted items: the aliases (Live and staged) whose
/// source is a deleted item's path, and the menu links (Live and staged) to
/// such a path or to one of those aliases. `Item::delete_in` removes the same.
/// A staged alias or menu link the resolution skips is left alone: Skip
/// leaves it where it is, and it stays on its stage. A Live one it skips is
/// never in the plan's cascade: the deletion of what it leads to is held
/// (`needed_by_skipped`).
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
        .map(|a| (a.id, a.tenant, a.alias.clone()));
    let staged_aliases = snapshot
        .aliases
        .iter()
        .filter(|a| points_at_deleted(&a.source) && !alias_skipped(skipped, &a.alias))
        .map(|a| (a.id, a.tenant, a.alias.clone()));
    let aliases: Vec<(Uuid, Option<Uuid>, String)> = live_aliases.chain(staged_aliases).collect();

    // An alias path is a site's own: another site's link to the same path
    // (its own `/about`) is not a dependent of the deleted item.
    let alias_paths: Vec<(Option<Uuid>, &str)> = aliases
        .iter()
        .map(|(_, tenant, alias)| (*tenant, alias.as_str()))
        .collect();
    let links: BTreeSet<Uuid> = snapshot
        .live
        .menu_links
        .iter()
        .map(|l| (l.id, l.tenant, l.path.as_str()))
        .chain(
            snapshot
                .menu_links
                .iter()
                .filter(|l| !menu_link_skipped(skipped, l.id))
                .map(|l| (l.id, l.tenant, l.path.as_str())),
        )
        .filter(|(_, tenant, path)| {
            points_at_deleted(path)
                || through_alias(path)
                    && alias_paths.iter().any(|(alias_tenant, alias)| {
                        alias == path && same_site(*alias_tenant, *tenant)
                    })
        })
        .map(|(id, _, _)| id)
        .collect();
    (aliases.into_iter().map(|(id, _, _)| id).collect(), links)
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

/// Whether a staged menu link moves, leaving its parent aside ([`LinkTree`]). A
/// link to an item depends on that item; any other, on the staged aliases whose
/// path it links to.
fn menu_link_fate(
    link: &StagedMenuLink,
    skipped: &BTreeSet<(String, String)>,
    live_after: &BTreeSet<Uuid>,
    unmoved_aliases: &BTreeMap<String, Unmoved>,
) -> Option<Unmoved> {
    if menu_link_skipped(skipped, link.id) {
        return Some(Unmoved::Skipped);
    }
    let Some(item) = item_of_path(&link.path) else {
        return unmoved_aliases.get(&link.path).copied();
    };
    if item_skipped(skipped, item) {
        Some(Unmoved::Skipped)
    } else if live_after.contains(&item) {
        None
    } else {
        Some(Unmoved::Held)
    }
}

/// What a staged menu link hangs under once the plan's deletes have run: its
/// parent, or, past deleted ones, the nearest link above them
/// (`MenuLink::delete_in` promotes children so).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Above {
    /// Nothing: it is at the top level.
    Top,
    /// A link on Live.
    Live,
    /// A staged link, which has to move first.
    Staged(Uuid),
    /// A link that is neither on Live nor on the stage.
    Elsewhere(Uuid),
}

/// The menu links a staged one can hang under.
struct LinkTree<'a> {
    /// The stage's links.
    staged: HashMap<Uuid, &'a StagedMenuLink>,
    /// The links above them that are not on the stage.
    outside: HashMap<Uuid, &'a ParentLink>,
    /// The links the plan deletes.
    deleted: &'a BTreeSet<Uuid>,
}

impl<'a> LinkTree<'a> {
    fn of(snapshot: &'a PublishSnapshot, deleted: &'a BTreeSet<Uuid>) -> Self {
        Self {
            staged: snapshot.menu_links.iter().map(|l| (l.id, l)).collect(),
            outside: snapshot.parents.iter().map(|l| (l.id, l)).collect(),
            deleted,
        }
    }

    /// What `link` hangs under after the deletes.
    fn above(&self, link: &StagedMenuLink) -> Above {
        let mut parent = link.parent;
        // At most one step per link, so a loop in old data still ends: when
        // every link of it is deleted, nothing of it is left to hang under.
        for _ in 0..=self.staged.len() + self.outside.len() {
            let Some(id) = parent else {
                return Above::Top;
            };
            let deleted = self.deleted.contains(&id);
            parent = match (self.staged.get(&id), self.outside.get(&id)) {
                (Some(row), _) if deleted => row.parent,
                (Some(_), _) => return Above::Staged(id),
                (None, Some(row)) if deleted => row.parent,
                (None, Some(row)) if row.live => return Above::Live,
                _ => return Above::Elsewhere(id),
            };
        }
        Above::Top
    }

    /// The links of `own` that move, parents before children: each whose own
    /// fate is to move, once what it hangs under is on Live. Links that become
    /// ready together move in the order of their ids. What is left hangs, at
    /// some height, under a link that does not move, one that is elsewhere, or
    /// itself.
    fn moves(&self, own: &BTreeMap<Uuid, Option<Unmoved>>) -> Vec<Uuid> {
        // What each hangs under is read once: the rounds are as many as the
        // tree is deep.
        let mut ready: Vec<Uuid> = Vec::new();
        let mut waiting: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for id in own
            .iter()
            .filter(|(_, fate)| fate.is_none())
            .map(|(id, _)| *id)
        {
            match self.above(self.staged[&id]) {
                Above::Top | Above::Live => ready.push(id),
                Above::Staged(parent) => waiting.entry(parent).or_default().push(id),
                Above::Elsewhere(_) => {}
            }
        }
        let mut moved: Vec<Uuid> = Vec::new();
        while !ready.is_empty() {
            let mut next: Vec<Uuid> = ready
                .iter()
                .filter_map(|id| waiting.remove(id))
                .flatten()
                .collect();
            next.sort_unstable();
            moved.append(&mut ready);
            ready = next;
        }
        moved
    }

    /// Why a link that does not move for its own sake does not: `None` when
    /// what it hangs under, however far up, is skipped; else the link it hangs
    /// under, which will not be on Live.
    fn held_under(
        &self,
        link: &StagedMenuLink,
        own: &BTreeMap<Uuid, Option<Unmoved>>,
    ) -> Option<Uuid> {
        let (Above::Staged(parent) | Above::Elsewhere(parent)) = self.above(link) else {
            return None;
        };
        let mut at = link;
        for _ in 0..=self.staged.len() {
            let Above::Staged(up) = self.above(at) else {
                break;
            };
            match own.get(&up) {
                Some(Some(Unmoved::Skipped)) => return None,
                Some(None) => at = self.staged[&up],
                _ => break,
            }
        }
        Some(parent)
    }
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
/// but nothing of an item that stays though the stage deletes it, then move
/// every staged alias and menu link that is not skipped, not deleted and whose
/// target (and parent) will be on Live.
fn plan_dependents(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
    items: &ItemsPlan,
) -> DependentsPlan {
    let (mut delete_aliases, mut delete_links) =
        cascade_of_deletions(snapshot, skipped, &items.deleted);
    for id in links_of_aliases_that_stay(snapshot, skipped) {
        delete_links.remove(&id);
    }
    let mut discards = Vec::new();
    for deletion in &snapshot.deletions {
        match deletion {
            Deletion::Item { .. } => {}
            // A based deletion whose row changed on Live and is skipped
            // leaves the row as it is (B432).
            Deletion::UrlAlias { id, .. } => {
                if !skipped.contains(&(URL_ALIAS.to_string(), id.to_string())) {
                    delete_aliases.insert(*id);
                }
            }
            Deletion::MenuLink { id, .. } => {
                if !skipped.contains(&(MENU_LINK.to_string(), id.to_string())) {
                    delete_links.insert(*id);
                }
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

    // An item that stays keeps its aliases and menu links, whatever else would
    // delete them (B400f).
    let kept: BTreeSet<Uuid> = item_deletions(snapshot)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| !items.deleted.contains(id))
        .collect();
    for (entity, id) in rows_of_kept_items(snapshot, &kept).into_keys() {
        if entity == URL_ALIAS {
            delete_aliases.remove(&id);
        } else {
            delete_links.remove(&id);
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

    let own: BTreeMap<Uuid, Option<Unmoved>> = snapshot
        .menu_links
        .iter()
        .filter(|l| !delete_links.contains(&l.id))
        .map(|l| {
            (
                l.id,
                menu_link_fate(l, skipped, &live_after, &unmoved_aliases),
            )
        })
        .collect();
    let tree = LinkTree::of(snapshot, &delete_links);
    let move_links = tree.moves(&own);
    let moving: BTreeSet<Uuid> = move_links.iter().copied().collect();
    for link in &snapshot.menu_links {
        let target = match own.get(&link.id) {
            Some(Some(Unmoved::Held)) => Some(link.path.clone()),
            Some(None) if !moving.contains(&link.id) => tree
                .held_under(link, &own)
                .map(|parent| format!("{MENU_LINK}:{parent}")),
            _ => None,
        };
        if let Some(target) = target {
            held.push(held_conflict(MENU_LINK, link.id.to_string(), &target));
        }
    }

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
                .map(|id| PublishStep::MoveMenuLink { id }),
        )
        .chain(discards)
        .collect();
    DependentsPlan { steps, held }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
