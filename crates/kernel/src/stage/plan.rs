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
    /// Its parent link (the `parent` field of the link item), if any.
    #[serde(default)]
    pub parent: Option<Uuid>,
    /// The site the row is on (`tenant_id`); `None` in a snapshot recorded
    /// before rows named their site, which matches any site.
    #[serde(default)]
    pub tenant: Option<Uuid>,
    /// The item it leads to (`menu_link_page`). `None` when that is the stage's
    /// to say, by an address of its own, or nobody's.
    #[serde(default)]
    pub page: Option<Uuid>,
}

/// A menu link above one the stage holds that is not on the stage itself: a
/// staged link's parent on Live, that link's own parent, and so on up. The
/// database keeps every parent on Live or on the link's own stage (the
/// `item_menu_link_stage` trigger), so `live` is false only for data from before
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

/// A translation (an item of its own, on its original) that goes where an item
/// of the stage goes: one the stage moves to Live, or one it deletes (BG167).
/// It has no entry of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedTranslation {
    /// The item it is of.
    pub original: Uuid,
    /// The translation.
    pub id: Uuid,
    /// Its language code.
    pub language: String,
    /// Its title.
    pub title: String,
    /// Its current revision.
    pub revision: Option<Uuid>,
    /// When it last changed.
    pub changed: i64,
    /// Whether it was added or changed after the stage recorded the deletion
    /// of its original: deleting that item would lose it, so it is a live
    /// modified conflict of the deletion.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub since_deletion: bool,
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
    /// The item it leads to (`menu_link_page`): of the items with its address, the
    /// one the address leads to. `None` in a snapshot recorded before links named
    /// it, where its path says.
    #[serde(default)]
    pub page: Option<Uuid>,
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
    /// The item a URL alias row is an address of (`url_alias.item_id`),
    /// when it is one; `None` for a menu link and in a snapshot recorded
    /// before rows named their item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<Uuid>,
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
    /// The translations of the items the stage holds and of those it deletes
    /// (BG167), which go with them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub translations: Vec<HostedTranslation>,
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
/// edit. Either way an item is changed when one of its translations is, as the
/// deletion takes them all ([`HostedTranslation::since_deletion`]).
fn item_live_modified(snapshot: &PublishSnapshot, index: &SnapshotIndex) -> Vec<ConflictInfo> {
    item_deletions_with_base(snapshot)
        .into_iter()
        .filter_map(|(id, deleted_at, base)| {
            let live = index.live_items.get(&id);
            let modified = item_itself_modified(snapshot, index, id, deleted_at, base)
                || translated_since(snapshot, id);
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

/// Whether deleted item `id` itself, or what points at it, changed on Live
/// after its deletion was recorded: [`item_live_modified`] without its
/// translations.
fn item_itself_modified(
    snapshot: &PublishSnapshot,
    index: &SnapshotIndex,
    id: Uuid,
    deleted_at: i64,
    base: Option<Uuid>,
) -> bool {
    match (index.live_items.get(&id), base) {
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
    }
}

/// The deleted items in conflict for a translation and not for a change of
/// their own: when Live says they changed is then no edit anyone made, as a
/// publish sets it too.
pub(super) fn only_translated_since(snapshot: &PublishSnapshot) -> BTreeSet<Uuid> {
    if !snapshot.translations.iter().any(|t| t.since_deletion) {
        return BTreeSet::new();
    }
    let index = SnapshotIndex::of(snapshot);
    item_deletions_with_base(snapshot)
        .into_iter()
        .filter(|(id, deleted_at, base)| {
            translated_since(snapshot, *id)
                && !item_itself_modified(snapshot, &index, *id, *deleted_at, *base)
        })
        .map(|(id, ..)| id)
        .collect()
}

/// Whether deleting item `id` would take a translation of it that was added or
/// changed after the deletion was recorded.
fn translated_since(snapshot: &PublishSnapshot, id: Uuid) -> bool {
    snapshot
        .translations
        .iter()
        .any(|t| t.original == id && t.since_deletion)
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
                .is_some_and(|r| super::undo::version_changed(&r.version, base))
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
            .filter(|_| link.page.is_none() && through_alias(&link.path))
            .into_iter()
            .flatten()
            .filter(|(tenant, _)| same_site(*tenant, link.tenant))
            .map(|(_, item)| *item);
        let named = page_of(link.page, &link.path).filter(|item| deleted.contains(item));
        for item in named.into_iter().chain(through) {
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
                    link.page.is_none()
                        && through_alias(&link.path)
                        && a.alias == link.path
                        && same_site(a.tenant, link.tenant)
                })
                .map(|(_, item)| *item)
        };
        let named = page_of(link.page, &link.path).filter(|item| kept.contains(item));
        if let Some(item) = named.or_else(through) {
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

/// The item a menu link leads to by itself: the `page` its row says it does, or the
/// one its `path` names.
fn page_of(page: Option<Uuid>, path: &str) -> Option<Uuid> {
    page.or_else(|| item_of_path(path))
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
/// source is a deleted item's path, and the menu links (Live and staged) that lead
/// to one of the items: by what their row says, and a link that says none by its
/// path, such an item's or one of those aliases. `Item::delete_in` removes the same.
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
        .map(|l| (l.id, l.tenant, l.path.as_str(), l.page))
        .chain(
            snapshot
                .menu_links
                .iter()
                .filter(|l| !menu_link_skipped(skipped, l.id))
                .map(|l| (l.id, l.tenant, l.path.as_str(), l.page)),
        )
        .filter(|(_, tenant, path, page)| {
            page_of(*page, path).is_some_and(|item| deleted.contains(&item))
                || page.is_none()
                    && through_alias(path)
                    && alias_paths.iter().any(|(alias_tenant, alias)| {
                        alias == path && same_site(*alias_tenant, *tenant)
                    })
        })
        .map(|(id, _, _, _)| id)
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

/// Whether the stage's removal of Live alias row `id` stays unapplied
/// because the address it makes way for does not move: the row is an
/// address of an item whose revision is skipped, or of an item whose staged
/// address in the row's language is skipped (BG15x). The item keeps its Live
/// address rather than losing it while the stage keeps the new one.
fn address_kept(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
    id: Uuid,
) -> bool {
    let Some(item) = snapshot
        .live
        .rows
        .iter()
        .find(|r| r.entity_type == URL_ALIAS && r.id == id)
        .and_then(|r| r.item)
    else {
        return false;
    };
    item_skipped(skipped, item)
        || snapshot
            .aliases
            .iter()
            .any(|a| item_of_path(&a.source) == Some(item) && alias_skipped(skipped, &a.alias))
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
                if !skipped.contains(&(URL_ALIAS.to_string(), id.to_string()))
                    && !address_kept(snapshot, skipped, *id)
                {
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
mod tests {
    //! Tests of [`plan_publish`]: named scenarios, then properties over random
    //! snapshots and resolutions (`proptest`; `PROPTEST_CASES` sets the count).

    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::collections::{BTreeMap, BTreeSet, HashMap};

    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;

    // ─────────────────────────────────────────────────────────────────────────────
    // Fixtures
    // ─────────────────────────────────────────────────────────────────────────────

    /// The stage being published.
    fn stage() -> Uuid {
        Uuid::from_u128(300)
    }

    /// Item `n` of the pool.
    fn item(n: u128) -> Uuid {
        Uuid::from_u128(1 + n)
    }

    /// Another stage, `n`.
    fn other_stage(n: u128) -> Uuid {
        Uuid::from_u128(200 + n)
    }

    /// An item created on the stage: its own logical item, as every writer of
    /// an item row makes it.
    fn staged_item(id: Uuid, staged_at: i64) -> StagedItem {
        StagedItem {
            id,
            group: id,
            staged_at,
            title: format!("Item {id}"),
        }
    }

    /// An item on Live: its own logical item.
    fn live_item_row(id: Uuid, changed: i64) -> LiveItem {
        LiveItem {
            id,
            group: id,
            changed,
            title: format!("Item {id}"),
        }
    }

    fn has_conflict(plan: &PublishPlan, entity_type: &str, entity_id: &str) -> bool {
        plan.conflicts()
            .iter()
            .any(|c| c.entity_type == entity_type && c.entity_id == entity_id)
    }

    // ─────────────────────────────────────────────────────────────────────────────
    // Named scenarios
    // ─────────────────────────────────────────────────────────────────────────────

    #[test]
    fn an_empty_stage_plans_nothing() {
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert_eq!(
            plan,
            PublishPlan::Writes {
                conflicts: vec![],
                steps: vec![]
            }
        );
    }

    #[test]
    fn a_skipped_alias_keeps_its_steps_and_its_menu_links_out() {
        let staged = item(0);
        let alias_id = Uuid::from_u128(1000);
        let link_id = Uuid::from_u128(2000);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            items: vec![staged_item(staged, 5)],
            aliases: vec![StagedAlias {
                tenant: None,
                id: alias_id,
                alias: "/about".into(),
                language: "en".into(),
                source: format!("/item/{staged}"),
            }],
            menu_links: vec![StagedMenuLink {
                page: None,
                tenant: None,
                id: link_id,
                path: "/about".into(),
                parent: None,
            }],
            other_stages: vec![OtherStageTouch {
                stage_id: other_stage(0),
                touch: OtherTouch::Alias {
                    alias: "/about".into(),
                    language: "en".into(),
                },
            }],
            ..PublishSnapshot::default()
        };
        let mut map = HashMap::new();
        map.insert("url_alias:/about".to_string(), Resolution::Skip);
        let plan = plan_publish(&snapshot, &ConflictResolution::PerEntity(map));
        assert_eq!(plan.steps(), &[PublishStep::MoveItem { id: staged }]);
        assert!(has_conflict(&plan, URL_ALIAS, "/about"));

        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::MoveItem { id: staged },
                PublishStep::MoveAlias { id: alias_id },
                PublishStep::MoveMenuLink { id: link_id },
            ]
        );
    }

    #[test]
    fn an_item_changed_on_live_after_its_deletion_was_staged_is_live_modified() {
        let live = item(0);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            deletions: vec![Deletion::Item {
                id: live,
                deleted_at: 10,
                base: None,
            }],
            live: LiveState {
                items: vec![live_item_row(live, 20)],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        let PublishPlan::Cancelled { conflicts } = plan else {
            panic!("Cancel with a conflict should cancel");
        };
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].entity_type, ITEM);
        assert_eq!(conflicts[0].entity_id, live.to_string());
        assert_eq!(
            conflicts[0].conflict_type,
            ConflictType::LiveModified {
                staged_at: 10,
                live_changed: 20
            }
        );

        // A Live edit before the deletion was recorded is not live modified.
        let mut earlier = snapshot.clone();
        earlier.live.items[0].changed = 9;
        assert!(detect_conflicts(&earlier).is_empty());
    }

    #[test]
    fn an_item_in_two_stages_is_cross_stage_and_skip_keeps_it_and_its_alias() {
        // A new item another stage also has a pending revision of.
        let page = item(0);
        let alias_id = Uuid::from_u128(1000);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            items: vec![staged_item(page, 10)],
            aliases: vec![StagedAlias {
                tenant: None,
                id: alias_id,
                alias: "/x".into(),
                language: "en".into(),
                source: format!("/item/{page}"),
            }],
            other_stages: vec![OtherStageTouch {
                stage_id: other_stage(1),
                touch: OtherTouch::ItemGroup { group: page },
            }],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
        assert_eq!(
            plan.conflicts()[0].conflict_type,
            ConflictType::CrossStage {
                other_stages: vec![other_stage(1)]
            }
        );
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
    }

    #[test]
    fn deleting_an_item_deletes_what_points_at_it() {
        let doomed = item(0);
        let source = format!("/item/{doomed}");
        let live_alias = Uuid::from_u128(1000);
        let staged_alias = Uuid::from_u128(1001);
        let link_to_item = Uuid::from_u128(2000);
        let link_to_alias = Uuid::from_u128(2001);
        let unrelated_link = Uuid::from_u128(2002);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            aliases: vec![StagedAlias {
                tenant: None,
                id: staged_alias,
                alias: "/doomed-too".into(),
                language: "en".into(),
                source: source.clone(),
            }],
            deletions: vec![Deletion::Item {
                id: doomed,
                deleted_at: 50,
                base: None,
            }],
            live: LiveState {
                items: vec![live_item_row(doomed, 10)],
                aliases: vec![LiveAlias {
                    tenant: None,
                    id: live_alias,
                    alias: "/doomed".into(),
                    source: source.clone(),
                }],
                menu_links: vec![
                    LiveMenuLink {
                        page: None,
                        tenant: None,
                        id: link_to_item,
                        path: source.clone(),
                    },
                    LiveMenuLink {
                        page: None,
                        tenant: None,
                        id: link_to_alias,
                        path: "/doomed".into(),
                    },
                    LiveMenuLink {
                        page: None,
                        tenant: None,
                        id: unrelated_link,
                        path: "/contact".into(),
                    },
                ],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: doomed },
                PublishStep::DeleteAlias { id: live_alias },
                PublishStep::DeleteAlias { id: staged_alias },
                PublishStep::DeleteMenuLink { id: link_to_item },
                PublishStep::DeleteMenuLink { id: link_to_alias },
            ]
        );
    }

    /// Hosted tenancy: an alias path is one site's. Deleting site A's item takes
    /// A's link to A's `/about` with it, never site B's link to B's own `/about`.
    #[test]
    fn deleting_an_item_leaves_another_sites_link_to_the_same_path() {
        let doomed = item(0);
        let site_a = Some(Uuid::from_u128(900));
        let site_b = Some(Uuid::from_u128(901));
        let alias_a = Uuid::from_u128(1000);
        let link_a = Uuid::from_u128(2000);
        let link_b = Uuid::from_u128(2001);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            deletions: vec![Deletion::Item {
                id: doomed,
                deleted_at: 50,
                base: None,
            }],
            live: LiveState {
                items: vec![live_item_row(doomed, 10)],
                aliases: vec![LiveAlias {
                    tenant: site_a,
                    id: alias_a,
                    alias: "/about".into(),
                    source: format!("/item/{doomed}"),
                }],
                menu_links: vec![
                    LiveMenuLink {
                        page: None,
                        tenant: site_a,
                        id: link_a,
                        path: "/about".into(),
                    },
                    LiveMenuLink {
                        page: None,
                        tenant: site_b,
                        id: link_b,
                        path: "/about".into(),
                    },
                ],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: doomed },
                PublishStep::DeleteAlias { id: alias_a },
                PublishStep::DeleteMenuLink { id: link_a },
            ]
        );
    }

    #[test]
    fn a_reference_to_an_item_not_on_live_is_held_and_reported() {
        let elsewhere = item(3);
        let alias_id = Uuid::from_u128(1000);
        let link_id = Uuid::from_u128(2000);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            aliases: vec![StagedAlias {
                tenant: None,
                id: alias_id,
                alias: "/held".into(),
                language: "en".into(),
                source: format!("/item/{elsewhere}"),
            }],
            menu_links: vec![StagedMenuLink {
                page: None,
                tenant: None,
                id: link_id,
                path: "/held".into(),
                parent: None,
            }],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
        assert!(has_conflict(&plan, URL_ALIAS, "/held"));
        assert!(has_conflict(&plan, MENU_LINK, &link_id.to_string()));
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert!(matches!(plan, PublishPlan::Cancelled { .. }));
    }

    #[test]
    fn item_paths_in_each_form_the_route_takes_are_references() {
        let id = Uuid::from_u128(0x0193_a5a0_abcd_7000_8000_0000_0000_00ff);
        for path in item_paths(id) {
            assert_eq!(item_of_path(&path), Some(id), "{path}");
        }
        assert_eq!(item_paths(id)[0], format!("/item/{id}"));
        // Mixed case and the braced form are not written by anything.
        assert_eq!(
            item_of_path("/item/0193A5A0-abcd-7000-8000-0000000000ff"),
            None
        );
        assert_eq!(item_of_path(&format!("/item/{}", id.braced())), None);
        assert_eq!(item_of_path("/about"), None);
    }

    #[test]
    fn an_upper_case_reference_to_an_item_not_on_live_is_held() {
        let elsewhere = Uuid::from_u128(0x0193_a5a0_abcd_7000_8000_0000_0000_00ff);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            aliases: vec![StagedAlias {
                tenant: None,
                id: Uuid::from_u128(1000),
                alias: "/shouty".into(),
                language: "en".into(),
                source: format!("/item/{}", elsewhere.to_string().to_uppercase()),
            }],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
        assert!(has_conflict(&plan, URL_ALIAS, "/shouty"));
    }

    #[test]
    fn deleting_an_item_spares_a_staged_alias_to_it_that_is_skipped() {
        let doomed = item(0);
        let alias_id = Uuid::from_u128(1000);
        let link_id = Uuid::from_u128(2000);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            aliases: vec![StagedAlias {
                tenant: None,
                id: alias_id,
                alias: "/x".into(),
                language: "en".into(),
                source: format!("/item/{doomed}"),
            }],
            menu_links: vec![StagedMenuLink {
                page: None,
                tenant: None,
                id: link_id,
                path: "/x".into(),
                parent: None,
            }],
            deletions: vec![Deletion::Item {
                id: doomed,
                deleted_at: 50,
                base: None,
            }],
            live: LiveState {
                items: vec![live_item_row(doomed, 10)],
                ..LiveState::default()
            },
            other_stages: vec![OtherStageTouch {
                stage_id: other_stage(0),
                touch: OtherTouch::Alias {
                    alias: "/x".into(),
                    language: "en".into(),
                },
            }],
            ..PublishSnapshot::default()
        };
        let mut map = HashMap::new();
        map.insert("url_alias:/x".to_string(), Resolution::Skip);
        let plan = plan_publish(&snapshot, &ConflictResolution::PerEntity(map));
        assert_eq!(plan.steps(), &[PublishStep::DeleteItem { id: doomed }]);

        // Not skipped, the same alias and its link go with the item.
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: doomed },
                PublishStep::DeleteAlias { id: alias_id },
                PublishStep::DeleteMenuLink { id: link_id },
            ]
        );
    }

    #[test]
    fn a_child_menu_link_stays_with_a_parent_held_on_the_stage() {
        let parent = Uuid::from_u128(2000);
        let child = Uuid::from_u128(2001);
        let grandchild = Uuid::from_u128(2002);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            menu_links: vec![
                StagedMenuLink {
                    page: None,
                    tenant: None,
                    id: parent,
                    path: format!("/item/{}", item(5)),
                    parent: None,
                },
                StagedMenuLink {
                    page: None,
                    tenant: None,
                    id: child,
                    path: "/contact".into(),
                    parent: Some(parent),
                },
                StagedMenuLink {
                    page: None,
                    tenant: None,
                    id: grandchild,
                    path: "/contact".into(),
                    parent: Some(child),
                },
            ],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
        for id in [parent, child, grandchild] {
            assert!(has_conflict(&plan, MENU_LINK, &id.to_string()), "{id}");
        }

        // With the parent's item on Live, all three move, parents first.
        let mut on_live = snapshot.clone();
        on_live.live.items.push(live_item_row(item(5), 1));
        let plan = plan_publish(&on_live, &ConflictResolution::OverwriteAll);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::MoveMenuLink { id: parent },
                PublishStep::MoveMenuLink { id: child },
                PublishStep::MoveMenuLink { id: grandchild },
            ]
        );
    }

    /// A staged link whose parent will not be on Live is held with what hangs
    /// under it, and reported (B400f): a parent on another stage or one the
    /// snapshot does not know, and a loop, which data stored before the rule can
    /// still hold.
    #[test]
    fn a_menu_link_whose_parent_will_not_be_on_live_is_held() {
        let id = |n: u128| Uuid::from_u128(2000 + n);
        let link = |n: u128, parent: Option<u128>| StagedMenuLink {
            page: None,
            tenant: None,
            id: id(n),
            path: format!("/page-{n}"),
            parent: parent.map(id),
        };
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            menu_links: vec![
                link(0, None),
                // Under a link that is neither on Live nor on the stage.
                link(1, Some(90)),
                link(2, Some(1)),
                // A loop, and a link under it.
                link(3, Some(4)),
                link(4, Some(3)),
                link(5, Some(4)),
            ],
            ..PublishSnapshot::default()
        };
        for resolution in [
            ConflictResolution::OverwriteAll,
            ConflictResolution::SkipAll,
        ] {
            let plan = plan_publish(&snapshot, &resolution);
            assert_eq!(plan.steps(), &[PublishStep::MoveMenuLink { id: id(0) }]);
            for n in 1..=5 {
                assert!(has_conflict(&plan, MENU_LINK, &id(n).to_string()), "{n}");
            }
        }
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert!(matches!(plan, PublishPlan::Cancelled { .. }));
    }

    /// Skipping an item's deletion keeps its aliases and menu links, the ones the
    /// stage deletes separately among them (B400f), and nothing else's.
    #[test]
    fn a_skipped_item_deletion_keeps_what_the_stage_deletes_beside_it() {
        let (page, gone) = (item(0), item(1));
        let row = |n: u128| Uuid::from_u128(n);
        let alias = |n: u128, path: &str, of: Uuid| LiveAlias {
            tenant: None,
            id: row(n),
            alias: path.into(),
            source: format!("/item/{of}"),
        };
        let link = |n: u128, path: String| LiveMenuLink {
            page: None,
            tenant: None,
            id: row(n),
            path,
        };
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            deletions: vec![
                Deletion::Item {
                    id: page,
                    deleted_at: 10,
                    base: None,
                },
                Deletion::Item {
                    id: gone,
                    deleted_at: 10,
                    base: None,
                },
                Deletion::UrlAlias {
                    id: row(1500),
                    base: None,
                },
                Deletion::UrlAlias {
                    id: row(1501),
                    base: None,
                },
                Deletion::MenuLink {
                    id: row(2500),
                    base: None,
                },
                Deletion::MenuLink {
                    id: row(2501),
                    base: None,
                },
                Deletion::MenuLink {
                    id: row(2502),
                    base: None,
                },
            ],
            live: LiveState {
                // `page` was edited on Live since; `gone` was not.
                items: vec![live_item_row(page, 20), live_item_row(gone, 5)],
                aliases: vec![alias(1500, "/page", page), alias(1501, "/gone", gone)],
                menu_links: vec![
                    link(2500, format!("/item/{page}")),
                    link(2501, "/page".into()),
                    link(2502, "/gone".into()),
                ],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: gone },
                PublishStep::DeleteAlias { id: row(1501) },
                PublishStep::DeleteMenuLink { id: row(2502) },
            ]
        );
    }

    /// An alias whose text is an item path is never resolved (the alias
    /// middleware leaves `/item` alone), so a menu link with that path leads to
    /// the item it names and goes or stays with that one only (B400f).
    #[test]
    fn a_menu_link_to_an_item_is_not_a_link_through_an_alias_spelled_like_it() {
        let (named, other) = (item(0), item(1));
        let spelled = LiveAlias {
            tenant: None,
            id: Uuid::from_u128(1500),
            alias: format!("/item/{named}"),
            source: format!("/item/{other}"),
        };
        let link = Uuid::from_u128(2500);
        let deletion = |id: Uuid| Deletion::Item {
            id,
            deleted_at: 10,
            base: None,
        };
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            deletions: vec![deletion(named), deletion(other)],
            live: LiveState {
                // `other` was edited on Live since, so Skip keeps it.
                items: vec![live_item_row(named, 5), live_item_row(other, 20)],
                aliases: vec![spelled],
                menu_links: vec![LiveMenuLink {
                    page: None,
                    tenant: None,
                    id: link,
                    path: format!("/item/{named}"),
                }],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: named },
                PublishStep::DeleteMenuLink { id: link },
            ]
        );
        // The other way round: deleting `other` alone leaves the link to `named`.
        let mut only_other = snapshot;
        only_other.deletions = vec![deletion(other)];
        let plan = plan_publish(&only_other, &ConflictResolution::OverwriteAll);
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: other },
                PublishStep::DeleteAlias {
                    id: Uuid::from_u128(1500)
                },
            ]
        );
    }

    /// A staged menu link to an item publishes with that item, whatever becomes of
    /// a staged alias spelled like the item's path (B400f): the alias middleware
    /// never looks one up there, so the link does not lead through it.
    #[test]
    fn a_staged_link_to_an_item_does_not_wait_for_an_alias_spelled_like_it() {
        let (named, missing) = (item(0), item(1));
        let link = Uuid::from_u128(2000);
        let mut snapshot = PublishSnapshot {
            stage_id: stage(),
            aliases: vec![StagedAlias {
                tenant: None,
                id: Uuid::from_u128(1000),
                alias: format!("/item/{named}"),
                language: "en".into(),
                source: format!("/item/{missing}"),
            }],
            menu_links: vec![StagedMenuLink {
                page: None,
                tenant: None,
                id: link,
                path: format!("/item/{named}"),
                parent: None,
            }],
            live: LiveState {
                items: vec![live_item_row(named, 5)],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let moves = [PublishStep::MoveMenuLink { id: link }];

        // The alias is held: the item it leads to is not on Live.
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert_eq!(plan.steps(), &moves);
        assert!(
            !has_conflict(&plan, "menu_link", &link.to_string()),
            "{plan:?}"
        );

        // The alias is skipped: another stage has one of the same path.
        snapshot.other_stages = vec![OtherStageTouch {
            stage_id: other_stage(1),
            touch: OtherTouch::Alias {
                alias: format!("/item/{named}"),
                language: "en".into(),
            },
        }];
        let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
        assert_eq!(plan.steps(), &moves);
    }

    /// One path can be the alias of two items, one per language. A menu link
    /// through it depends on both, so it stays with the one that is skipped when
    /// the other's item goes (B400f).
    #[test]
    fn a_menu_link_through_two_aliases_stays_with_the_skipped_one() {
        let (kept, gone) = (item(0), item(1));
        let gone_alias = Uuid::from_u128(1500);
        let live = LiveState {
            items: vec![live_item_row(gone, 5)],
            aliases: vec![LiveAlias {
                tenant: None,
                id: gone_alias,
                alias: "/x".into(),
                source: format!("/item/{gone}"),
            }],
            ..LiveState::default()
        };
        let deletion = Deletion::Item {
            id: gone,
            deleted_at: 10,
            base: None,
        };
        let goes = [
            PublishStep::DeleteItem { id: gone },
            PublishStep::DeleteAlias { id: gone_alias },
        ];

        // A staged link, through the alias of a new page that is skipped.
        let staged = PublishSnapshot {
            stage_id: stage(),
            items: vec![staged_item(kept, 5)],
            aliases: vec![StagedAlias {
                tenant: None,
                id: Uuid::from_u128(1000),
                alias: "/x".into(),
                language: "en".into(),
                source: format!("/item/{kept}"),
            }],
            menu_links: vec![StagedMenuLink {
                page: None,
                tenant: None,
                id: Uuid::from_u128(2000),
                path: "/x".into(),
                parent: None,
            }],
            deletions: vec![deletion.clone()],
            live: live.clone(),
            other_stages: vec![OtherStageTouch {
                stage_id: other_stage(1),
                touch: OtherTouch::ItemGroup { group: kept },
            }],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&staged, &ConflictResolution::SkipAll);
        assert_eq!(plan.steps(), &goes);

        // A Live link, through a Live alias whose own deletion is skipped.
        let edited = Uuid::from_u128(1501);
        let mut on_live = PublishSnapshot {
            stage_id: stage(),
            deletions: vec![
                deletion,
                Deletion::UrlAlias {
                    id: edited,
                    base: Some("v0".into()),
                },
            ],
            live,
            ..PublishSnapshot::default()
        };
        on_live.live.rows = vec![LiveRow {
            entity_type: URL_ALIAS.into(),
            id: edited,
            version: "v1".into(),
            label: "/x".into(),
            changed: 1,
            tenant: None,
            item: None,
        }];
        on_live.live.menu_links = vec![LiveMenuLink {
            page: None,
            tenant: None,
            id: Uuid::from_u128(2500),
            path: "/x".into(),
        }];
        let plan = plan_publish(&on_live, &ConflictResolution::SkipAll);
        assert_eq!(plan.steps(), &goes);
    }

    #[test]
    fn a_live_edit_in_the_same_second_as_a_deletion_is_live_modified() {
        let live = item(0);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            deletions: vec![Deletion::Item {
                id: live,
                deleted_at: 10,
                base: None,
            }],
            live: LiveState {
                items: vec![live_item_row(live, 10)],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert!(matches!(plan, PublishPlan::Cancelled { .. }));
    }

    /// B432: an undo deletes an item its publish created against the revision
    /// the publish left current. Live still at that revision is no conflict,
    /// however recently the item changed; a later Live revision is one.
    #[test]
    fn a_deletion_against_a_revision_is_judged_by_revision_ids() {
        let live = item(0);
        let snapshot = |current: u128| PublishSnapshot {
            stage_id: stage(),
            deletions: vec![Deletion::Item {
                id: live,
                deleted_at: 10,
                base: Some(rev(1)),
            }],
            live: LiveState {
                items: vec![live_item_row(live, 50)],
                current: vec![live_current(live, Some(rev(current)))],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let unchanged = plan_publish(&snapshot(1), &ConflictResolution::Cancel);
        assert!(unchanged.conflicts().is_empty(), "{unchanged:?}");
        assert_eq!(unchanged.steps(), &[PublishStep::DeleteItem { id: live }]);
        let edited = plan_publish(&snapshot(2), &ConflictResolution::SkipAll);
        assert!(has_conflict(&edited, ITEM, &live.to_string()), "{edited:?}");
        assert!(edited.steps().is_empty(), "{edited:?}");
    }

    /// A deletion without a base serializes as it always did, so a snapshot
    /// recorded before B432 keeps its fingerprint.
    #[test]
    fn a_deletion_without_a_base_serializes_as_before() {
        let d = Deletion::Item {
            id: item(0),
            deleted_at: 3,
            base: None,
        };
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "item", "id": item(0), "deleted_at": 3 })
        );
        let back: Deletion = serde_json::from_value(json).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn a_plan_round_trips_through_json() {
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            items: vec![staged_item(item(0), 1)],
            deletions: vec![Deletion::Other {
                entity_type: "category".into(),
                entity_id: "tags".into(),
            }],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(serde_json::from_str::<PublishPlan>(&json).unwrap(), plan);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(
            serde_json::from_str::<PublishSnapshot>(&json).unwrap(),
            snapshot
        );
    }

    // ── Pending revisions (B441) ────────────────────────────────────────────────

    /// Revision `n` of the pool.
    fn rev(n: u128) -> Uuid {
        Uuid::from_u128(4000 + n)
    }

    fn pending(item: Uuid, revision: Uuid, base: Option<Uuid>, staged_at: i64) -> PendingRevision {
        PendingRevision {
            item,
            group: item,
            revision,
            base,
            staged_at,
            title: format!("Item {item}"),
        }
    }

    fn live_current(item: Uuid, revision: Option<Uuid>) -> LiveCurrent {
        LiveCurrent { item, revision }
    }

    #[test]
    fn a_pending_revision_publishes_as_a_revision_of_the_same_item() {
        let live = item(0);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
            live: LiveState {
                items: vec![live_item_row(live, 5)],
                current: vec![live_current(live, Some(rev(0)))],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        assert_eq!(
            plan,
            PublishPlan::Writes {
                conflicts: vec![],
                steps: vec![PublishStep::PublishRevision {
                    item: live,
                    revision: rev(1)
                }]
            }
        );
        // Live's `changed` moving past the edit is no conflict: the base is still
        // current.
        let mut later = snapshot.clone();
        later.live.items[0].changed = 50;
        assert!(detect_conflicts(&later).is_empty());
    }

    #[test]
    fn a_pending_revision_whose_base_is_not_current_is_live_modified() {
        let live = item(0);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
            live: LiveState {
                items: vec![live_item_row(live, 5)],
                current: vec![live_current(live, Some(rev(2)))],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        // Decided by revision ids: Live's `changed` is before the edit here.
        let plan = plan_publish(&snapshot, &ConflictResolution::Cancel);
        let PublishPlan::Cancelled { conflicts } = plan else {
            panic!("Cancel with a conflict should cancel");
        };
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].entity_id, live.to_string());
        assert!(matches!(
            conflicts[0].conflict_type,
            ConflictType::LiveModified { .. }
        ));
        assert!(
            plan_publish(&snapshot, &ConflictResolution::SkipAll)
                .steps()
                .is_empty(),
            "Skip leaves Live on its current revision"
        );
        assert_eq!(
            plan_publish(&snapshot, &ConflictResolution::OverwriteAll).steps(),
            &[PublishStep::PublishRevision {
                item: live,
                revision: rev(1)
            }]
        );
    }

    #[test]
    fn a_pending_revision_another_stage_also_has_is_cross_stage() {
        let live = item(0);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
            live: LiveState {
                items: vec![live_item_row(live, 5)],
                current: vec![live_current(live, Some(rev(0)))],
                ..LiveState::default()
            },
            other_stages: vec![OtherStageTouch {
                stage_id: other_stage(1),
                touch: OtherTouch::ItemGroup { group: live },
            }],
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::SkipAll);
        assert_eq!(
            plan.conflicts(),
            &[ConflictInfo::new(
                ITEM,
                live.to_string(),
                ConflictType::CrossStage {
                    other_stages: vec![other_stage(1)]
                }
            )
            .with_label(format!("Item {live}"))]
        );
        assert!(plan.steps().is_empty());
    }

    #[test]
    fn a_pending_revision_of_an_item_the_stage_deletes_does_not_publish() {
        let live = item(0);
        let snapshot = PublishSnapshot {
            stage_id: stage(),
            revisions: vec![pending(live, rev(1), Some(rev(0)), 10)],
            deletions: vec![Deletion::Item {
                id: live,
                deleted_at: 20,
                base: None,
            }],
            live: LiveState {
                items: vec![live_item_row(live, 5)],
                current: vec![live_current(live, Some(rev(0)))],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let plan = plan_publish(&snapshot, &ConflictResolution::OverwriteAll);
        assert_eq!(plan.steps(), &[PublishStep::DeleteItem { id: live }]);
    }

    // ─────────────────────────────────────────────────────────────────────────────
    // Skip of a Live alias or menu link (B400f)
    // ─────────────────────────────────────────────────────────────────────────────

    /// Item 1 on Live with an alias and a menu link to it, both edited since the
    /// stage recorded their deletions, and the stage's deletion of the item,
    /// against its current revision (`by_revision`) or by a later time.
    fn edited_dependents(by_revision: bool) -> PublishSnapshot {
        let (x, a, l) = (item(1), Uuid::from_u128(1500), Uuid::from_u128(2500));
        let row = |entity: &str, id, label: &str| LiveRow {
            entity_type: entity.into(),
            id,
            version: "v1".into(),
            label: label.into(),
            changed: 1,
            tenant: None,
            item: None,
        };
        PublishSnapshot {
            stage_id: stage(),
            deletions: vec![
                Deletion::Item {
                    id: x,
                    deleted_at: 20,
                    base: by_revision.then(|| rev(0)),
                },
                Deletion::UrlAlias {
                    id: a,
                    base: Some("v0".into()),
                },
                Deletion::MenuLink {
                    id: l,
                    base: Some("v0".into()),
                },
            ],
            live: LiveState {
                items: vec![live_item_row(x, 5)],
                aliases: vec![LiveAlias {
                    id: a,
                    alias: "/a0".into(),
                    source: format!("/item/{x}"),
                    tenant: None,
                }],
                menu_links: vec![LiveMenuLink {
                    page: None,
                    id: l,
                    path: format!("/item/{x}"),
                    tenant: None,
                }],
                current: vec![live_current(x, Some(rev(0)))],
                rows: vec![row(URL_ALIAS, a, "/a0"), row(MENU_LINK, l, "Link")],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        }
    }

    /// Overwrite for each of `keys`, Skip for every other conflict.
    fn overwrite(keys: &[String]) -> ConflictResolution {
        ConflictResolution::PerEntity(
            keys.iter()
                .map(|k| (k.clone(), Resolution::Overwrite))
                .collect(),
        )
    }

    /// Whether the plan says the deletion of `entity_type:entity_id` is held
    /// because a skipped row needs it.
    fn reports_needed(plan: &PublishPlan, entity_type: &str, entity_id: &str) -> bool {
        let conflicts = serde_json::to_value(plan.conflicts()).unwrap();
        conflicts.as_array().unwrap().iter().any(|c| {
            c["entity_type"] == entity_type
                && c["entity_id"] == entity_id
                && c["conflict_type"]["kind"] == "needed_by_skipped"
        })
    }

    #[test]
    fn skipping_an_edited_alias_and_link_holds_an_overwritten_item_deletion() {
        let s = edited_dependents(true);
        let x = item(1).to_string();
        let plan = plan_publish(&s, &overwrite(&[format!("item:{x}")]));
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
        assert!(reports_needed(&plan, ITEM, &x), "{plan:?}");
        // Either row alone holds it, and with it the other, whose own Overwrite
        // cannot take it from an item that stays. Only when both go does it go.
        for gone in [
            format!("menu_link:{}", Uuid::from_u128(2500)),
            format!("url_alias:{}", Uuid::from_u128(1500)),
        ] {
            let plan = plan_publish(&s, &overwrite(&[format!("item:{x}"), gone]));
            assert!(reports_needed(&plan, ITEM, &x), "{plan:?}");
            assert!(plan.steps().is_empty(), "{:?}", plan.steps());
        }
        let all = plan_publish(&s, &ConflictResolution::OverwriteAll);
        assert_eq!(all.steps().len(), 3, "{:?}", all.steps());
        assert!(!reports_needed(&all, ITEM, &x));
    }

    #[test]
    fn skipping_an_edited_alias_and_link_holds_an_item_deletion_decided_by_time() {
        let plan = plan_publish(&edited_dependents(false), &ConflictResolution::SkipAll);
        assert!(plan.steps().is_empty(), "{:?}", plan.steps());
        assert!(
            reports_needed(&plan, ITEM, &item(1).to_string()),
            "{plan:?}"
        );
    }

    /// A menu link that reaches the item through its alias holds the item, and
    /// with the item the alias it goes through and every other alias of it, though
    /// nobody changed those and the stage deletes them itself.
    #[test]
    fn a_skipped_link_through_an_alias_holds_the_item_and_its_aliases() {
        let mut s = edited_dependents(true);
        let (x, l) = (item(1), Uuid::from_u128(2500));
        let other = Uuid::from_u128(1501);
        s.live.menu_links[0].path = "/a0".into();
        s.live.rows.remove(0);
        s.live.aliases.push(LiveAlias {
            id: other,
            alias: "/a1".into(),
            source: format!("/item/{x}"),
            tenant: None,
        });
        s.deletions.push(Deletion::UrlAlias {
            id: other,
            base: None,
        });
        for resolution in [
            overwrite(&[format!("item:{x}")]),
            ConflictResolution::SkipAll,
        ] {
            let plan = plan_publish(&s, &resolution);
            assert_eq!(plan.steps(), &[], "{resolution:?}");
            assert!(reports_needed(&plan, ITEM, &x.to_string()), "{plan:?}");
        }
        // Another site's link to the same path is not a way to this item.
        s.live.aliases[0].tenant = Some(Uuid::from_u128(1));
        s.live.menu_links[0].tenant = Some(Uuid::from_u128(2));
        let plan = plan_publish(&s, &overwrite(&[format!("item:{x}")]));
        assert!(plan.steps().contains(&PublishStep::DeleteItem { id: x }));
        assert!(
            !plan
                .steps()
                .contains(&PublishStep::DeleteMenuLink { id: l })
        );
    }

    /// A held deletion is a skipped item to the rest of the plan: its pending
    /// revision, its staged aliases and links, and the links under those stay
    /// on the stage, and what points at it on Live stays there. A second item
    /// the stage deletes, which no skipped row needs, goes as before.
    #[test]
    fn a_held_item_deletion_holds_everything_that_depends_on_it() {
        let mut s = edited_dependents(true);
        let (x, y) = (item(1), item(2));
        let path = format!("/item/{x}");
        s.live.items.push(live_item_row(y, 5));
        s.deletions.push(Deletion::Item {
            id: y,
            deleted_at: 20,
            base: None,
        });
        s.revisions
            .push(pending(x, Uuid::from_u128(5000), Some(rev(0)), 10));
        s.aliases.push(StagedAlias {
            id: Uuid::from_u128(1000),
            alias: "/staged".into(),
            language: "en".into(),
            source: path.clone(),
            tenant: None,
        });
        let link = |n: u128, path: &str, parent: Option<u128>| StagedMenuLink {
            page: None,
            id: Uuid::from_u128(n),
            path: path.into(),
            parent: parent.map(Uuid::from_u128),
            tenant: None,
        };
        s.menu_links = vec![
            link(2000, "/staged", None),
            link(2001, "/contact", Some(2000)),
            link(2002, "/contact", None),
        ];
        let plan = plan_publish(&s, &overwrite(&[format!("item:{x}")]));
        assert_eq!(
            plan.steps(),
            &[
                PublishStep::DeleteItem { id: y },
                PublishStep::MoveMenuLink {
                    id: Uuid::from_u128(2002)
                },
            ]
        );
    }

    // ─────────────────────────────────────────────────────────────────────────────
    // Random snapshots
    // ─────────────────────────────────────────────────────────────────────────────

    /// How many items the pool has. Small, so that ids, paths and stages collide
    /// often.
    const POOL: u128 = 8;
    /// The last is spelled like the path of pool item 1, which nothing refuses.
    const ALIAS_TEXTS: [&str; 5] = [
        "/a0",
        "/a1",
        "/a2",
        "/a3",
        "/item/00000000-0000-0000-0000-000000000002",
    ];
    const LANGUAGES: [&str; 2] = ["en", "fr"];
    const CONFIG_IDS: [&str; 3] = ["t0", "t1", "t2"];

    /// Where pool item `n` is. Every item is its own logical item, on Live or
    /// created on the stage; a stage's change to a Live item is a pending
    /// revision of it (`Raw::revisions`). A Live item's group is its id, or, for
    /// one config import wrote before it used ids as groups, a value of its own
    /// that no item id equals ([`legacy_group`]).
    #[derive(Debug, Clone, Copy)]
    enum Place {
        Live {
            changed: i64,
            legacy: bool,
        },
        Staged {
            staged_at: i64,
        },
        /// On another stage, or nowhere: not in the snapshot as an item.
        Elsewhere,
    }

    /// The stored group of pool item `n` when it is not the item's id: never
    /// any pool item's id, as the importers refuse an id that names a group.
    fn legacy_group(n: u128) -> Uuid {
        Uuid::from_u128(100 + n)
    }

    fn place() -> impl Strategy<Value = Place> {
        prop_oneof![
            (0..20i64, any::<bool>()).prop_map(|(changed, legacy)| Place::Live { changed, legacy }),
            (0..20i64).prop_map(|staged_at| Place::Staged { staged_at }),
            Just(Place::Elsewhere),
        ]
    }

    /// A path to pool item `n`, in any form `item_of_path` reads.
    fn item_path_any_form() -> impl Strategy<Value = String> {
        (0..POOL, 0..4usize).prop_map(|(n, form)| item_paths(item(n))[form].clone())
    }

    /// A path an alias source or a menu link can have.
    fn path() -> impl Strategy<Value = String> {
        prop_oneof![
            3 => item_path_any_form(),
            2 => (0..ALIAS_TEXTS.len()).prop_map(|i| ALIAS_TEXTS[i].to_string()),
            1 => Just("/contact".to_string()),
        ]
    }

    /// An alias source: an item path or a plain path.
    fn source() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => item_path_any_form(),
            1 => Just("/contact".to_string()),
        ]
    }

    /// An alias key and its source.
    fn alias_row() -> impl Strategy<Value = (usize, usize, String)> {
        (0..ALIAS_TEXTS.len(), 0..LANGUAGES.len(), source())
    }

    fn other_touch() -> impl Strategy<Value = OtherStageTouch> {
        let touch = prop_oneof![
            (0..POOL).prop_map(|n| OtherTouch::ItemGroup { group: item(n) }),
            (0..POOL).prop_map(|n| OtherTouch::ItemGroup {
                group: legacy_group(n)
            }),
            (0..ALIAS_TEXTS.len(), 0..LANGUAGES.len()).prop_map(|(a, l)| OtherTouch::Alias {
                alias: ALIAS_TEXTS[a].to_string(),
                language: LANGUAGES[l].to_string(),
            }),
            (0..CONFIG_IDS.len()).prop_map(|c| OtherTouch::Config {
                entity_type: "item_type".to_string(),
                entity_id: CONFIG_IDS[c].to_string(),
            }),
        ];
        (0..3u128, touch).prop_map(|(s, touch)| OtherStageTouch {
            stage_id: other_stage(s),
            touch,
        })
    }

    /// How many links [`parent_link`] can name.
    const PARENTS: usize = 10;

    /// The link a staged one can be drawn under: a staged one (which may not be
    /// there, or close a loop, as old data can), one of the first two Live links
    /// the stage may delete, a Live link it leaves alone, one on another stage, or
    /// one the snapshot knows nothing of.
    fn parent_link(n: usize) -> Uuid {
        let n = n as u128;
        Uuid::from_u128(match n {
            0..=4 => 2000 + n,
            5..=6 => 2500 + (n - 5),
            _ => 2600 + (n - 7),
        })
    }

    /// The raw draw a snapshot is built from.
    #[derive(Debug, Clone)]
    struct Raw {
        places: Vec<Place>,
        staged_aliases: Vec<(usize, usize, String)>,
        live_aliases: Vec<(usize, usize, String)>,
        /// Path, and parent by [`parent_link`].
        staged_links: Vec<(String, Option<usize>)>,
        live_links: Vec<String>,
        /// Item deletions: (pool item, deleted at, base `rev(n)` if any).
        item_deletions: Vec<(u128, i64, Option<u128>)>,
        /// Alias and menu link deletions: (Live row, base version `v{n}` if
        /// any, B432).
        alias_deletions: Vec<(usize, Option<u8>)>,
        link_deletions: Vec<(usize, Option<u8>)>,
        other_deletions: usize,
        config: Vec<(usize, Option<i64>)>,
        live_config: Vec<(usize, i64)>,
        other_stages: Vec<OtherStageTouch>,
        /// Each pool item's current revision when it is on Live: `rev(n)`.
        live_current: Vec<u128>,
        /// Pending revisions: (pool item, base `rev(n)` if any, staged at).
        revisions: Vec<(u128, Option<u128>, i64)>,
        /// The version of each Live alias (first five) and menu link (last
        /// five) row: `v{n}`.
        row_versions: Vec<u8>,
    }

    fn raw() -> impl Strategy<Value = Raw> {
        (
            prop::collection::vec(place(), POOL as usize),
            prop::collection::vec(alias_row(), 0..5),
            prop::collection::vec(alias_row(), 0..5),
            prop::collection::vec((path(), prop::option::of(0..PARENTS)), 0..5),
            prop::collection::vec(path(), 0..5),
            prop::collection::vec((0..POOL, 0..20i64, prop::option::of(0..2u128)), 0..4),
            prop::collection::vec((0..5usize, prop::option::of(0..2u8)), 0..3),
            prop::collection::vec((0..5usize, prop::option::of(0..2u8)), 0..3),
            0..2usize,
            prop::collection::vec((0..CONFIG_IDS.len(), prop::option::of(0..20i64)), 0..3),
            prop::collection::vec((0..CONFIG_IDS.len(), 0..20i64), 0..3),
            prop::collection::vec(other_touch(), 0..6),
        )
            .prop_flat_map(|first| {
                (
                    Just(first),
                    prop::collection::vec(0..2u128, POOL as usize),
                    prop::collection::vec((0..POOL, prop::option::of(0..2u128), 0..20i64), 0..4),
                    prop::collection::vec(0..2u8, 10),
                )
            })
            .prop_map(
                |(
                    (
                        places,
                        staged_aliases,
                        live_aliases,
                        staged_links,
                        live_links,
                        item_deletions,
                        alias_deletions,
                        link_deletions,
                        other_deletions,
                        config,
                        live_config,
                        other_stages,
                    ),
                    live_current,
                    revisions,
                    row_versions,
                )| Raw {
                    places,
                    staged_aliases,
                    live_aliases,
                    staged_links,
                    live_links,
                    item_deletions,
                    alias_deletions,
                    link_deletions,
                    other_deletions,
                    config,
                    live_config,
                    other_stages,
                    live_current,
                    revisions,
                    row_versions,
                },
            )
    }

    /// Build a snapshot a database could hold from a raw draw: every id in one
    /// place, aliases unique per path and language within a stage, deletion
    /// records unique.
    fn build(raw: &Raw) -> PublishSnapshot {
        let mut snapshot = PublishSnapshot {
            stage_id: stage(),
            ..PublishSnapshot::default()
        };
        for (n, place) in raw.places.iter().enumerate() {
            let id = item(n as u128);
            match *place {
                Place::Live { changed, legacy } => {
                    let mut row = live_item_row(id, changed);
                    if legacy {
                        row.group = legacy_group(n as u128);
                    }
                    snapshot.live.items.push(row);
                    snapshot
                        .live
                        .current
                        .push(live_current(id, Some(rev(raw.live_current[n]))));
                }
                Place::Staged { staged_at } => snapshot.items.push(staged_item(id, staged_at)),
                Place::Elsewhere => {}
            }
        }

        let mut keys = BTreeSet::new();
        for (n, (a, l, source)) in raw.staged_aliases.iter().enumerate() {
            if keys.insert((*a, *l)) {
                snapshot.aliases.push(StagedAlias {
                    tenant: None,
                    id: Uuid::from_u128(1000 + n as u128),
                    alias: ALIAS_TEXTS[*a].to_string(),
                    language: LANGUAGES[*l].to_string(),
                    source: source.clone(),
                });
            }
        }
        let mut keys = BTreeSet::new();
        for (n, (a, l, source)) in raw.live_aliases.iter().enumerate() {
            if keys.insert((*a, *l)) {
                snapshot.live.aliases.push(LiveAlias {
                    tenant: None,
                    id: Uuid::from_u128(1500 + n as u128),
                    alias: ALIAS_TEXTS[*a].to_string(),
                    source: source.clone(),
                });
            }
        }
        for (n, (path, parent)) in raw.staged_links.iter().enumerate() {
            let parent = parent.map(parent_link);
            snapshot.menu_links.push(StagedMenuLink {
                page: None,
                tenant: None,
                id: Uuid::from_u128(2000 + n as u128),
                path: path.clone(),
                parent,
            });
        }
        for (n, path) in raw.live_links.iter().enumerate() {
            snapshot.live.menu_links.push(LiveMenuLink {
                page: None,
                tenant: None,
                id: Uuid::from_u128(2500 + n as u128),
                path: path.clone(),
            });
        }

        // Above the staged links: the first two Live ones, the second under the
        // first and that one under the Live one the stage leaves alone, and one on
        // another stage.
        let above = |id: u128, parent: Option<u128>, live: bool| ParentLink {
            id: Uuid::from_u128(id),
            parent: parent.map(Uuid::from_u128),
            live,
            title: String::new(),
        };
        snapshot.parents = vec![above(2600, None, true), above(2601, None, false)];
        for (n, parent) in [(2500, 2600), (2501, 2500)] {
            let id = Uuid::from_u128(n);
            if snapshot.live.menu_links.iter().any(|l| l.id == id) {
                snapshot.parents.push(above(n, Some(parent), true));
            }
        }

        let mut deleted = BTreeSet::new();
        for (n, deleted_at, base) in &raw.item_deletions {
            if deleted.insert(*n) {
                snapshot.deletions.push(Deletion::Item {
                    id: item(*n),
                    deleted_at: *deleted_at,
                    base: base.map(rev),
                });
            }
        }
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        for (n, base) in &raw.alias_deletions {
            if let Some(a) = snapshot.live.aliases.get(*n)
                && seen.insert(a.id)
            {
                let base = base.map(|b| format!("v{b}"));
                if base.is_some() {
                    rows.push(LiveRow {
                        entity_type: URL_ALIAS.to_string(),
                        id: a.id,
                        version: format!("v{}", raw.row_versions[*n]),
                        label: a.alias.clone(),
                        changed: 1,
                        tenant: None,
                        item: None,
                    });
                }
                snapshot
                    .deletions
                    .push(Deletion::UrlAlias { id: a.id, base });
            }
        }
        let mut seen = BTreeSet::new();
        for (n, base) in &raw.link_deletions {
            if let Some(l) = snapshot.live.menu_links.get(*n)
                && seen.insert(l.id)
            {
                let base = base.map(|b| format!("v{b}"));
                if base.is_some() {
                    rows.push(LiveRow {
                        entity_type: MENU_LINK.to_string(),
                        id: l.id,
                        version: format!("v{}", raw.row_versions[5 + *n]),
                        label: l.path.clone(),
                        changed: 1,
                        tenant: None,
                        item: None,
                    });
                }
                snapshot
                    .deletions
                    .push(Deletion::MenuLink { id: l.id, base });
            }
        }
        snapshot.live.rows = rows;
        for n in 0..raw.other_deletions {
            snapshot.deletions.push(Deletion::Other {
                entity_type: "category".to_string(),
                entity_id: format!("term{n}"),
            });
        }

        let mut seen = BTreeSet::new();
        for (c, staged_at) in &raw.config {
            if seen.insert(*c) {
                snapshot.config.push(StagedConfig {
                    entity_type: "item_type".to_string(),
                    entity_id: CONFIG_IDS[*c].to_string(),
                    staged_at: *staged_at,
                });
            }
        }
        let mut seen = BTreeSet::new();
        for (c, changed) in &raw.live_config {
            if seen.insert(*c) {
                snapshot.live.config.push(LiveConfig {
                    entity_type: "item_type".to_string(),
                    entity_id: CONFIG_IDS[*c].to_string(),
                    changed: *changed,
                });
            }
        }
        snapshot.other_stages = raw.other_stages.clone();
        // One pending revision per item, of any pool item: one on Live, one the
        // stage holds (which the database never makes), or one on neither.
        let mut seen = BTreeSet::new();
        for (k, (n, base, staged_at)) in raw.revisions.iter().enumerate() {
            if seen.insert(*n) {
                let id = item(*n);
                let group = snapshot
                    .live
                    .items
                    .iter()
                    .find(|l| l.id == id)
                    .map_or(id, |l| l.group);
                snapshot.revisions.push(PendingRevision {
                    item: id,
                    group,
                    revision: Uuid::from_u128(5000 + k as u128),
                    base: base.map(rev),
                    staged_at: *staged_at,
                    title: format!("Item {id}"),
                });
            }
        }
        snapshot
    }

    /// Every key a per entity resolution could name.
    fn resolution_keys() -> Vec<String> {
        let mut keys: Vec<String> = (0..POOL).map(|n| format!("item:{}", item(n))).collect();
        keys.extend(ALIAS_TEXTS.iter().map(|a| format!("url_alias:{a}")));
        keys.extend(CONFIG_IDS.iter().map(|c| format!("item_type:{c}")));
        keys.extend((0..5u128).map(|n| format!("menu_link:{}", Uuid::from_u128(2000 + n))));
        // The Live rows a based alias or menu link deletion names (B432).
        keys.extend((0..5u128).map(|n| format!("url_alias:{}", Uuid::from_u128(1500 + n))));
        keys.extend((0..5u128).map(|n| format!("menu_link:{}", Uuid::from_u128(2500 + n))));
        keys
    }

    fn resolution() -> impl Strategy<Value = ConflictResolution> {
        let per_entity = prop::collection::vec(
            (
                0..resolution_keys().len(),
                prop_oneof![Just(Resolution::Skip), Just(Resolution::Overwrite)],
            ),
            0..8,
        )
        .prop_map(|choices| {
            let keys = resolution_keys();
            ConflictResolution::PerEntity(
                choices
                    .into_iter()
                    .map(|(k, r)| (keys[k].clone(), r))
                    .collect(),
            )
        });
        prop_oneof![
            Just(ConflictResolution::Cancel),
            Just(ConflictResolution::SkipAll),
            Just(ConflictResolution::OverwriteAll),
            per_entity,
        ]
    }

    // ─────────────────────────────────────────────────────────────────────────────
    // Oracles
    // ─────────────────────────────────────────────────────────────────────────────

    fn staged_alias(s: &PublishSnapshot, id: Uuid) -> Option<&StagedAlias> {
        s.aliases.iter().find(|a| a.id == id)
    }

    fn staged_link(s: &PublishSnapshot, id: Uuid) -> Option<&StagedMenuLink> {
        s.menu_links.iter().find(|l| l.id == id)
    }

    /// The source of alias `id`, on the stage or on Live.
    fn any_alias_source(s: &PublishSnapshot, id: Uuid) -> Option<&str> {
        staged_alias(s, id).map(|a| a.source.as_str()).or_else(|| {
            s.live
                .aliases
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.source.as_str())
        })
    }

    /// The path of menu link `id`, on the stage or on Live.
    fn any_link_path(s: &PublishSnapshot, id: Uuid) -> Option<&str> {
        staged_link(s, id).map(|l| l.path.as_str()).or_else(|| {
            s.live
                .menu_links
                .iter()
                .find(|l| l.id == id)
                .map(|l| l.path.as_str())
        })
    }

    /// The link staged link `id` hangs under after the plan's deletes, wherever
    /// that one is: its parent, or past deleted ones, the nearest above them.
    fn parent_after(s: &PublishSnapshot, plan: &PublishPlan, id: Uuid) -> Option<Uuid> {
        let deleted = |id: &Uuid| {
            plan.steps()
                .contains(&PublishStep::DeleteMenuLink { id: *id })
        };
        let mut seen = BTreeSet::new();
        let mut parent = staged_link(s, id)?.parent;
        while let Some(p) = parent {
            if !deleted(&p) {
                return Some(p);
            }
            if !seen.insert(p) {
                // Every link of a loop is deleted: none is left.
                return None;
            }
            parent = match staged_link(s, p) {
                Some(row) => row.parent,
                None => s.parents.iter().find(|l| l.id == p)?.parent,
            };
        }
        None
    }

    /// The items whose recorded deletion the plan does not carry out.
    fn items_kept(s: &PublishSnapshot, plan: &PublishPlan) -> BTreeSet<Uuid> {
        let (items, _, _) = recorded(s);
        items
            .into_iter()
            .filter(|id| !plan.steps().contains(&PublishStep::DeleteItem { id: *id }))
            .collect()
    }

    /// The ids the stage recorded deletions of, by kind.
    fn recorded(s: &PublishSnapshot) -> (BTreeSet<Uuid>, BTreeSet<Uuid>, BTreeSet<Uuid>) {
        let mut items = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let mut links = BTreeSet::new();
        for d in &s.deletions {
            match d {
                Deletion::Item { id, .. } => {
                    items.insert(*id);
                }
                Deletion::UrlAlias { id, .. } => {
                    aliases.insert(*id);
                }
                Deletion::MenuLink { id, .. } => {
                    links.insert(*id);
                }
                Deletion::Other { .. } => {}
            }
        }
        (items, aliases, links)
    }

    /// The entities the resolution skips among the plan's conflicts.
    fn skipped_by(
        plan: &PublishPlan,
        resolution: &ConflictResolution,
    ) -> BTreeSet<(String, String)> {
        plan.conflicts()
            .iter()
            .filter(|c| {
                resolution.resolution_for(&c.entity_type, &c.entity_id) == Some(Resolution::Skip)
            })
            .map(|c| (c.entity_type.clone(), c.entity_id.clone()))
            .collect()
    }

    /// Live's aliases, menu links and items after the steps, as
    /// What is on Live: the items, each alias's text, source and site, and each
    /// menu link's path and site.
    #[derive(Debug, Clone, Default)]
    struct World {
        items: BTreeSet<Uuid>,
        aliases: std::collections::BTreeMap<Uuid, WorldAlias>,
        links: std::collections::BTreeMap<Uuid, (String, Option<Uuid>)>,
    }

    /// An alias's text, source and site.
    type WorldAlias = (String, String, Option<Uuid>);

    fn initial_world(s: &PublishSnapshot) -> World {
        World {
            items: s.live.items.iter().map(|i| i.id).collect(),
            aliases: s
                .live
                .aliases
                .iter()
                .map(|a| (a.id, (a.alias.clone(), a.source.clone(), a.tenant)))
                .collect(),
            links: s
                .live
                .menu_links
                .iter()
                .map(|l| (l.id, (l.path.clone(), l.tenant)))
                .chain(
                    s.parents
                        .iter()
                        .filter(|l| l.live && !s.live.menu_links.iter().any(|m| m.id == l.id))
                        .map(|l| (l.id, ("/elsewhere".to_string(), None))),
                )
                .collect(),
        }
    }

    fn apply(s: &PublishSnapshot, world: &mut World, step: &PublishStep) {
        match step {
            PublishStep::MoveItem { id } => {
                world.items.insert(*id);
            }
            PublishStep::DeleteItem { id } => {
                world.items.remove(id);
            }
            PublishStep::DeleteAlias { id } => {
                world.aliases.remove(id);
            }
            PublishStep::DeleteMenuLink { id } => {
                world.links.remove(id);
            }
            PublishStep::MoveAlias { id } => {
                let a = staged_alias(s, *id).unwrap();
                world
                    .aliases
                    .insert(*id, (a.alias.clone(), a.source.clone(), a.tenant));
            }
            PublishStep::MoveMenuLink { id } => {
                let l = staged_link(s, *id).unwrap();
                world.links.insert(*id, (l.path.clone(), l.tenant));
            }
            PublishStep::PublishConfig { .. }
            | PublishStep::PublishCategory { .. }
            | PublishStep::PublishRevision { .. }
            | PublishStep::DiscardDeletion { .. } => {}
        }
    }

    /// The references in `world` that point at nothing: aliases and menu links
    /// to a missing item, and menu links to a path that was their site's alias on
    /// Live (in `live_aliases`, Live's aliases before and after the publish) for
    /// an item that is now `gone`. A staged alias that never reaches Live is not a
    /// path on Live, so it gives a Live menu link nothing to point at.
    fn dangling(
        world: &World,
        gone: &BTreeSet<Uuid>,
        live_aliases: &std::collections::BTreeMap<Uuid, WorldAlias>,
    ) -> BTreeSet<(&'static str, Uuid)> {
        let mut out = BTreeSet::new();
        for (id, (_, source, _)) in &world.aliases {
            if let Some(item) = item_of_path(source)
                && !world.items.contains(&item)
            {
                out.insert(("alias", *id));
            }
        }
        for (id, (path, tenant)) in &world.links {
            let serves = |(text, _, site): &WorldAlias| text == path && same_site(*site, *tenant);
            let missing = match item_of_path(path) {
                Some(item) => !world.items.contains(&item),
                // One path can be two items' alias, one per language: a link is
                // served while one of its own site is on Live
                // (`a_menu_link_through_two_aliases_stays_with_the_skipped_one`).
                None => {
                    live_aliases
                        .values()
                        .any(|a| serves(a) && item_of_path(&a.1).is_some_and(|i| gone.contains(&i)))
                        && !world.aliases.values().any(serves)
                }
            };
            if missing {
                out.insert(("menu_link", *id));
            }
        }
        out
    }

    /// `s` with each alias and menu link on the site `sites` draws for it, or on
    /// none it names, and each changed Live row on its own row's site.
    fn on_sites(mut s: PublishSnapshot, sites: &[Option<u128>]) -> PublishSnapshot {
        let mut drawn = sites
            .iter()
            .map(|site| site.map(|n| Uuid::from_u128(9000 + n)));
        let mut next = || drawn.next().flatten();
        s.aliases.iter_mut().for_each(|a| a.tenant = next());
        s.live.aliases.iter_mut().for_each(|a| a.tenant = next());
        s.menu_links.iter_mut().for_each(|l| l.tenant = next());
        s.live.menu_links.iter_mut().for_each(|l| l.tenant = next());
        for row in &mut s.live.rows {
            let alias = s.live.aliases.iter().find(|a| a.id == row.id);
            let link = s.live.menu_links.iter().find(|l| l.id == row.id);
            row.tenant = alias.map(|a| a.tenant).or(link.map(|l| l.tenant)).flatten();
        }
        s
    }

    // ─────────────────────────────────────────────────────────────────────────────
    // Properties
    // ─────────────────────────────────────────────────────────────────────────────

    proptest! {
        /// Steps run in phase order, and each step's reference is on Live or was
        /// put there by an earlier step.
        #[test]
        fn steps_run_in_phase_order_with_references_satisfied(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let mut world = initial_world(&s);
            let mut phase = PublishPhase::ConfigTypes;
            for step in plan.steps() {
                prop_assert!(step.phase() >= phase, "{step:?} after phase {phase}");
                phase = step.phase();
                let reference = match step {
                    PublishStep::MoveAlias { id } => item_of_path(&staged_alias(&s, *id).unwrap().source),
                    PublishStep::MoveMenuLink { id } => item_of_path(&staged_link(&s, *id).unwrap().path),
                    PublishStep::PublishRevision { item, .. } => Some(*item),
                    _ => None,
                };
                if let Some(item) = reference {
                    prop_assert!(world.items.contains(&item), "{step:?} points at {item}, not on Live");
                }
                if let PublishStep::MoveMenuLink { id } = step
                    && let Some(parent) = parent_after(&s, &plan, *id)
                {
                    prop_assert!(world.links.contains_key(&parent), "{step:?} hangs under {parent}, not on Live");
                }
                apply(&s, &mut world, step);
            }
        }

        /// Cancel with any conflict writes nothing; a cancel happens only then.
        #[test]
        fn cancel_with_a_conflict_writes_nothing(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let is_cancel = matches!(resolution, ConflictResolution::Cancel);
            match &plan {
                PublishPlan::Cancelled { conflicts } => {
                    prop_assert!(is_cancel);
                    prop_assert!(!conflicts.is_empty());
                }
                PublishPlan::Writes { conflicts, .. } => {
                    prop_assert!(!is_cancel || conflicts.is_empty());
                }
            }
            if is_cancel && !plan.conflicts().is_empty() {
                prop_assert!(plan.steps().is_empty());
            }
        }

        /// A skipped entity and what depends on it appear in no step.
        #[test]
        fn skipped_entities_and_their_dependents_are_not_written(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let (item_records, alias_records, link_records) = recorded(&s);
            // An item held for a skipped row is skipped too, whatever was chosen
            // for it.
            let mut skipped = skipped_by(&plan, &resolution);
            for c in plan.conflicts() {
                if matches!(c.conflict_type, ConflictType::NeededBySkipped { .. }) {
                    skipped.insert((c.entity_type.clone(), c.entity_id.clone()));
                }
            }
            for step in plan.steps() {
                // Whatever deletes it, recorded or taken with its item (B400f).
                if let PublishStep::DeleteAlias { id } = step {
                    prop_assert!(!skipped.contains(&(URL_ALIAS.into(), id.to_string())), "{step:?}");
                }
                if let PublishStep::DeleteMenuLink { id } = step {
                    prop_assert!(!skipped.contains(&(MENU_LINK.into(), id.to_string())), "{step:?}");
                }
                match step {
                    PublishStep::MoveItem { id }
                    | PublishStep::DeleteItem { id }
                    | PublishStep::PublishRevision { item: id, .. } => {
                        prop_assert!(!skipped.contains(&(ITEM.into(), id.to_string())), "{step:?}");
                    }
                    PublishStep::MoveAlias { id } => {
                        let a = staged_alias(&s, *id).unwrap();
                        prop_assert!(!skipped.contains(&(URL_ALIAS.into(), a.alias.clone())), "{step:?}");
                        if let Some(item) = item_of_path(&a.source) {
                            prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                        }
                    }
                    PublishStep::MoveMenuLink { id } => {
                        let l = staged_link(&s, *id).unwrap();
                        prop_assert!(!skipped.contains(&(MENU_LINK.into(), id.to_string())), "{step:?}");
                        // A path names an item or leads through an alias, not both
                        // (`a_staged_link_to_an_item_does_not_wait_for_an_alias_spelled_like_it`).
                        let depends_on = match item_of_path(&l.path) {
                            Some(item) => (ITEM.to_string(), item.to_string()),
                            None => (URL_ALIAS.to_string(), l.path.clone()),
                        };
                        prop_assert!(!skipped.contains(&depends_on), "{step:?}");
                    }
                    // Taken with its item, or recorded beside the deletion of
                    // its item (B400f): no row of an item whose deletion is
                    // skipped goes, and no skipped staged alias. A deletion of a
                    // row whose item the stage only edits is a change of its own.
                    PublishStep::DeleteAlias { id } => {
                        let item = item_of_path(any_alias_source(&s, *id).unwrap());
                        prop_assert!(alias_records.contains(id) || item.is_some(), "{step:?}");
                        if let Some(item) = item
                            && (!alias_records.contains(id) || item_records.contains(&item))
                        {
                            prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                        }
                        if let Some(a) = staged_alias(&s, *id) {
                            prop_assert!(!skipped.contains(&(URL_ALIAS.into(), a.alias.clone())), "{step:?}");
                        }
                    }
                    PublishStep::DeleteMenuLink { id } => {
                        if let Some(item) = item_of_path(any_link_path(&s, *id).unwrap())
                            && (!link_records.contains(id) || item_records.contains(&item))
                        {
                            prop_assert!(!skipped.contains(&(ITEM.into(), item.to_string())), "{step:?}");
                        }
                        // Nor a link through an alias that stays because it, or
                        // its item, is skipped.
                        let path = any_link_path(&s, *id).unwrap();
                        if !link_records.contains(id) && item_of_path(path).is_none() {
                            // A staged alias serves only the links beside it.
                            let staged = staged_link(&s, *id).is_some();
                            let stays = staged && s.aliases.iter().any(|a| a.alias == path
                                && (skipped.contains(&(URL_ALIAS.into(), a.alias.clone()))
                                    || item_of_path(&a.source).is_some_and(|i| skipped.contains(&(ITEM.into(), i.to_string())))))
                                || s.live.rows.iter().any(|r| r.entity_type == URL_ALIAS && r.label == path
                                    && skipped.contains(&(URL_ALIAS.into(), r.id.to_string())));
                            prop_assert!(!stays, "{step:?}: its alias stays");
                        }
                    }
                    _ => {}
                }
            }
        }

        /// Every entity another stage also touches, or that Live changed after it
        /// was staged, is reported (checked against an independent oracle).
        #[test]
        fn every_cross_stage_or_live_modified_entity_is_a_conflict(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let reported = |t: &str, id: &str, cross: bool| plan.conflicts().iter().any(|c| {
                c.entity_type == t && c.entity_id == id && matches!(
                    (&c.conflict_type, cross),
                    (ConflictType::CrossStage { .. }, true) | (ConflictType::LiveModified { .. }, false)
                )
            });
            let others = |touch: &OtherTouch| s.other_stages.iter().any(|o| &o.touch == touch);
            for i in &s.items {
                if others(&OtherTouch::ItemGroup { group: i.group }) {
                    prop_assert!(reported(ITEM, &i.id.to_string(), true), "cross stage {i:?}");
                }
            }
            for r in &s.revisions {
                if others(&OtherTouch::ItemGroup { group: r.group }) {
                    prop_assert!(reported(ITEM, &r.item.to_string(), true), "cross stage {r:?}");
                }
                if let Some(current) = s.live.current.iter().find(|c| c.item == r.item)
                    && current.revision != r.base
                {
                    prop_assert!(reported(ITEM, &r.item.to_string(), false), "live modified {r:?}");
                }
            }
            for d in &s.deletions {
                if let Deletion::Item { id, deleted_at, base } = d
                    && let Some(l) = s.live.items.iter().find(|l| l.id == *id)
                {
                    if others(&OtherTouch::ItemGroup { group: l.group }) {
                        prop_assert!(reported(ITEM, &id.to_string(), true), "cross stage deletion {d:?}");
                    }
                    // A deletion recorded against a revision (B432) is judged
                    // by revision ids, any other by time.
                    let modified = match base {
                        Some(base) => s
                            .live
                            .current
                            .iter()
                            .find(|c| c.item == *id)
                            .is_none_or(|c| c.revision != Some(*base)),
                        None => l.changed >= *deleted_at,
                    };
                    if modified {
                        prop_assert!(reported(ITEM, &id.to_string(), false), "live modified deletion {d:?}");
                    }
                }
            }
            for a in &s.aliases {
                if others(&OtherTouch::Alias { alias: a.alias.clone(), language: a.language.clone() }) {
                    prop_assert!(reported(URL_ALIAS, &a.alias, true), "cross stage {a:?}");
                }
            }
            for c in &s.config {
                if others(&OtherTouch::Config { entity_type: c.entity_type.clone(), entity_id: c.entity_id.clone() }) {
                    prop_assert!(reported(&c.entity_type, &c.entity_id, true), "cross stage {c:?}");
                }
                let live = s.live.config.iter().find(|l| l.entity_id == c.entity_id);
                if let (Some(staged_at), Some(live)) = (c.staged_at, live)
                    && live.changed > staged_at
                {
                    prop_assert!(reported(&c.entity_type, &c.entity_id, false), "live modified {c:?}");
                }
            }
        }

        /// Every step names something of the stage: a staged entity, a deletion
        /// it recorded, or a reference to an item the same plan deletes.
        #[test]
        fn the_plan_names_only_the_stage_and_what_its_deletions_cascade_to(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let (item_records, alias_records, link_records) = recorded(&s);
            let deleted: BTreeSet<Uuid> = plan.steps().iter().filter_map(|st| match st {
                PublishStep::DeleteItem { id } => Some(*id),
                _ => None,
            }).collect();
            let to_deleted = |path: &str| item_of_path(path).is_some_and(|id| deleted.contains(&id));
            let cascaded_texts: BTreeSet<&str> = s.aliases.iter().map(|a| (a.alias.as_str(), a.source.as_str()))
                .chain(s.live.aliases.iter().map(|a| (a.alias.as_str(), a.source.as_str())))
                .filter(|(_, source)| to_deleted(source))
                .map(|(alias, _)| alias)
                .collect();
            for step in plan.steps() {
                let ok = match step {
                    PublishStep::MoveItem { id } => s.items.iter().any(|i| i.id == *id),
                    PublishStep::PublishRevision { item, revision } => s
                        .revisions
                        .iter()
                        .any(|r| r.item == *item && r.revision == *revision),
                    PublishStep::DeleteItem { id } => item_records.contains(id),
                    PublishStep::MoveAlias { id } => staged_alias(&s, *id).is_some(),
                    PublishStep::MoveMenuLink { id } => staged_link(&s, *id).is_some(),
                    PublishStep::DeleteAlias { id } => alias_records.contains(id)
                        || any_alias_source(&s, *id).is_some_and(to_deleted),
                    PublishStep::DeleteMenuLink { id } => link_records.contains(id)
                        || any_link_path(&s, *id).is_some_and(|p| to_deleted(p) || cascaded_texts.contains(p)),
                    PublishStep::DiscardDeletion { entity_type, entity_id } => s.deletions.iter().any(|d| matches!(d,
                        Deletion::Other { entity_type: t, entity_id: i } if t == entity_type && i == entity_id)),
                    PublishStep::PublishConfig { .. } | PublishStep::PublishCategory { .. } => false,
                };
                prop_assert!(ok, "{step:?} names something outside the stage");
            }
            // Nothing is written twice.
            let distinct: BTreeSet<&PublishStep> = plan.steps().iter().collect();
            prop_assert_eq!(distinct.len(), plan.steps().len());
        }

        /// The published state has no dangling reference the publish made.
        #[test]
        fn the_published_state_has_no_new_dangling_reference(
            raw in raw(),
            sites in prop::collection::vec(prop::option::weighted(0.8, 0..2u128), 20),
            resolution in resolution(),
        ) {
            let s = on_sites(build(&raw), &sites);
            let plan = plan_publish(&s, &resolution);
            let before = initial_world(&s);
            let mut after = before.clone();
            for step in plan.steps() {
                apply(&s, &mut after, step);
            }
            let gone: BTreeSet<Uuid> = before.items.difference(&after.items).copied().collect();
            let mut live_aliases = before.aliases.clone();
            live_aliases.extend(after.aliases.clone());
            let was = dangling(&before, &BTreeSet::new(), &live_aliases);
            let now = dangling(&after, &gone, &live_aliases);
            let new: Vec<_> = now.difference(&was).collect();
            prop_assert!(new.is_empty(), "dangling after publish: {new:?}");
        }

        /// After any plan no item id is on Live twice, and no logical item has
        /// a second Live row: a stage's change to a Live item publishes as a
        /// revision of it, on the same row, and every item the stage moves is a
        /// new one.
        #[test]
        fn no_item_or_logical_item_is_on_live_twice_after_a_plan(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let group_of = |id: Uuid| s.items.iter().find(|i| i.id == id).map(|i| i.group);
            let mut rows: Vec<(Uuid, Uuid)> = s.live.items.iter().map(|l| (l.id, l.group)).collect();
            // Live rows per logical item, counted.
            let per_group = |rows: &[(Uuid, Uuid)]| -> BTreeMap<Uuid, usize> {
                let mut counts = BTreeMap::new();
                for (_, g) in rows {
                    *counts.entry(*g).or_insert(0) += 1;
                }
                counts
            };
            for step in plan.steps() {
                match step {
                    PublishStep::MoveItem { id } => rows.push((*id, group_of(*id).unwrap())),
                    PublishStep::DeleteItem { id } => rows.retain(|(i, _)| i != id),
                    PublishStep::PublishRevision { item, .. } => {
                        prop_assert!(rows.iter().any(|(i, _)| i == item), "{step:?}: not on Live");
                    }
                    _ => {}
                }
            }
            let ids: BTreeSet<Uuid> = rows.iter().map(|(i, _)| *i).collect();
            prop_assert_eq!(ids.len(), rows.len(), "an item on Live twice: {:?}", rows);
            for (group, count) in per_group(&rows) {
                prop_assert!(
                    count == 1,
                    "logical item {group} has {count} Live rows after the plan"
                );
            }
        }

        /// B432: no item is reported live modified without a cause: a
        /// deletion recorded against a revision Live no longer has, a deletion
        /// by time with a Live change at or after it, or a pending revision
        /// whose base is not current. An undo's deletion of an item its
        /// publish created, against the revision Live still has, is never a
        /// conflict however recently the item changed.
        #[test]
        fn every_live_modified_item_has_a_cause(raw in raw()) {
            let s = build(&raw);
            for c in detect_conflicts(&s) {
                if c.entity_type != ITEM || !matches!(c.conflict_type, ConflictType::LiveModified { .. }) {
                    continue;
                }
                let id: Uuid = c.entity_id.parse().expect("an item id");
                let current = s.live.current.iter().find(|l| l.item == id).map(|l| l.revision);
                let live = s.live.items.iter().find(|l| l.id == id);
                let by_deletion = s.deletions.iter().any(|d| match d {
                    Deletion::Item { id: d_id, deleted_at, base } if *d_id == id => match base {
                        Some(base) => {
                            current != Some(Some(*base)) || dependent_not_kept(&s, id)
                        }
                        None => live.is_some_and(|l| l.changed >= *deleted_at),
                    },
                    _ => false,
                });
                let by_revision = s
                    .revisions
                    .iter()
                    .any(|r| r.item == id && current.is_some_and(|c| c != r.base));
                prop_assert!(by_deletion || by_revision, "no cause for {c:?}");
            }
        }

        /// B432: an alias or menu link is reported live modified only when a
        /// based deletion names it and its Live row is of another version.
        #[test]
        fn every_live_modified_row_has_a_cause(raw in raw()) {
            let s = build(&raw);
            for c in detect_conflicts(&s) {
                let row = c.entity_type == URL_ALIAS || c.entity_type == MENU_LINK;
                if !row || !matches!(c.conflict_type, ConflictType::LiveModified { .. }) {
                    continue;
                }
                let id: Uuid = c.entity_id.parse().expect("a row id");
                let live = s.live.rows.iter().find(|r| r.id == id && r.entity_type == c.entity_type);
                let based = s.deletions.iter().find_map(|d| match d {
                    Deletion::UrlAlias { id: d_id, base: Some(b) } if *d_id == id => Some(b),
                    Deletion::MenuLink { id: d_id, base: Some(b) } if *d_id == id => Some(b),
                    _ => None,
                });
                prop_assert!(
                    live.zip(based).is_some_and(|(l, b)| l.version != *b),
                    "no cause for {c:?}"
                );
            }
        }

        /// A Live alias or menu link changed since a based deletion was recorded
        /// (B432) is deleted only by an Overwrite of that row itself: not by
        /// the deletion of the item it points at, whether that deletion is by
        /// revision or by time and whatever the item's own resolution (B400f).
        #[test]
        fn a_changed_row_goes_only_by_an_overwrite(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let PublishPlan::Writes { steps, .. } = plan_publish(&s, &resolution) else {
                return Ok(());
            };
            for (entity, id) in modified_rows(&s) {
                let step = if entity == URL_ALIAS {
                    PublishStep::DeleteAlias { id }
                } else {
                    PublishStep::DeleteMenuLink { id }
                };
                let overwritten = resolution.resolution_for(entity, &id.to_string())
                    == Some(Resolution::Overwrite);
                prop_assert!(
                    overwritten || !steps.contains(&step),
                    "{entity} {id} deleted without an Overwrite"
                );
            }
        }

        /// A row an editor skipped leads where it led (B400f): the item it
        /// points at is still on Live, and so is the alias a kept menu link goes
        /// through to an item the stage deletes.
        #[test]
        fn a_skipped_live_row_keeps_what_it_leads_to(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let skipped = skipped_by(&plan, &resolution);
            let (item_records, _, _) = recorded(&s);
            let before = initial_world(&s);
            let mut after = before.clone();
            for step in plan.steps() {
                apply(&s, &mut after, step);
            }
            for (id, (_, source, _)) in &before.aliases {
                if skipped.contains(&(URL_ALIAS.into(), id.to_string())) {
                    prop_assert!(after.aliases.contains_key(id));
                    if let Some(item) = item_of_path(source).filter(|i| before.items.contains(i)) {
                        prop_assert!(after.items.contains(&item), "alias {id} leads to {item}, gone");
                    }
                }
            }
            for (id, (path, _)) in &before.links {
                if !skipped.contains(&(MENU_LINK.into(), id.to_string())) {
                    continue;
                }
                prop_assert!(after.links.contains_key(id));
                if let Some(item) = item_of_path(path).filter(|i| before.items.contains(i)) {
                    prop_assert!(after.items.contains(&item), "link {id} leads to {item}, gone");
                }
                for (alias, (text, source, _)) in &before.aliases {
                    if item_of_path(path).is_none()
                        && text == path
                        && let Some(item) = item_of_path(source)
                        && item_records.contains(&item)
                    {
                        prop_assert!(after.aliases.contains_key(alias), "link {id} lost alias {alias}");
                        let kept = after.items.contains(&item) || !before.items.contains(&item);
                        prop_assert!(
                            kept,
                            "link {id} leads through {alias} to {item}, gone"
                        );
                    }
                }
            }
        }

        /// An item that stays though the stage deletes it keeps every alias and
        /// menu link its deletion would have taken from Live, the ones the stage
        /// deletes in records of their own among them, whatever was chosen for
        /// those (B400f).
        #[test]
        fn an_item_that_stays_keeps_its_aliases_and_menu_links(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            for x in items_kept(&s, &plan) {
                let leads = |path: &str| item_of_path(path) == Some(x);
                for a in s.live.aliases.iter().filter(|a| leads(&a.source)) {
                    let goes = plan.steps().contains(&PublishStep::DeleteAlias { id: a.id });
                    prop_assert!(!goes, "alias {} of {}", a.id, x);
                    for l in s.live.menu_links.iter().filter(|l| l.path == a.alias && item_of_path(&l.path).is_none()) {
                        let goes = plan.steps().contains(&PublishStep::DeleteMenuLink { id: l.id });
                        prop_assert!(!goes, "link {} through {} to {}", l.id, a.id, x);
                    }
                }
                for l in s.live.menu_links.iter().filter(|l| leads(&l.path)) {
                    let goes = plan.steps().contains(&PublishStep::DeleteMenuLink { id: l.id });
                    prop_assert!(!goes, "link {} to {}", l.id, x);
                }
            }
        }

        /// A staged menu link that stays on the stage is skipped, depends on
        /// something skipped, or is reported (B400f): none is left without a word,
        /// a loop and a parent on another stage among the reasons.
        #[test]
        fn every_menu_link_left_on_the_stage_is_skipped_or_reported(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            if matches!(plan, PublishPlan::Cancelled { .. }) {
                return Ok(());
            }
            let mut skipped = skipped_by(&plan, &resolution);
            skipped.extend(items_kept(&s, &plan).iter().map(|x| (ITEM.to_string(), x.to_string())));
            let skips = |entity: &str, id: String| skipped.contains(&(entity.to_string(), id));
            let to_skipped = |path: &str| item_of_path(path).is_some_and(|i| skips(ITEM, i.to_string()));
            for l in &s.menu_links {
                let written = plan.steps().iter().any(|st| matches!(st,
                    PublishStep::MoveMenuLink { id } | PublishStep::DeleteMenuLink { id } if *id == l.id));
                if written || has_conflict(&plan, MENU_LINK, &l.id.to_string()) {
                    continue;
                }
                // Somewhere at or above it, something is skipped.
                let mut at = Some(l.id);
                let mut cause = false;
                for _ in 0..=s.menu_links.len() {
                    let Some(row) = at.and_then(|id| staged_link(&s, id)) else { break };
                    cause |= skips(MENU_LINK, row.id.to_string())
                        || skips(URL_ALIAS, row.path.clone())
                        || to_skipped(&row.path)
                        || s.aliases.iter().any(|a| a.alias == row.path && to_skipped(&a.source));
                    at = parent_after(&s, &plan, row.id);
                }
                prop_assert!(cause, "{l:?} stays without a word");
            }
        }

        /// An item deletion is reported as needed exactly when a skipped Live
        /// row needs it: an alias to the item, or a menu link to it or through
        /// one of its aliases (B400f). None is held without that cause.
        #[test]
        fn a_deletion_is_held_for_a_skipped_row_only_when_one_needs_it(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let plan = plan_publish(&s, &resolution);
            let skipped = skipped_by(&plan, &resolution);
            let (item_records, _, _) = recorded(&s);
            for x in item_records {
                let paths = item_paths(x).to_vec();
                let skip = |entity: &str, id: Uuid| skipped.contains(&(entity.to_string(), id.to_string()));
                // The texts of the aliases deleting `x` would take: Live's, and
                // staged ones unless the path is a cross stage conflict skipped.
                let cross = |a: &StagedAlias| {
                    plan.conflicts().iter().any(|c| {
                        c.entity_type == URL_ALIAS
                            && c.entity_id == a.alias
                            && matches!(c.conflict_type, ConflictType::CrossStage { .. })
                    })
                };
                let texts: BTreeSet<&str> = s.live.aliases.iter()
                    .filter(|a| paths.contains(&a.source)).map(|a| a.alias.as_str())
                    .chain(s.aliases.iter()
                        .filter(|a| paths.contains(&a.source)
                            && !(cross(a) && skipped.contains(&(URL_ALIAS.to_string(), a.alias.clone()))))
                        .map(|a| a.alias.as_str()))
                    .collect();
                let needed = s.live.aliases.iter().any(|a| paths.contains(&a.source) && skip(URL_ALIAS, a.id))
                    || s.live.menu_links.iter().any(|l| skip(MENU_LINK, l.id)
                        && (paths.contains(&l.path)
                            || item_of_path(&l.path).is_none() && texts.contains(l.path.as_str())));
                prop_assert_eq!(reports_needed(&plan, ITEM, &x.to_string()), needed, "item {}", x);
                if needed {
                    let goes = plan.steps().contains(&PublishStep::DeleteItem { id: x });
                    prop_assert!(!goes, "item {} is needed and deleted", x);
                }
            }
        }

        /// The decision survives a JSON round trip of its input.
        #[test]
        fn a_snapshot_round_trips_and_plans_the_same(raw in raw(), resolution in resolution()) {
            let s = build(&raw);
            let back: PublishSnapshot = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            prop_assert_eq!(&back, &s);
            prop_assert_eq!(plan_publish(&back, &resolution), plan_publish(&s, &resolution));
        }
    }

    /// Whether deleting item `id` would take a Live alias or menu link the
    /// stage does not delete, by a based deletion, as it was (B432): written
    /// out from the rule rather than calling it.
    fn dependent_not_kept(s: &PublishSnapshot, id: Uuid) -> bool {
        let paths: Vec<String> = item_paths(id).to_vec();
        let aliases: Vec<&LiveAlias> = s
            .live
            .aliases
            .iter()
            .filter(|a| paths.contains(&a.source))
            .collect();
        let alias_paths: Vec<&str> = aliases
            .iter()
            .map(|a| a.alias.as_str())
            .chain(
                s.aliases
                    .iter()
                    .filter(|a| paths.contains(&a.source))
                    .map(|a| a.alias.as_str()),
            )
            .collect();
        let links = s
            .live
            .menu_links
            .iter()
            .filter(|l| paths.contains(&l.path) || alias_paths.contains(&l.path.as_str()));
        let kept = |entity: &str, row: Uuid| {
            let base = s.deletions.iter().find_map(|d| match d {
                Deletion::UrlAlias { id, base: Some(b) } if entity == URL_ALIAS && *id == row => {
                    Some(b)
                }
                Deletion::MenuLink { id, base: Some(b) } if entity == MENU_LINK && *id == row => {
                    Some(b)
                }
                _ => None,
            });
            let version = s
                .live
                .rows
                .iter()
                .find(|r| r.entity_type == entity && r.id == row)
                .map(|r| &r.version);
            base.is_some_and(|b| version.is_none_or(|v| v == b))
        };
        aliases.iter().any(|a| !kept(URL_ALIAS, a.id))
            || links.into_iter().any(|l| !kept(MENU_LINK, l.id))
    }
}
