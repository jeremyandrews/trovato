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
//! - Every step names an entity of the stage: a staged entity, a deletion the
//!   stage recorded, or an alias or menu link (on Live or on the stage) that
//!   points at an item the same plan deletes.
//! - The published state has no reference the publish left dangling: deleting
//!   an item removes the aliases and menu links pointing at it, as deleting a
//!   Live item directly does (`Item::delete_in`), and an alias or menu link
//!   whose item will not be on Live is held on its stage and reported.

use std::collections::{BTreeMap, BTreeSet};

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
}

/// One thing another stage holds of an entity this stage also touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OtherTouch {
    /// A copy of, or a deletion of, the logical item `group`.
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
    /// Delete a menu link, and the stage's deletion record of it if any.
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
}

impl PublishStep {
    /// The phase this step belongs to.
    pub fn phase(&self) -> PublishPhase {
        match self {
            PublishStep::PublishConfig { .. } => PublishPhase::ConfigTypes,
            PublishStep::PublishCategory { .. } => PublishPhase::Categories,
            PublishStep::MoveItem { .. } | PublishStep::DeleteItem { .. } => PublishPhase::Items,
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
    let items = plan_items(snapshot, &skipped_entities(&conflicts, resolution));
    let held = plan_dependents(snapshot, &skipped_entities(&conflicts, resolution), &items).held;
    conflicts.extend(held);

    if matches!(resolution, ConflictResolution::Cancel) && !conflicts.is_empty() {
        return PublishPlan::Cancelled { conflicts };
    }

    let dependents = plan_dependents(snapshot, &skipped_entities(&conflicts, resolution), &items);
    let mut steps = Vec::new();
    steps.extend(items.steps);
    steps.extend(dependents.steps);
    PublishPlan::Writes { conflicts, steps }
}

// ── Conflicts ───────────────────────────────────────────────────────────────

/// Every conflict the snapshot shows, before any resolution: config, aliases,
/// then items. References held back are added by [`plan_dependents`].
pub fn detect_conflicts(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    let mut conflicts = Vec::new();
    conflicts.extend(config_cross_stage(snapshot));
    conflicts.extend(config_live_modified(snapshot));
    conflicts.extend(alias_cross_stage(snapshot));
    conflicts.extend(item_cross_stage(snapshot));
    conflicts.extend(item_live_modified(snapshot));
    conflicts
}

/// The other stages that touch `touch`, sorted and without repeats.
fn other_stages_touching(snapshot: &PublishSnapshot, touch: &OtherTouch) -> Vec<Uuid> {
    let stages: BTreeSet<Uuid> = snapshot
        .other_stages
        .iter()
        .filter(|o| &o.touch == touch && o.stage_id != snapshot.stage_id)
        .map(|o| o.stage_id)
        .collect();
    stages.into_iter().collect()
}

/// Staged config entities another stage also stages.
fn config_cross_stage(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    snapshot
        .config
        .iter()
        .filter_map(|c| {
            let touch = OtherTouch::Config {
                entity_type: c.entity_type.clone(),
                entity_id: c.entity_id.clone(),
            };
            let other_stages = other_stages_touching(snapshot, &touch);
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
fn config_live_modified(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    snapshot
        .config
        .iter()
        .filter_map(|c| {
            let staged_at = c.staged_at?;
            let live_changed = snapshot
                .live
                .config
                .iter()
                .filter(|l| l.entity_type == c.entity_type && l.entity_id == c.entity_id)
                .map(|l| l.changed)
                .max()?;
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
fn alias_cross_stage(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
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
            let other_stages = other_stages_touching(snapshot, &touch);
            (!other_stages.is_empty()).then(|| {
                ConflictInfo::new(URL_ALIAS, &alias, ConflictType::CrossStage { other_stages })
                    .with_label(format!("URL alias: {alias}"))
            })
        })
        .collect()
}

/// The Live item `id`, if the snapshot has it.
fn live_item(snapshot: &PublishSnapshot, id: Uuid) -> Option<&LiveItem> {
    snapshot.live.items.iter().find(|i| i.id == id)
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
fn item_cross_stage(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    let staged = snapshot
        .items
        .iter()
        .map(|i| (i.id, Some(i.group), i.title.clone()));
    let deleted = item_deletions(snapshot).into_iter().map(|(id, _)| {
        let live = live_item(snapshot, id);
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
                other_stages_touching(snapshot, &OtherTouch::ItemGroup { group: group? });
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
fn item_live_modified(snapshot: &PublishSnapshot) -> Vec<ConflictInfo> {
    let staged = snapshot.items.iter().filter_map(|s| {
        let live_changed = snapshot
            .live
            .items
            .iter()
            .filter(|l| l.group == s.group && l.id != s.id)
            .map(|l| l.changed)
            .max()?;
        (live_changed > s.staged_at).then(|| (s.id, s.title.clone(), s.staged_at, live_changed))
    });
    let deleted = item_deletions(snapshot)
        .into_iter()
        .filter_map(|(id, deleted_at)| {
            let live = live_item(snapshot, id)?;
            (live.changed > deleted_at).then(|| (id, live.title.clone(), deleted_at, live.changed))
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

/// The item a path points at: `/item/{id}` with `id` in its canonical form,
/// the form the kernel writes and `Item::delete_in` matches.
pub fn item_of_path(path: &str) -> Option<Uuid> {
    let rest = path.strip_prefix("/item/")?;
    let id = Uuid::parse_str(rest).ok()?;
    (id.to_string() == rest).then_some(id)
}

/// The path of item `id`.
fn item_path(id: Uuid) -> String {
    format!("/item/{id}")
}

// ── Items phase ─────────────────────────────────────────────────────────────

/// The items phase, and what it leaves on Live.
#[derive(Debug, Clone, Default)]
struct ItemsPlan {
    /// MoveItem steps, then DeleteItem steps.
    steps: Vec<PublishStep>,
    /// Staged items moved to Live.
    moved: BTreeSet<Uuid>,
    /// Items deleted.
    deleted: BTreeSet<Uuid>,
}

/// Move every staged item and delete every item the stage deletes, except
/// skipped ones.
fn plan_items(snapshot: &PublishSnapshot, skipped: &BTreeSet<(String, String)>) -> ItemsPlan {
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
    let steps = moved
        .iter()
        .map(|id| PublishStep::MoveItem { id: *id })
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

/// What points at the deleted items: the aliases (Live and staged) whose
/// source is a deleted item's path, and the menu links (Live and staged) to
/// such a path or to one of those aliases. `Item::delete_in` removes the same.
fn cascade_of_deletions(
    snapshot: &PublishSnapshot,
    deleted: &BTreeSet<Uuid>,
) -> (BTreeSet<Uuid>, BTreeSet<Uuid>) {
    let sources: BTreeSet<String> = deleted.iter().map(|id| item_path(*id)).collect();
    let live_aliases = snapshot
        .live
        .aliases
        .iter()
        .filter(|a| sources.contains(&a.source))
        .map(|a| (a.id, a.alias.clone()));
    let staged_aliases = snapshot
        .aliases
        .iter()
        .filter(|a| sources.contains(&a.source))
        .map(|a| (a.id, a.alias.clone()));
    let aliases: Vec<(Uuid, String)> = live_aliases.chain(staged_aliases).collect();

    let mut paths = sources;
    paths.extend(aliases.iter().map(|(_, alias)| alias.clone()));
    let links: BTreeSet<Uuid> = snapshot
        .live
        .menu_links
        .iter()
        .map(|l| (l.id, &l.path))
        .chain(snapshot.menu_links.iter().map(|l| (l.id, &l.path)))
        .filter(|(_, path)| paths.contains(*path))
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

/// Whether a staged menu link moves. It depends on its item, and on any
/// staged alias whose path it links to.
fn menu_link_fate(
    link: &StagedMenuLink,
    skipped: &BTreeSet<(String, String)>,
    live_after: &BTreeSet<Uuid>,
    unmoved_aliases: &BTreeMap<String, Unmoved>,
) -> Option<Unmoved> {
    if skipped.contains(&(MENU_LINK.to_string(), link.id.to_string())) {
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
/// deleted and whose target will be on Live.
fn plan_dependents(
    snapshot: &PublishSnapshot,
    skipped: &BTreeSet<(String, String)>,
    items: &ItemsPlan,
) -> DependentsPlan {
    let (mut delete_aliases, mut delete_links) = cascade_of_deletions(snapshot, &items.deleted);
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

    let mut move_links = BTreeSet::new();
    for link in snapshot
        .menu_links
        .iter()
        .filter(|l| !delete_links.contains(&l.id))
    {
        match menu_link_fate(link, skipped, &live_after, &unmoved_aliases) {
            None => {
                move_links.insert(link.id);
            }
            Some(Unmoved::Held) => {
                held.push(held_conflict(MENU_LINK, link.id.to_string(), &link.path));
            }
            Some(Unmoved::Skipped) => {}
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
