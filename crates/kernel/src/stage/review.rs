//! What publishing a stage will change, for a person or a client to read
//! before they publish: the [`StageReview`].
//!
//! A review is built from the same [`PublishSnapshot`] and the same
//! [`plan_publish`](super::plan::plan_publish) result a publish uses, plus a
//! few display details (names, titles, revision ids) the plan does not need.
//! Its [`fingerprint`](StageReview::fingerprint) is a SHA-256 of the
//! canonical JSON of the snapshot, the plan for the resolution reviewed, and
//! the current revision of every item the snapshot names.
//! `StageService::publish_reviewed` recomputes it inside the publish
//! transaction from the locked snapshot and refuses the publish
//! ([`StaleReview`]) when it differs, so what is published is what was
//! reviewed.
//!
//! [`build_review`] is pure: the database reads are in
//! [`load_details`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use super::plan::{
    Deletion, HostedTranslation, ITEM, LiveAlias, LiveItem, LiveMenuLink, MENU_LINK,
    PendingRevision, PublishPlan, PublishSnapshot, PublishStep, StagedItem, URL_ALIAS,
    item_of_path, item_paths,
};

/// The key of a stage's pending revision of an item (B441): what `discard`
/// takes, and how the review lists it.
pub const REVISION: &str = "revision";
use super::{ConflictInfo, ConflictResolution, ConflictType, PublishResult, Resolution};
use crate::models::stage::LIVE_STAGE_ID;

/// What a viewer who may not use stages is told instead of a stage's name.
pub const ANOTHER_STAGE: &str = "another stage";

// ─────────────────────────────────────────────────────────────────────────────
// Resolutions
// ─────────────────────────────────────────────────────────────────────────────

/// The resolution a surface asks for: Overwrite for each entity key in
/// `overwrite` (`type:id`, as a conflict's `entity_key` reads), Skip for
/// every other conflict; or, with `cancel_on_conflict`, publish nothing when
/// there is any conflict (the overwrite list is then ignored).
pub fn resolution_from(overwrite: &[String], cancel_on_conflict: bool) -> ConflictResolution {
    if cancel_on_conflict {
        return ConflictResolution::Cancel;
    }
    ConflictResolution::PerEntity(
        overwrite
            .iter()
            .map(|key| (key.clone(), Resolution::Overwrite))
            .collect(),
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// The review
// ─────────────────────────────────────────────────────────────────────────────

/// What publishing a stage with one resolution will change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageReview {
    /// The stage.
    pub stage_id: Uuid,
    /// Its label.
    pub stage_label: String,
    /// Its machine name.
    pub stage_machine_name: String,
    /// The resolution this review was planned with.
    pub resolution: ConflictResolution,
    /// Staged items: new, changed and deleted.
    pub items: Vec<ReviewItem>,
    /// Staged URL aliases.
    pub aliases: Vec<ReviewAlias>,
    /// Staged menu links.
    pub menu_links: Vec<ReviewMenuLink>,
    /// The stage's deletion records, each with what it takes from Live.
    pub deletions: Vec<ReviewDeletion>,
    /// The conflicts, each with what Skip keeps and what Overwrite loses.
    pub conflicts: Vec<ReviewConflict>,
    /// Every entry that will not publish, and why.
    pub held_back: Vec<HeldBack>,
    /// How many of each.
    pub counts: ReviewCounts,
    /// SHA-256 (hex) of the snapshot, the plan and the item revisions.
    pub fingerprint: String,
}

/// How a staged item changes Live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemChange {
    /// Live does not have it yet: an item created on the stage.
    New,
    /// Its pending revision replaces Live's current revision of it.
    Changed,
    /// The stage deletes it.
    Deleted,
}

/// What the publish does with one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryOutcome {
    /// It reaches Live (or, for a deletion, is applied to Live).
    Publishes,
    /// It is deleted with an item the same publish deletes.
    Removed,
    /// It stays on the stage; see [`StageReview::held_back`].
    HeldBack,
}

/// One staged item, one pending revision of a Live item, or one item the
/// stage deletes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItem {
    /// `item:{id}` for a staged item, `revision:{id}` for a pending revision
    /// of Live item `id` (B441), `deletion:item:{id}` for a deletion: what
    /// `discard` takes.
    pub key: String,
    /// The item.
    pub id: Uuid,
    /// New, changed or deleted.
    pub change: ItemChange,
    /// Its title.
    pub title: String,
    /// Who staged it: the author of its current revision, or who recorded
    /// the deletion.
    pub staged_by: Option<String>,
    /// When: the staged item's creation, the pending revision's, or the
    /// deletion's record.
    pub staged_at: Option<i64>,
    /// The Live item it replaces or deletes.
    pub live_item_id: Option<Uuid>,
    /// That Live item's current revision.
    pub live_revision_id: Option<Uuid>,
    /// The revision the stage holds: the pending revision of a changed item,
    /// a staged item's current one; `None` for a deletion.
    #[serde(default)]
    pub revision_id: Option<Uuid>,
    /// The translations a new item takes to Live with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub translations: Vec<ReviewTranslation>,
    /// What the publish does with it.
    pub outcome: EntryOutcome,
}

/// A translation of an item of the review, which goes where the item goes: it
/// has no entry of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewTranslation {
    /// The translation.
    pub id: Uuid,
    /// Its language code.
    pub language: String,
    /// Its title.
    pub title: String,
    /// Its current revision.
    pub revision_id: Option<Uuid>,
}

impl ReviewTranslation {
    /// It in words: its title and language.
    pub fn named(&self) -> String {
        format!("\u{201c}{}\u{201d} ({})", self.title, self.language)
    }
}

/// One staged URL alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAlias {
    /// `url_alias:{row id}`.
    pub key: String,
    /// The alias row.
    pub id: Uuid,
    /// The alias path.
    pub alias: String,
    /// Its language.
    pub language: String,
    /// What it points at.
    pub source: String,
    /// What a Live alias of the same path points at now, when there is one.
    #[serde(default)]
    pub live_source: Option<String>,
    /// What the publish does with it.
    pub outcome: EntryOutcome,
}

/// One staged menu link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMenuLink {
    /// `menu_link:{id}`.
    pub key: String,
    /// The link.
    pub id: Uuid,
    /// Its title.
    pub title: String,
    /// Its menu.
    pub menu: String,
    /// The path it links to.
    pub path: String,
    /// What the publish does with it.
    pub outcome: EntryOutcome,
}

/// A Live alias or menu link a deletion takes with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveDependent {
    /// The row.
    pub id: Uuid,
    /// The alias path, or the menu link's path.
    pub path: String,
    /// The alias's source, or the menu link's title.
    pub detail: String,
}

/// One deletion the stage recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDeletion {
    /// `deletion:{entity_type}:{entity_id}`.
    pub key: String,
    /// `item`, `url_alias`, `menu_link` or another kind.
    pub entity_type: String,
    /// The entity.
    pub entity_id: String,
    /// What it is: a title, an alias path, a menu link title.
    pub label: String,
    /// When the deletion was recorded.
    pub deleted_at: Option<i64>,
    /// Who recorded it.
    pub deleted_by: Option<String>,
    /// The Live aliases deleting the item removes.
    pub takes_with_aliases: Vec<LiveDependent>,
    /// The Live menu links deleting the item removes.
    pub takes_with_menu_links: Vec<LiveDependent>,
    /// The translations deleting the item removes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes_with_translations: Vec<ReviewTranslation>,
    /// What the publish does with it.
    pub outcome: EntryOutcome,
}

/// A conflict's kind, as a stable code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictCode {
    /// Another stage also changes it.
    CrossStage,
    /// Live changed after it was staged.
    LiveModified,
    /// It points at something that will not be on Live.
    MissingTarget,
    /// The deletion of an item a skipped Live alias or menu link leads to
    /// (B400f).
    NeededBySkipped,
}

/// One conflict, in words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewConflict {
    /// Its kind.
    pub code: ConflictCode,
    /// `type:id`: the key an Overwrite names.
    pub entity_key: String,
    /// Entity type.
    pub entity_type: String,
    /// Entity id.
    pub entity_id: String,
    /// What it is.
    pub label: String,
    /// The other stage(s), by name when the viewer may use stages, else
    /// "another stage". `None` unless cross stage.
    pub other_stage: Option<String>,
    /// When Live changed (live modified).
    pub live_changed_at: Option<i64>,
    /// Who changed Live, when its current revision records it.
    pub live_changed_by: Option<String>,
    /// When it was staged (live modified).
    pub staged_at: Option<i64>,
    /// What it points at (missing target), or the skipped aliases and menu
    /// links that lead to it, by label (needed by skipped).
    pub target: Option<String>,
    /// What the resolution reviewed chooses: `None` under Cancel.
    pub choice: Option<Resolution>,
    /// What Skip keeps, as a sentence.
    pub skip_keeps: String,
    /// What Overwrite loses, as a sentence.
    pub overwrite_loses: String,
}

/// Why an entry will not publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldReason {
    /// Its own conflict is skipped.
    Skipped,
    /// What it points at will not be on Live.
    MissingTarget,
    /// The deletion of an item a skipped Live alias or menu link leads to
    /// (B400f).
    NeededBySkipped,
    /// It depends on a skipped entity (its item, alias or parent link).
    DependsOnSkipped,
    /// The resolution is Cancel and there are conflicts: nothing publishes.
    Cancelled,
}

/// One entry that stays on the stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldBack {
    /// The entry's key, as in its group.
    pub key: String,
    /// `item`, `url_alias`, `menu_link` or `deletion`.
    pub kind: String,
    /// What it is.
    pub label: String,
    /// Why.
    pub reason: HeldReason,
    /// Why, as a sentence.
    pub detail: String,
    /// What it waits on: the conflict key (`type:id`) of what is skipped,
    /// or the path it points at that will not be on Live.
    #[serde(default)]
    pub waits_on: Option<String>,
}

/// How many of each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCounts {
    /// New items.
    pub items_new: usize,
    /// Changed items.
    pub items_changed: usize,
    /// Deleted items.
    pub items_deleted: usize,
    /// Staged aliases.
    pub aliases: usize,
    /// Staged menu links.
    pub menu_links: usize,
    /// Deletion records.
    pub deletions: usize,
    /// Conflicts.
    pub conflicts: usize,
    /// Entries held back.
    pub held_back: usize,
    /// Writes the plan makes.
    pub steps: usize,
}

/// A publish refused because the stage or Live changed since the review its
/// fingerprint came from. Nothing was written; `review` is the stage as it
/// is now, with the fingerprint to publish it.
#[derive(Debug, Clone)]
pub struct StaleReview {
    /// The fingerprint the publish was asked for.
    pub expected: String,
    /// The review as it is now.
    pub review: Box<StageReview>,
}

impl std::fmt::Display for StaleReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the stage or Live changed since the review (fingerprint {} is now {}); nothing was published",
            self.expected, self.review.fingerprint
        )
    }
}

impl std::error::Error for StaleReview {}

/// A request about a stage that cannot be answered as asked: no such stage
/// or entry, or one that may not be published or discarded. Its message is
/// meant for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageRequestError {
    /// No such stage, or no such entry on it.
    NotFound(String),
    /// The request is malformed or not allowed (Live, a site host).
    Refused(String),
}

impl std::fmt::Display for StageRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StageRequestError::NotFound(m) | StageRequestError::Refused(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StageRequestError {}

// ─────────────────────────────────────────────────────────────────────────────
// Publish outcome and record
// ─────────────────────────────────────────────────────────────────────────────

/// One item a publish changed or deleted, with Live's revision of it before
/// and after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedItem {
    /// The item row the step named.
    pub item_id: Uuid,
    /// Its title.
    pub title: String,
    /// New, changed or deleted.
    pub change: ItemChange,
    /// Live's current revision of the item before: the one the pending
    /// revision replaced, or the deleted item's. `None` for a new item.
    pub live_revision_before: Option<Uuid>,
    /// After: the published revision. `None` for a deletion.
    pub live_revision_after: Option<Uuid>,
}

/// What `publish_reviewed` did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishOutcome {
    /// The publish record, when the publish wrote (`None` when it was
    /// cancelled on conflicts or failed and rolled back).
    pub publish_id: Option<Uuid>,
    /// The fingerprint published.
    pub fingerprint: String,
    /// The counts, the conflicts and any failure.
    pub result: PublishResult,
    /// Each item changed or deleted, with its Live revisions.
    pub items: Vec<PublishedItem>,
}

/// One publish, as recorded in `stage_publish`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagePublishRecord {
    /// The record.
    pub id: Uuid,
    /// The stage published.
    pub stage_id: Uuid,
    /// Its label at the time.
    pub stage_label: String,
    /// Who published; `None` for the command line, or a publish no user
    /// asked for.
    pub user_id: Option<Uuid>,
    /// When the publish started and finished (Unix seconds).
    pub started: i64,
    /// When it committed.
    pub finished: i64,
    /// The fingerprint published.
    pub fingerprint: String,
    /// The resolution.
    pub resolution: serde_json::Value,
    /// The plan carried out: conflicts and steps.
    pub plan: serde_json::Value,
    /// What it wrote.
    pub counts: PublishRecordCounts,
    /// Each item changed or deleted.
    pub items: Vec<PublishedItem>,
    /// What the review showed, by group, each entry with what the publish
    /// did with it (B430). Empty for a publish recorded before.
    #[serde(default)]
    pub groups: Vec<super::groups::ReviewGroup>,
    /// What Live held before each entry the publish wrote, for an undo
    /// (B432). Empty for a publish recorded before.
    #[serde(default)]
    pub undo: Vec<super::undo::UndoEntry>,
    /// The publish this one undid, when it is an undo.
    #[serde(default)]
    pub undoes: Option<Uuid>,
    /// The publish that undid this one, once one has.
    #[serde(default)]
    pub undone_by: Option<Uuid>,
    /// The generated stage holding this publish's undo, once one was
    /// prepared.
    #[serde(default)]
    pub undo_stage_id: Option<Uuid>,
}

/// A publish record without its plan and items, for a list of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagePublishSummary {
    /// The record.
    pub id: Uuid,
    /// The stage published.
    pub stage_id: Uuid,
    /// Its label at the time.
    pub stage_label: String,
    /// Who published, as in [`StagePublishRecord::user_id`].
    pub user_id: Option<Uuid>,
    /// When the publish started (Unix seconds).
    pub started: i64,
    /// When it committed.
    pub finished: i64,
    /// What it wrote.
    pub counts: PublishRecordCounts,
    /// The publish this one undid, when it is an undo (B432).
    #[serde(default)]
    pub undoes: Option<Uuid>,
    /// The publish that undid this one, once one has (B432).
    #[serde(default)]
    pub undone_by: Option<Uuid>,
}

/// The counts a publish record keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishRecordCounts {
    /// Items moved to Live.
    pub items_published: i64,
    /// Items deleted.
    pub items_deleted: i64,
    /// Aliases and menu links moved.
    pub dependents_published: i64,
    /// Conflicts reported.
    pub conflicts: i64,
    /// Conflicts skipped.
    pub skipped: i64,
}

// ─────────────────────────────────────────────────────────────────────────────
// Discard
// ─────────────────────────────────────────────────────────────────────────────

/// What a discard removes from the stage. Never anything on Live.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardPreview {
    /// Staged items.
    pub items: Vec<Uuid>,
    /// Staged aliases.
    pub aliases: Vec<Uuid>,
    /// Staged menu links.
    pub menu_links: Vec<Uuid>,
    /// Deletion records, by key (`deletion:{type}:{id}`).
    pub deletions: Vec<String>,
    /// Items whose pending revision on the stage goes (B441).
    #[serde(default)]
    pub revisions: Vec<Uuid>,
    /// The pending revisions that go, by revision id, in the order of
    /// `revisions`: a later edit on the stage is another revision, so a
    /// discard expecting this preview refuses it.
    #[serde(default)]
    pub revision_ids: Vec<Uuid>,
    /// The translations that go with the staged item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub translations: Vec<Uuid>,
    /// The current version of the staged item and of each translation that goes
    /// with it, as one text: words saved since are another version, so a
    /// discard expecting this preview refuses them. A preview without it, from
    /// before it was kept, is compared by the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<String>,
}

/// A discard refused because the stage no longer holds what was previewed:
/// an entry edited, or one added to or gone from what goes with it. Nothing
/// was removed; `now` is what the discard would remove now.
#[derive(Debug)]
pub struct DiscardChanged {
    /// What a discard of the entry removes now.
    pub now: DiscardPreview,
}

impl std::fmt::Display for DiscardChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the entry changed on the stage since its discard was previewed; nothing was \
             removed: preview it again",
        )
    }
}

impl std::error::Error for DiscardChanged {}

/// What `discard` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardOutcome {
    /// The stage.
    pub stage_id: Uuid,
    /// The key discarded.
    pub entity_key: String,
    /// What went.
    pub removed: DiscardPreview,
}

/// An entry a discard names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscardTarget {
    /// A staged item, with the stage's aliases and menu links to it.
    Item(Uuid),
    /// A staged alias row.
    AliasId(Uuid),
    /// Every staged alias with this path.
    AliasPath(String),
    /// A staged menu link.
    MenuLink(Uuid),
    /// A deletion record.
    Deletion {
        /// Its entity type.
        entity_type: String,
        /// Its entity id, as the key gave it.
        entity_id: String,
    },
    /// The stage's pending revision of a Live item (B441).
    Revision(Uuid),
}

impl DiscardTarget {
    /// Read an entity key: `item:{uuid}`, `revision:{item uuid}`,
    /// `url_alias:{uuid}` or `url_alias:{path}`, `menu_link:{uuid}`, or
    /// `deletion:{entity_type}:{entity_id}`.
    pub fn parse(key: &str) -> Result<Self, StageRequestError> {
        let bad = || {
            StageRequestError::Refused(format!(
                "'{key}' is not an entry key: use item:<id>, revision:<item id>, \
                 url_alias:<id or path>, menu_link:<id> or deletion:<type>:<id>"
            ))
        };
        let (kind, rest) = key.split_once(':').ok_or_else(bad)?;
        let uuid = || Uuid::parse_str(rest).map_err(|_| bad());
        match kind {
            ITEM => Ok(Self::Item(uuid()?)),
            REVISION => Ok(Self::Revision(uuid()?)),
            MENU_LINK => Ok(Self::MenuLink(uuid()?)),
            URL_ALIAS => Ok(match Uuid::parse_str(rest) {
                Ok(id) => Self::AliasId(id),
                Err(_) if rest.starts_with('/') => Self::AliasPath(rest.to_string()),
                Err(_) => return Err(bad()),
            }),
            "deletion" => {
                let (entity_type, entity_id) = rest.split_once(':').ok_or_else(bad)?;
                if entity_type.is_empty() || entity_id.is_empty() {
                    return Err(bad());
                }
                Ok(Self::Deletion {
                    entity_type: entity_type.to_string(),
                    entity_id: entity_id.to_string(),
                })
            }
            _ => Err(bad()),
        }
    }
}

/// The key of a deletion record: its id in canonical form when the kind is
/// one the publish applies by UUID.
pub fn deletion_key(entity_type: &str, entity_id: &str) -> String {
    format!(
        "deletion:{entity_type}:{}",
        canonical_entity_id(entity_type, entity_id)
    )
}

/// A deletion record's id as the review shows it: a UUID hyphenated and
/// lower case for the kinds the publish reads as UUIDs, else as recorded.
pub fn canonical_entity_id(entity_type: &str, entity_id: &str) -> String {
    match entity_type {
        ITEM | URL_ALIAS | MENU_LINK => Uuid::parse_str(entity_id)
            .map(|id| id.to_string())
            .unwrap_or_else(|_| entity_id.to_string()),
        _ => entity_id.to_string(),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Display details
// ─────────────────────────────────────────────────────────────────────────────

/// An item's current revision and who made it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemDetail {
    /// Its title.
    pub title: String,
    /// Its current revision.
    pub revision: Option<Uuid>,
    /// Who made that revision; nobody when the item has none.
    pub author: Option<String>,
    /// When that revision was made.
    pub revised_at: Option<i64>,
}

/// A deletion record's who and when.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletionDetail {
    /// When recorded.
    pub deleted_at: Option<i64>,
    /// Who recorded it.
    pub deleted_by: Option<String>,
}

/// What a review shows that the plan does not need.
#[derive(Debug, Clone, Default)]
pub struct ReviewDetails {
    /// The stage's label.
    pub stage_label: String,
    /// The stage's machine name.
    pub stage_machine_name: String,
    /// Every item the snapshot names.
    pub items: HashMap<Uuid, ItemDetail>,
    /// Deletion records, by [`deletion_key`].
    pub deletions: HashMap<String, DeletionDetail>,
    /// Menu links (staged, Live and deleted): title and menu.
    pub menu_links: HashMap<Uuid, (String, String)>,
    /// What each staged menu link takes to Live beyond what the snapshot
    /// holds of it.
    pub staged_links: BTreeMap<Uuid, StagedLinkFields>,
    /// Aliases the stage deletes by record: their path.
    pub alias_paths: HashMap<Uuid, String>,
    /// What each staged alias's path points at on Live now, by the staged
    /// alias's id: the Live alias of the same path, language and site.
    pub live_alias_sources: HashMap<Uuid, String>,
    /// Other stages' labels.
    pub stage_labels: HashMap<Uuid, String>,
    /// Who made each pending revision and when, by revision id (B441): the
    /// stage's latest edit of the item, so the review names one edit's
    /// author and time together.
    pub revision_authors: HashMap<Uuid, (Option<String>, i64)>,
}

/// A staged menu link's own fields that the snapshot does not hold: they
/// reach Live as they are when it moves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StagedLinkFields {
    /// Its title.
    pub title: String,
    /// Its menu.
    pub menu: String,
    /// Its weight.
    pub weight: i32,
    /// Whether it is hidden.
    pub hidden: bool,
}

/// The part of the details the fingerprint covers beside the snapshot and
/// the plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Covered {
    /// The current revision of every item the snapshot names.
    pub revisions: BTreeMap<Uuid, Option<Uuid>>,
    /// Every staged menu link's own fields.
    pub menu_links: BTreeMap<Uuid, StagedLinkFields>,
}

impl ReviewDetails {
    /// What the fingerprint covers of the details.
    pub fn covered(&self) -> Covered {
        Covered {
            revisions: self.items.iter().map(|(id, d)| (*id, d.revision)).collect(),
            menu_links: self.staged_links.clone(),
        }
    }
}

/// Every item id the snapshot names.
fn snapshot_item_ids(snapshot: &PublishSnapshot) -> Vec<Uuid> {
    let mut ids: BTreeSet<Uuid> = snapshot.items.iter().map(|i| i.id).collect();
    ids.extend(snapshot.live.items.iter().map(|i| i.id));
    ids.extend(snapshot.deletions.iter().filter_map(|d| match d {
        Deletion::Item { id, .. } => Some(*id),
        _ => None,
    }));
    ids.extend(snapshot.revisions.iter().map(|r| r.item));
    ids.into_iter().collect()
}

/// Load the review's display details for `snapshot` of stage `stage_id`,
/// in the caller's transaction, without locks.
pub async fn load_details(
    tx: &mut Transaction<'_, Postgres>,
    stage_id: Uuid,
    snapshot: &PublishSnapshot,
) -> Result<ReviewDetails> {
    let mut details = ReviewDetails::default();

    let row = sqlx::query(
        "SELECT t.label, c.machine_name FROM category_tag t \
         JOIN stage_config c ON c.tag_id = t.id WHERE t.id = $1",
    )
    .bind(stage_id)
    .fetch_optional(&mut **tx)
    .await
    .context("failed to load the stage")?;
    if let Some(row) = row {
        details.stage_label = row.get("label");
        details.stage_machine_name = row.get("machine_name");
    }

    let ids = snapshot_item_ids(snapshot);
    let rows = sqlx::query(
        "SELECT i.id, i.title, i.current_revision_id, r.created AS revised_at, u.name \
         FROM item i \
         LEFT JOIN item_revision r ON r.id = i.current_revision_id \
         LEFT JOIN users u ON u.id = r.author_id \
         WHERE i.id = ANY($1) ORDER BY i.id",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the items' revisions")?;
    for r in &rows {
        details.items.insert(
            r.get("id"),
            ItemDetail {
                title: r.get("title"),
                revision: r.get("current_revision_id"),
                author: r.get("name"),
                revised_at: r.get("revised_at"),
            },
        );
    }

    let rows = sqlx::query(
        "SELECT d.entity_type, d.entity_id, d.deleted_at, u.name FROM stage_deletion d \
         LEFT JOIN users u ON u.id = d.deleted_by WHERE d.stage_id = $1 \
         ORDER BY d.entity_type, d.entity_id",
    )
    .bind(stage_id)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the deletion records")?;
    for r in &rows {
        let entity_type: String = r.get("entity_type");
        let entity_id: String = r.get("entity_id");
        details.deletions.insert(
            deletion_key(&entity_type, &entity_id),
            DeletionDetail {
                deleted_at: r.get("deleted_at"),
                deleted_by: r.get("name"),
            },
        );
    }

    let mut links: Vec<Uuid> = snapshot.menu_links.iter().map(|l| l.id).collect();
    links.extend(snapshot.live.menu_links.iter().map(|l| l.id));
    let mut aliases = Vec::new();
    for d in &snapshot.deletions {
        match d {
            Deletion::MenuLink { id, .. } => links.push(*id),
            Deletion::UrlAlias { id, .. } => aliases.push(*id),
            _ => {}
        }
    }
    let staged: BTreeSet<Uuid> = snapshot.menu_links.iter().map(|l| l.id).collect();
    let rows = sqlx::query(
        "SELECT id, title, menu_name, weight, hidden FROM menu_link WHERE id = ANY($1)",
    )
    .bind(&links)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the menu links")?;
    for r in &rows {
        let id: Uuid = r.get("id");
        let (title, menu): (String, String) = (r.get("title"), r.get("menu_name"));
        if staged.contains(&id) {
            details.staged_links.insert(
                id,
                StagedLinkFields {
                    title: title.clone(),
                    menu: menu.clone(),
                    weight: r.get("weight"),
                    hidden: r.get("hidden"),
                },
            );
        }
        details.menu_links.insert(id, (title, menu));
    }
    let rows = sqlx::query("SELECT id, alias FROM url_alias WHERE id = ANY($1)")
        .bind(&aliases)
        .fetch_all(&mut **tx)
        .await
        .context("failed to load the deleted aliases")?;
    for r in &rows {
        details.alias_paths.insert(r.get("id"), r.get("alias"));
    }

    // The Live alias each staged alias replaces: the same path, language and
    // site on Live. The snapshot holds only the Live aliases deletions take.
    let staged_aliases: Vec<Uuid> = snapshot.aliases.iter().map(|a| a.id).collect();
    let rows = sqlx::query(
        "SELECT s.id, l.source FROM url_alias s \
         JOIN url_alias l ON l.alias = s.alias AND l.language = s.language \
         AND l.tenant_id = s.tenant_id AND l.stage_id = $2 AND l.id <> s.id \
         WHERE s.id = ANY($1) ORDER BY s.id, l.id",
    )
    .bind(&staged_aliases)
    .bind(LIVE_STAGE_ID)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the Live aliases the staged ones replace")?;
    for r in &rows {
        details
            .live_alias_sources
            .entry(r.get("id"))
            .or_insert_with(|| r.get("source"));
    }

    let others: Vec<Uuid> = snapshot
        .other_stages
        .iter()
        .map(|o| o.stage_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let rows = sqlx::query("SELECT id, label FROM category_tag WHERE id = ANY($1)")
        .bind(&others)
        .fetch_all(&mut **tx)
        .await
        .context("failed to load the other stages")?;
    for r in &rows {
        details.stage_labels.insert(r.get("id"), r.get("label"));
    }

    let revisions: Vec<Uuid> = snapshot.revisions.iter().map(|r| r.revision).collect();
    let rows = sqlx::query(
        "SELECT r.id, u.name, r.created FROM item_revision r \
         LEFT JOIN users u ON u.id = r.author_id WHERE r.id = ANY($1)",
    )
    .bind(&revisions)
    .fetch_all(&mut **tx)
    .await
    .context("failed to load the pending revisions' authors")?;
    for r in &rows {
        details
            .revision_authors
            .insert(r.get("id"), (r.get("name"), r.get("created")));
    }
    Ok(details)
}

// ─────────────────────────────────────────────────────────────────────────────
// Canonical form and fingerprint
// ─────────────────────────────────────────────────────────────────────────────

/// `snapshot` with every collection in one order, so the same rows give the
/// same snapshot (and plan, and fingerprint) whichever way they were read.
pub fn canonical_snapshot(snapshot: &PublishSnapshot) -> PublishSnapshot {
    fn by_json<T: Serialize>(v: &mut [T]) {
        v.sort_by_cached_key(|x| serde_json::to_string(x).unwrap_or_default());
    }
    let mut s = snapshot.clone();
    by_json(&mut s.config);
    by_json(&mut s.categories);
    s.items.sort_by_key(|i| i.id);
    s.aliases.sort_by_key(|a| a.id);
    s.menu_links.sort_by_key(|l| l.id);
    s.parents.sort_by_key(|l| l.id);
    by_json(&mut s.deletions);
    s.live.items.sort_by_key(|i| i.id);
    s.live.aliases.sort_by_key(|a| a.id);
    s.live.menu_links.sort_by_key(|l| l.id);
    by_json(&mut s.live.config);
    by_json(&mut s.other_stages);
    s.revisions.sort_by_key(|r| r.item);
    s.live.current.sort_by_key(|c| c.item);
    s.translations.sort_by_key(|t| t.id);
    s
}

/// JSON with every object's keys sorted, recursively.
fn canonical_json(value: &serde_json::Value) -> String {
    fn sorted(value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let ordered: BTreeMap<&String, serde_json::Value> =
                    map.iter().map(|(k, v)| (k, sorted(v))).collect();
                serde_json::to_value(ordered).unwrap_or(serde_json::Value::Null)
            }
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(sorted).collect())
            }
            other => other.clone(),
        }
    }
    sorted(value).to_string()
}

/// The fingerprint of a canonical snapshot, its plan, the current revision
/// of every item it names and every staged menu link's own fields: SHA-256
/// of their canonical JSON, hex.
pub fn fingerprint(snapshot: &PublishSnapshot, plan: &PublishPlan, covered: &Covered) -> String {
    let value = serde_json::json!({
        "snapshot": snapshot,
        "plan": plan,
        "revisions": covered.revisions,
        "menu_links": covered.menu_links,
    });
    let digest = Sha256::digest(canonical_json(&value).as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// Building the review
// ─────────────────────────────────────────────────────────────────────────────

/// A date as a sentence says it: "1 December", with the year when it is not
/// this year's.
pub(super) fn spoken_date(ts: i64, now: i64) -> String {
    use chrono::Datelike;
    let Some(at) = chrono::DateTime::from_timestamp(ts, 0) else {
        return "an unknown date".to_string();
    };
    let this_year = chrono::DateTime::from_timestamp(now, 0).map(|n| n.year());
    if this_year == Some(at.year()) {
        at.format("%-d %B").to_string()
    } else {
        at.format("%-d %B %Y").to_string()
    }
}

/// The steps, as a set for lookups.
/// A snapshot's rows by what a review and a publish look them up by, built
/// once so neither scans a collection per entry.
struct Lookup<'a> {
    staged: HashMap<Uuid, &'a StagedItem>,
    /// Pending revisions by item (B441).
    revisions: HashMap<Uuid, &'a PendingRevision>,
    /// Items the stage records a deletion of.
    deleted: BTreeSet<Uuid>,
    live: HashMap<Uuid, &'a LiveItem>,
    live_aliases_by_item: HashMap<Uuid, Vec<&'a LiveAlias>>,
    live_links_by_path: HashMap<&'a str, Vec<&'a LiveMenuLink>>,
    /// The titles of the Live links above the staged ones.
    live_parents: HashMap<Uuid, &'a str>,
    /// Translations by the item they are of, in the order of their language.
    translations: HashMap<Uuid, Vec<&'a HostedTranslation>>,
    /// Deleted items in conflict for their translations alone.
    only_translated: BTreeSet<Uuid>,
}

impl<'a> Lookup<'a> {
    fn of(snapshot: &'a PublishSnapshot) -> Self {
        let mut lookup = Self {
            staged: snapshot.items.iter().map(|i| (i.id, i)).collect(),
            revisions: snapshot.revisions.iter().map(|r| (r.item, r)).collect(),
            deleted: snapshot
                .deletions
                .iter()
                .filter_map(|d| match d {
                    Deletion::Item { id, .. } => Some(*id),
                    _ => None,
                })
                .collect(),
            live: snapshot.live.items.iter().map(|l| (l.id, l)).collect(),
            live_aliases_by_item: HashMap::new(),
            live_links_by_path: HashMap::new(),
            live_parents: snapshot
                .parents
                .iter()
                .filter(|l| l.live)
                .map(|l| (l.id, l.title.as_str()))
                .collect(),
            translations: HashMap::new(),
            only_translated: super::plan::only_translated_since(snapshot),
        };
        for t in &snapshot.translations {
            lookup.translations.entry(t.original).or_default().push(t);
        }
        for of_one in lookup.translations.values_mut() {
            of_one.sort_by(|a, b| a.language.cmp(&b.language));
        }
        for a in &snapshot.live.aliases {
            if let Some(item) = item_of_path(&a.source) {
                lookup.live_aliases_by_item.entry(item).or_default().push(a);
            }
        }
        for l in &snapshot.live.menu_links {
            lookup
                .live_links_by_path
                .entry(l.path.as_str())
                .or_default()
                .push(l);
        }
        lookup
    }

    /// The translations of item `id`.
    fn translations_of(&self, id: Uuid) -> Vec<ReviewTranslation> {
        self.translations
            .get(&id)
            .into_iter()
            .flatten()
            .map(|t| ReviewTranslation {
                id: t.id,
                language: t.language.clone(),
                title: t.title.clone(),
                revision_id: t.revision,
            })
            .collect()
    }
}

struct Steps<'a> {
    set: BTreeSet<&'a PublishStep>,
}

impl<'a> Steps<'a> {
    fn of(plan: &'a PublishPlan) -> Self {
        Self {
            set: plan.steps().iter().collect(),
        }
    }

    fn has(&self, step: &PublishStep) -> bool {
        self.set.contains(step)
    }
}

/// Build the review of `snapshot` (canonical) planned as `plan` under
/// `resolution`. `sees_stages` says whether the viewer may be told other
/// stages' names. Pure.
#[allow(clippy::too_many_arguments)]
pub fn build_review(
    stage_id: Uuid,
    snapshot: &PublishSnapshot,
    plan: &PublishPlan,
    resolution: &ConflictResolution,
    details: &ReviewDetails,
    sees_stages: bool,
    now: i64,
) -> StageReview {
    let steps = Steps::of(plan);
    let lookup = Lookup::of(snapshot);
    let cancelled = matches!(plan, PublishPlan::Cancelled { .. });
    let item_detail = |id: Uuid| details.items.get(&id).cloned().unwrap_or_default();
    let outcome = |publishes: bool, removed: bool| {
        if publishes {
            EntryOutcome::Publishes
        } else if removed {
            EntryOutcome::Removed
        } else {
            EntryOutcome::HeldBack
        }
    };

    // Items.
    let mut items: Vec<ReviewItem> = Vec::new();
    for s in &snapshot.items {
        let own = item_detail(s.id);
        items.push(ReviewItem {
            key: format!("{ITEM}:{}", s.id),
            id: s.id,
            change: ItemChange::New,
            title: s.title.clone(),
            staged_by: own.author,
            staged_at: Some(s.staged_at),
            live_item_id: None,
            live_revision_id: None,
            revision_id: own.revision,
            translations: lookup.translations_of(s.id),
            outcome: outcome(steps.has(&PublishStep::MoveItem { id: s.id }), false),
        });
    }
    // Pending revisions of Live items (B441): each a change to the Live item
    // it replaces the current revision of.
    for r in &snapshot.revisions {
        let live = lookup.live.get(&r.item);
        items.push(ReviewItem {
            key: format!("{REVISION}:{}", r.item),
            id: r.item,
            change: ItemChange::Changed,
            title: r.title.clone(),
            // Who made the revision the stage holds now, and when: one
            // edit's author and time, never the first edit's time beside
            // the latest one's author.
            staged_by: details
                .revision_authors
                .get(&r.revision)
                .and_then(|(name, _)| name.clone()),
            staged_at: Some(
                details
                    .revision_authors
                    .get(&r.revision)
                    .map_or(r.staged_at, |(_, at)| *at),
            ),
            live_item_id: live.map(|l| l.id),
            live_revision_id: item_detail(r.item).revision,
            revision_id: Some(r.revision),
            translations: Vec::new(),
            outcome: outcome(
                steps.has(&PublishStep::PublishRevision {
                    item: r.item,
                    revision: r.revision,
                }),
                false,
            ),
        });
    }
    let mut deletions: Vec<ReviewDeletion> = Vec::new();
    for d in &snapshot.deletions {
        let (entity_type, entity_id, label, applied) = match d {
            Deletion::Item { id, .. } => {
                let title = lookup
                    .live
                    .get(id)
                    .map(|l| l.title.clone())
                    .unwrap_or_else(|| item_detail(*id).title);
                (
                    ITEM.to_string(),
                    id.to_string(),
                    title,
                    steps.has(&PublishStep::DeleteItem { id: *id }),
                )
            }
            Deletion::UrlAlias { id, .. } => (
                URL_ALIAS.to_string(),
                id.to_string(),
                details
                    .alias_paths
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| id.to_string()),
                steps.has(&PublishStep::DeleteAlias { id: *id }),
            ),
            Deletion::MenuLink { id, .. } => (
                MENU_LINK.to_string(),
                id.to_string(),
                details
                    .menu_links
                    .get(id)
                    .map(|(t, _)| t.clone())
                    .unwrap_or_else(|| id.to_string()),
                steps.has(&PublishStep::DeleteMenuLink { id: *id }),
            ),
            Deletion::Other {
                entity_type,
                entity_id,
            } => (
                entity_type.clone(),
                entity_id.clone(),
                format!("{entity_type} {entity_id}"),
                steps.has(&PublishStep::DiscardDeletion {
                    entity_type: entity_type.clone(),
                    entity_id: entity_id.clone(),
                }),
            ),
        };
        let key = deletion_key(&entity_type, &entity_id);
        let detail = details.deletions.get(&key).cloned().unwrap_or_default();
        let (takes_with_aliases, takes_with_menu_links) = match d {
            Deletion::Item { id, .. } => takes_with(&lookup, &steps, *id, details),
            _ => (Vec::new(), Vec::new()),
        };
        if let Deletion::Item { id, deleted_at, .. } = d {
            items.push(ReviewItem {
                key: key.clone(),
                id: *id,
                change: ItemChange::Deleted,
                title: label.clone(),
                staged_by: detail.deleted_by.clone(),
                staged_at: Some(*deleted_at),
                live_item_id: lookup.live.contains_key(id).then_some(*id),
                live_revision_id: item_detail(*id).revision,
                revision_id: None,
                translations: Vec::new(),
                outcome: outcome(applied, false),
            });
        }
        deletions.push(ReviewDeletion {
            key,
            entity_type,
            entity_id,
            label,
            deleted_at: detail.deleted_at,
            deleted_by: detail.deleted_by,
            takes_with_aliases,
            takes_with_menu_links,
            takes_with_translations: match d {
                Deletion::Item { id, .. } if applied => lookup.translations_of(*id),
                _ => Vec::new(),
            },
            outcome: outcome(applied, false),
        });
    }

    // Aliases and menu links.
    let aliases: Vec<ReviewAlias> = snapshot
        .aliases
        .iter()
        .map(|a| ReviewAlias {
            key: format!("{URL_ALIAS}:{}", a.id),
            id: a.id,
            alias: a.alias.clone(),
            language: a.language.clone(),
            source: a.source.clone(),
            live_source: details.live_alias_sources.get(&a.id).cloned(),
            outcome: outcome(
                steps.has(&PublishStep::MoveAlias { id: a.id }),
                steps.has(&PublishStep::DeleteAlias { id: a.id }),
            ),
        })
        .collect();
    let menu_links: Vec<ReviewMenuLink> = snapshot
        .menu_links
        .iter()
        .map(|l| {
            let (title, menu) = details.menu_links.get(&l.id).cloned().unwrap_or_default();
            ReviewMenuLink {
                key: format!("{MENU_LINK}:{}", l.id),
                id: l.id,
                title,
                menu,
                path: l.path.clone(),
                outcome: outcome(
                    steps.has(&PublishStep::MoveMenuLink { id: l.id }),
                    steps.has(&PublishStep::DeleteMenuLink { id: l.id }),
                ),
            }
        })
        .collect();

    // Conflicts.
    let conflicts: Vec<ReviewConflict> = plan
        .conflicts()
        .iter()
        .map(|c| describe_conflict(c, &lookup, resolution, details, sees_stages, now))
        .collect();

    // Held back.
    let skipped: BTreeSet<String> = conflicts
        .iter()
        .filter(|c| c.choice == Some(Resolution::Skip))
        .map(|c| c.entity_key.clone())
        .collect();
    let missing: BTreeMap<String, String> = plan
        .conflicts()
        .iter()
        .filter_map(|c| match &c.conflict_type {
            ConflictType::MissingTarget { target } => {
                Some((format!("{}:{}", c.entity_type, c.entity_id), target.clone()))
            }
            _ => None,
        })
        .collect();
    // The rows a deletion of the stage leaves, as the item they lead to stays.
    let kept: BTreeSet<Uuid> = snapshot
        .deletions
        .iter()
        .filter_map(|d| match d {
            Deletion::Item { id, .. } if !steps.has(&PublishStep::DeleteItem { id: *id }) => {
                Some(*id)
            }
            _ => None,
        })
        .collect();
    let kept: BTreeMap<String, Uuid> = super::plan::rows_of_kept_items(snapshot, &kept)
        .into_iter()
        .map(|((entity, id), item)| (format!("{entity}:{id}"), item))
        .collect();
    let needed: Needed = plan
        .conflicts()
        .iter()
        .filter_map(|c| match &c.conflict_type {
            ConflictType::NeededBySkipped { rows } => Some((
                format!("{}:{}", c.entity_type, c.entity_id),
                (rows.first()?.clone(), needed_labels(rows, &lookup, details)),
            )),
            _ => None,
        })
        .collect();
    let held_back = held_back(
        &items,
        &aliases,
        &menu_links,
        &deletions,
        cancelled,
        &skipped,
        &missing,
        &needed,
        &kept,
        &|target| target_label(target, &lookup, details),
    );

    let mut review = StageReview {
        stage_id,
        stage_label: details.stage_label.clone(),
        stage_machine_name: details.stage_machine_name.clone(),
        resolution: resolution.clone(),
        counts: ReviewCounts {
            items_new: items.iter().filter(|i| i.change == ItemChange::New).count(),
            items_changed: items
                .iter()
                .filter(|i| i.change == ItemChange::Changed)
                .count(),
            items_deleted: items
                .iter()
                .filter(|i| i.change == ItemChange::Deleted)
                .count(),
            aliases: aliases.len(),
            menu_links: menu_links.len(),
            deletions: deletions.len(),
            conflicts: conflicts.len(),
            held_back: held_back.len(),
            steps: plan.steps().len(),
        },
        items,
        aliases,
        menu_links,
        deletions,
        conflicts,
        held_back,
        fingerprint: fingerprint(snapshot, plan, &details.covered()),
    };
    review.items.sort_by(|a, b| a.key.cmp(&b.key));
    review
        .aliases
        .sort_by(|a, b| (&a.alias, &a.language, a.id).cmp(&(&b.alias, &b.language, b.id)));
    review.menu_links.sort_by_key(|l| l.id);
    review.deletions.sort_by(|a, b| a.key.cmp(&b.key));
    review
        .conflicts
        .sort_by(|a, b| (&a.entity_key, a.code).cmp(&(&b.entity_key, b.code)));
    review.held_back.sort_by(|a, b| a.key.cmp(&b.key));
    review
}

/// The Live aliases and menu links deleting item `id` removes, from the
/// plan's dependent delete steps.
fn takes_with(
    lookup: &Lookup<'_>,
    steps: &Steps,
    id: Uuid,
    details: &ReviewDetails,
) -> (Vec<LiveDependent>, Vec<LiveDependent>) {
    let aliases: Vec<LiveDependent> = lookup
        .live_aliases_by_item
        .get(&id)
        .into_iter()
        .flatten()
        .filter(|a| steps.has(&PublishStep::DeleteAlias { id: a.id }))
        .map(|a| LiveDependent {
            id: a.id,
            path: a.alias.clone(),
            detail: a.source.clone(),
        })
        .collect();
    let mut paths: BTreeSet<String> = item_paths(id).into_iter().collect();
    paths.extend(aliases.iter().map(|a| a.path.clone()));
    let mut found: Vec<&LiveMenuLink> = paths
        .iter()
        .filter_map(|p| lookup.live_links_by_path.get(p.as_str()))
        .flatten()
        .copied()
        .filter(|l| steps.has(&PublishStep::DeleteMenuLink { id: l.id }))
        .collect();
    found.sort_by_key(|l| l.id);
    let links = found
        .into_iter()
        .map(|l| LiveDependent {
            id: l.id,
            path: l.path.clone(),
            detail: details
                .menu_links
                .get(&l.id)
                .map(|(t, _)| t.clone())
                .unwrap_or_default(),
        })
        .collect();
    (aliases, links)
}

/// One conflict in words, for `viewer`.
fn describe_conflict(
    c: &ConflictInfo,
    lookup: &Lookup<'_>,
    resolution: &ConflictResolution,
    details: &ReviewDetails,
    sees_stages: bool,
    now: i64,
) -> ReviewConflict {
    let entity_key = format!("{}:{}", c.entity_type, c.entity_id);
    let item_id = (c.entity_type == ITEM)
        .then(|| Uuid::parse_str(&c.entity_id).ok())
        .flatten();
    let staged_item = item_id.and_then(|id| lookup.staged.get(&id).copied());
    // A pending revision of a Live item the stage does not also delete.
    let revised = item_id
        .filter(|id| staged_item.is_none() && !lookup.deleted.contains(id))
        .and_then(|id| lookup.revisions.get(&id).copied());
    let label = c
        .label
        .clone()
        .unwrap_or_else(|| match c.entity_type.as_str() {
            MENU_LINK => Uuid::parse_str(&c.entity_id)
                .ok()
                .and_then(|id| details.menu_links.get(&id))
                .map(|(t, _)| format!("Menu link: {t}"))
                .unwrap_or_else(|| format!("Menu link {}", c.entity_id)),
            URL_ALIAS => format!("URL alias: {}", c.entity_id),
            _ => entity_key.clone(),
        });
    let quoted = format!("\u{201c}{label}\u{201d}");
    let mut conflict = ReviewConflict {
        code: ConflictCode::CrossStage,
        entity_key: entity_key.clone(),
        entity_type: c.entity_type.clone(),
        entity_id: c.entity_id.clone(),
        label: label.clone(),
        other_stage: None,
        live_changed_at: None,
        live_changed_by: None,
        staged_at: None,
        target: None,
        choice: resolution.resolution_for(&c.entity_type, &c.entity_id),
        skip_keeps: String::new(),
        overwrite_loses: String::new(),
    };
    match &c.conflict_type {
        ConflictType::CrossStage { other_stages } => {
            let other = if sees_stages {
                let names: Vec<String> = other_stages
                    .iter()
                    .map(|s| {
                        details
                            .stage_labels
                            .get(s)
                            .cloned()
                            .unwrap_or_else(|| s.to_string())
                    })
                    .collect();
                names.join(", ")
            } else {
                ANOTHER_STAGE.to_string()
            };
            conflict.code = ConflictCode::CrossStage;
            (conflict.skip_keeps, conflict.overwrite_loses) = match c.entity_type.as_str() {
                ITEM if revised.is_some() => (
                    format!(
                        "Skip leaves {quoted} on Live as it is and keeps this stage's revision of it on this stage."
                    ),
                    format!(
                        "Overwrite makes this stage's revision current; {other} also changes it, and if it publishes later, its revision replaces this one."
                    ),
                ),
                ITEM if staged_item.is_some() => (
                    format!("Skip keeps {quoted} on this stage."),
                    format!(
                        "Overwrite publishes {quoted}; {other} also changes it, and if it publishes later, its change replaces this one."
                    ),
                ),
                ITEM => (
                    format!("Skip keeps {quoted} on Live and the deletion on this stage."),
                    format!("Overwrite deletes {quoted}, though {other} also changes it."),
                ),
                URL_ALIAS => (
                    format!(
                        "Skip keeps the staged alias {} on this stage and Live's alias as it is.",
                        c.entity_id
                    ),
                    format!(
                        "Overwrite publishes this alias; {other} also has {}, and if it publishes later, its alias replaces this one.",
                        c.entity_id
                    ),
                ),
                _ => (
                    format!("Skip keeps the Live {quoted} as it is."),
                    format!("Overwrite publishes this stage's {quoted}; {other} also changes it."),
                ),
            };
            conflict.other_stage = Some(other);
        }
        ConflictType::LiveModified {
            staged_at,
            live_changed,
        } => {
            conflict.code = ConflictCode::LiveModified;
            conflict.staged_at = Some(*staged_at);
            conflict.live_changed_at = Some(*live_changed);
            // The Live item that changed: the revised or deleted item itself.
            conflict.live_changed_by = item_id
                .and_then(|id| details.items.get(&id))
                .and_then(|d| d.author.clone());
            let when = spoken_date(*live_changed, now);
            let mut edit = match &conflict.live_changed_by {
                Some(who) => format!("the Live edit {who} made on {when}"),
                None => format!("the Live edit made on {when}"),
            };
            // A deletion in conflict for the item's translations loses them,
            // beside the item's own edit when there is one. When and by whom
            // the item was edited says nothing of a translation.
            let translated: Vec<&HostedTranslation> = item_id
                .and_then(|id| lookup.translations.get(&id))
                .into_iter()
                .flatten()
                .copied()
                .filter(|t| t.since_deletion)
                .collect();
            if let Some(last) = translated.iter().map(|t| t.changed).max() {
                let alone = item_id.is_some_and(|id| lookup.only_translated.contains(&id));
                if alone {
                    conflict.live_changed_at = Some(last);
                    conflict.live_changed_by = None;
                }
                let named: Vec<String> = translated
                    .iter()
                    .map(|t| format!("\u{201c}{}\u{201d} ({})", t.title, t.language))
                    .collect();
                let words = format!(
                    "{} {}, last changed on {}",
                    if named.len() == 1 {
                        "the translation"
                    } else {
                        "the translations"
                    },
                    named.join(", "),
                    spoken_date(last, now)
                );
                edit = if alone {
                    words
                } else {
                    format!("{edit} and {words}")
                };
            }
            (conflict.skip_keeps, conflict.overwrite_loses) = match c.entity_type.as_str() {
                ITEM if revised.is_some() => (
                    format!(
                        "Skip keeps the Live version of {quoted} and leaves this stage's revision on this stage."
                    ),
                    format!("Overwrite replaces {edit}."),
                ),
                ITEM => (
                    format!("Skip keeps {quoted} on Live and the deletion on this stage."),
                    format!("Overwrite deletes {quoted}, losing {edit}."),
                ),
                _ => (
                    format!("Skip keeps the Live {quoted}."),
                    format!("Overwrite replaces the Live change made on {when}."),
                ),
            };
        }
        ConflictType::MissingTarget { target } => {
            let target = &target_label(target, lookup, details);
            conflict.code = ConflictCode::MissingTarget;
            conflict.target = Some(target.clone());
            conflict.skip_keeps = format!(
                "It stays on this stage either way: {target} will not be on Live after this publish."
            );
            conflict.overwrite_loses =
                format!("Overwrite cannot publish it either: {target} is not there.");
        }
        ConflictType::NeededBySkipped { rows } => {
            let labels = needed_labels(rows, lookup, details);
            conflict.code = ConflictCode::NeededBySkipped;
            conflict.skip_keeps =
                format!("Skip keeps {quoted} on Live and the deletion on this stage.");
            conflict.overwrite_loses = format!(
                "Overwrite deletes it only when Overwrite is chosen for {labels} too; until then it stays on Live."
            );
            conflict.target = Some(labels);
        }
    }
    conflict
}

/// What a missing target is called: a path as it is, and a parent link
/// (`menu_link:{id}`) by its title when it is on the stage or on Live.
fn target_label(target: &str, lookup: &Lookup<'_>, details: &ReviewDetails) -> String {
    let Some(id) = target
        .strip_prefix(MENU_LINK)
        .and_then(|rest| Uuid::parse_str(rest.strip_prefix(':')?).ok())
    else {
        return target.to_string();
    };
    let title = details
        .menu_links
        .get(&id)
        .map(|(title, _)| title.as_str())
        .or_else(|| lookup.live_parents.get(&id).copied());
    match title {
        Some(title) => format!("the parent link \u{201c}{title}\u{201d}"),
        None => "its parent link".to_string(),
    }
}

/// The skipped Live rows `rows` (`entity_type:entity_id`) by label, as a
/// sentence names them.
fn needed_labels(rows: &[String], lookup: &Lookup<'_>, details: &ReviewDetails) -> String {
    let labels: Vec<String> = rows
        .iter()
        .map(|key| {
            let (entity, id) = key.split_once(':').unwrap_or(("", key));
            let id = Uuid::parse_str(id).ok();
            let alias = || {
                let of = |a: &&&LiveAlias| Some(a.id) == id;
                lookup.live_aliases_by_item.values().flatten().find(of)
            };
            match entity {
                URL_ALIAS => alias().map(|a| format!("the URL alias {}", a.alias)),
                _ => id
                    .and_then(|id| details.menu_links.get(&id))
                    .map(|(t, _)| format!("the menu link \u{201c}{t}\u{201d}")),
            }
            .unwrap_or_else(|| key.clone())
        })
        .collect();
    labels.join(" and ")
}

/// The item deletions skipped Live rows hold, by the item's conflict key: the
/// conflict key of the first row, and the rows by label.
type Needed = BTreeMap<String, (String, String)>;

/// Every entry that will not publish, and why. `missing` is what each held
/// reference points at, `kept` the item each Live row stays with, and `named`
/// what a missing target is called.
#[allow(clippy::too_many_arguments)] // One list per group of the review.
fn held_back(
    items: &[ReviewItem],
    aliases: &[ReviewAlias],
    menu_links: &[ReviewMenuLink],
    deletions: &[ReviewDeletion],
    cancelled: bool,
    skipped: &BTreeSet<String>,
    missing: &BTreeMap<String, String>,
    needed: &Needed,
    kept: &BTreeMap<String, Uuid>,
    named: &dyn Fn(&str) -> String,
) -> Vec<HeldBack> {
    let cancelled_detail = "The resolution is Cancel and there are conflicts: nothing publishes.";
    let mut held = Vec::new();
    for i in items.iter().filter(|i| i.outcome == EntryOutcome::HeldBack) {
        let own_key = format!("{ITEM}:{}", i.id);
        let (reason, detail) = if cancelled {
            (HeldReason::Cancelled, cancelled_detail.to_string())
        } else if let Some((_, rows)) = needed.get(&own_key) {
            (
                HeldReason::NeededBySkipped,
                format!(
                    "\u{201c}{}\u{201d} is not deleted: Skip keeps {rows} on Live, leading to it.",
                    i.title
                ),
            )
        } else if skipped.contains(&own_key) {
            (
                HeldReason::Skipped,
                match i.change {
                    ItemChange::Deleted => format!(
                        "The deletion of \u{201c}{}\u{201d} is skipped: it stays on Live.",
                        i.title
                    ),
                    _ => format!(
                        "\u{201c}{}\u{201d} is skipped: it stays on this stage.",
                        i.title
                    ),
                },
            )
        } else {
            (
                HeldReason::DependsOnSkipped,
                format!("\u{201c}{}\u{201d} does not publish.", i.title),
            )
        };
        let waits_on = match reason {
            HeldReason::NeededBySkipped => needed.get(&own_key).map(|(row, _)| row.clone()),
            HeldReason::Skipped => Some(own_key.clone()),
            _ => None,
        };
        held.push(HeldBack {
            waits_on,
            key: i.key.clone(),
            kind: if i.change == ItemChange::Deleted {
                "deletion".to_string()
            } else {
                ITEM.to_string()
            },
            label: i.title.clone(),
            reason,
            detail,
        });
    }
    for a in aliases
        .iter()
        .filter(|a| a.outcome == EntryOutcome::HeldBack)
    {
        let own_key = format!("{URL_ALIAS}:{}", a.alias);
        let (reason, detail) = if cancelled {
            (HeldReason::Cancelled, cancelled_detail.to_string())
        } else if skipped.contains(&own_key) && !missing.contains_key(&own_key) {
            (
                HeldReason::Skipped,
                format!("The alias {} is skipped: it stays on this stage.", a.alias),
            )
        } else if missing.contains_key(&own_key) {
            (
                HeldReason::MissingTarget,
                format!(
                    "{} points at {}, which will not be on Live.",
                    a.alias, a.source
                ),
            )
        } else {
            (
                HeldReason::DependsOnSkipped,
                format!(
                    "{} points at {}, which is skipped, so it stays on this stage.",
                    a.alias, a.source
                ),
            )
        };
        let waits_on = match reason {
            HeldReason::Skipped => Some(own_key.clone()),
            HeldReason::MissingTarget => Some(a.source.clone()),
            HeldReason::DependsOnSkipped => {
                item_of_path(&a.source).map(|id| format!("{ITEM}:{id}"))
            }
            HeldReason::Cancelled | HeldReason::NeededBySkipped => None,
        };
        held.push(HeldBack {
            waits_on,
            key: a.key.clone(),
            kind: URL_ALIAS.to_string(),
            label: a.alias.clone(),
            reason,
            detail,
        });
    }
    for l in menu_links
        .iter()
        .filter(|l| l.outcome == EntryOutcome::HeldBack)
    {
        let own_key = l.key.clone();
        let label = if l.title.is_empty() {
            l.path.clone()
        } else {
            l.title.clone()
        };
        let (reason, detail) = if cancelled {
            (HeldReason::Cancelled, cancelled_detail.to_string())
        } else if let Some(target) = missing.get(&own_key) {
            let verb = if *target == l.path {
                "links to"
            } else {
                "hangs under"
            };
            (
                HeldReason::MissingTarget,
                format!(
                    "The menu link \u{201c}{label}\u{201d} {verb} {}, which will not be on Live.",
                    named(target)
                ),
            )
        } else if skipped.contains(&own_key) {
            (
                HeldReason::Skipped,
                format!(
                    "The menu link \u{201c}{label}\u{201d} is skipped: it stays on this stage."
                ),
            )
        } else {
            (
                HeldReason::DependsOnSkipped,
                format!(
                    "The menu link \u{201c}{label}\u{201d} depends on something skipped (its item, alias or parent link), so it stays on this stage."
                ),
            )
        };
        let waits_on = match reason {
            HeldReason::Skipped => Some(own_key.clone()),
            HeldReason::MissingTarget => missing.get(&own_key).cloned(),
            HeldReason::DependsOnSkipped => item_of_path(&l.path).map(|id| format!("{ITEM}:{id}")),
            HeldReason::Cancelled | HeldReason::NeededBySkipped => None,
        };
        held.push(HeldBack {
            waits_on,
            key: own_key,
            kind: MENU_LINK.to_string(),
            label,
            reason,
            detail,
        });
    }
    // Deletions of items are listed with the items; the rest here.
    for d in deletions
        .iter()
        .filter(|d| d.outcome == EntryOutcome::HeldBack && d.entity_type != ITEM)
    {
        let own_key = format!("{}:{}", d.entity_type, d.entity_id);
        let (reason, detail) = if cancelled {
            (HeldReason::Cancelled, cancelled_detail.to_string())
        } else if let Some(item) = kept.get(&own_key).filter(|_| !skipped.contains(&own_key)) {
            let title = items
                .iter()
                .find(|i| i.id == *item)
                .map_or_else(|| item.to_string(), |i| i.title.clone());
            (
                HeldReason::DependsOnSkipped,
                format!(
                    "{} is not deleted: it leads to \u{201c}{title}\u{201d}, which stays on Live.",
                    d.label
                ),
            )
        } else {
            (
                HeldReason::Skipped,
                format!("The deletion of {} is not applied.", d.label),
            )
        };
        let waits_on = match reason {
            HeldReason::DependsOnSkipped => kept.get(&own_key).map(|item| format!("{ITEM}:{item}")),
            HeldReason::Skipped => Some(own_key),
            _ => None,
        };
        held.push(HeldBack {
            waits_on,
            key: d.key.clone(),
            kind: "deletion".to_string(),
            label: d.label.clone(),
            reason,
            detail,
        });
    }
    held
}

/// What a publish of `plan` records per item: each moved or deleted item,
/// with Live's revision of it before and after. Read before the steps run.
pub fn published_items(
    snapshot: &PublishSnapshot,
    plan: &PublishPlan,
    details: &ReviewDetails,
) -> Vec<PublishedItem> {
    let current_revision = |id: Uuid| details.items.get(&id).and_then(|d| d.revision);
    let lookup = Lookup::of(snapshot);
    let mut out = Vec::new();
    for step in plan.steps() {
        match step {
            PublishStep::MoveItem { id } => {
                let Some(s) = lookup.staged.get(id) else {
                    continue;
                };
                out.push(PublishedItem {
                    item_id: *id,
                    title: s.title.clone(),
                    change: ItemChange::New,
                    live_revision_before: None,
                    live_revision_after: current_revision(*id),
                });
            }
            PublishStep::PublishRevision { item, revision } => {
                let Some(r) = lookup.revisions.get(item) else {
                    continue;
                };
                out.push(PublishedItem {
                    item_id: *item,
                    title: r.title.clone(),
                    change: ItemChange::Changed,
                    live_revision_before: current_revision(*item),
                    live_revision_after: Some(*revision),
                });
            }
            PublishStep::DeleteItem { id } => {
                let title = details
                    .items
                    .get(id)
                    .map(|d| d.title.clone())
                    .unwrap_or_default();
                out.push(PublishedItem {
                    item_id: *id,
                    title,
                    change: ItemChange::Deleted,
                    live_revision_before: current_revision(*id),
                    live_revision_after: None,
                });
            }
            _ => {}
        }
    }
    out
}

/// A review as plain text for a terminal: the changes grouped by kind, each
/// conflict with its two sentences, what is held back, and the fingerprint.
pub fn render_text(review: &StageReview) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let outcome = |o: EntryOutcome| match o {
        EntryOutcome::Publishes => "",
        EntryOutcome::Removed => " (removed with its item)",
        EntryOutcome::HeldBack => " (held back)",
    };
    let when = |ts: Option<i64>| {
        ts.and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default()
    };
    let c = &review.counts;
    let _ = writeln!(
        out,
        "Stage {} ({})\n{} new, {} changed, {} deleted items; {} aliases; {} menu links; {} conflicts; {} held back; {} writes.",
        review.stage_label,
        review.stage_machine_name,
        c.items_new,
        c.items_changed,
        c.items_deleted,
        c.aliases,
        c.menu_links,
        c.conflicts,
        c.held_back,
        c.steps
    );
    if !review.items.is_empty() {
        let _ = writeln!(out, "\nItems:");
        for i in &review.items {
            let change = match i.change {
                ItemChange::New => "New",
                ItemChange::Changed => "Changed",
                ItemChange::Deleted => "Deleted",
            };
            let _ = writeln!(
                out,
                "  {change:<8} \u{201c}{}\u{201d}  {}  by {} at {}{}",
                i.title,
                i.key,
                i.staged_by.as_deref().unwrap_or("unknown"),
                when(i.staged_at),
                outcome(i.outcome)
            );
            for t in &i.translations {
                let _ = writeln!(out, "    with its translation {}", t.named());
            }
        }
    }
    if !review.aliases.is_empty() {
        let _ = writeln!(out, "\nURL aliases:");
        for a in &review.aliases {
            let _ = writeln!(
                out,
                "  {} ({}) -> {}  {}{}",
                a.alias,
                a.language,
                a.source,
                a.key,
                outcome(a.outcome)
            );
        }
    }
    if !review.menu_links.is_empty() {
        let _ = writeln!(out, "\nMenu links:");
        for l in &review.menu_links {
            let _ = writeln!(
                out,
                "  \u{201c}{}\u{201d} in {} -> {}  {}{}",
                l.title,
                l.menu,
                l.path,
                l.key,
                outcome(l.outcome)
            );
        }
    }
    if !review.deletions.is_empty() {
        let _ = writeln!(out, "\nDeletions:");
        for d in &review.deletions {
            let _ = writeln!(
                out,
                "  {} {}  {}  by {} at {}{}",
                d.entity_type,
                d.label,
                d.key,
                d.deleted_by.as_deref().unwrap_or("unknown"),
                when(d.deleted_at),
                outcome(d.outcome)
            );
            for t in &d.takes_with_translations {
                let _ = writeln!(out, "    also removes the translation {}", t.named());
            }
            for a in &d.takes_with_aliases {
                let _ = writeln!(
                    out,
                    "    also removes Live alias {} -> {}",
                    a.path, a.detail
                );
            }
            for l in &d.takes_with_menu_links {
                let _ = writeln!(
                    out,
                    "    also removes Live menu link \u{201c}{}\u{201d} -> {}",
                    l.detail, l.path
                );
            }
        }
    }
    if !review.conflicts.is_empty() {
        let _ = writeln!(out, "\nConflicts:");
        for c in &review.conflicts {
            let code = match c.code {
                ConflictCode::CrossStage => "cross_stage",
                ConflictCode::LiveModified => "live_modified",
                ConflictCode::MissingTarget => "missing_target",
                ConflictCode::NeededBySkipped => "needed_by_skipped",
            };
            let choice = match c.choice {
                Some(Resolution::Skip) => "skip",
                Some(Resolution::Overwrite) => "overwrite",
                None => "cancel",
            };
            let _ = writeln!(
                out,
                "  [{code}] {}  {}  (chosen: {choice})",
                c.label, c.entity_key
            );
            if let Some(other) = &c.other_stage {
                let _ = writeln!(out, "    also changed in {other}");
            }
            let _ = writeln!(out, "    {}", c.skip_keeps);
            let _ = writeln!(out, "    {}", c.overwrite_loses);
        }
    }
    if !review.held_back.is_empty() {
        let _ = writeln!(out, "\nHeld back:");
        for h in &review.held_back {
            let _ = writeln!(out, "  {}  {}", h.key, h.detail);
        }
    }
    let _ = writeln!(out, "\nFingerprint: {}", review.fingerprint);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::stage::plan::{LiveCurrent, LiveItem, LiveState, PendingRevision, plan_publish};

    /// A stage revision of Live item 1, whose Live current revision moved
    /// on after the stage first edited it: live modified.
    fn snapshot() -> PublishSnapshot {
        let live = Uuid::from_u128(1);
        PublishSnapshot {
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
        }
    }

    #[test]
    fn an_unnamed_conflict_is_skipped_and_a_named_one_overwritten() {
        let s = snapshot();
        let skip = plan_publish(&s, &resolution_from(&[], false));
        assert!(skip.steps().is_empty(), "{skip:?}");
        let key = format!("item:{}", Uuid::from_u128(1));
        let overwrite = plan_publish(&s, &resolution_from(&[key], false));
        assert_eq!(overwrite.steps().len(), 1);
        assert!(matches!(
            plan_publish(&s, &resolution_from(&[], true)),
            PublishPlan::Cancelled { .. }
        ));
    }

    /// B400f: an item kept for a skipped alias says so, naming the alias,
    /// wherever the review speaks of it, and is not called skipped.
    #[test]
    fn a_deletion_held_for_a_skipped_row_names_that_row() {
        let (x, a) = (Uuid::from_u128(1), Uuid::from_u128(1500));
        let snapshot = PublishSnapshot {
            stage_id: Uuid::from_u128(99),
            deletions: vec![
                Deletion::Item {
                    id: x,
                    deleted_at: 20,
                    base: None,
                },
                Deletion::UrlAlias {
                    id: a,
                    base: Some("v0".into()),
                },
            ],
            live: LiveState {
                items: vec![LiveItem {
                    id: x,
                    group: x,
                    changed: 5,
                    title: "Page".into(),
                }],
                aliases: vec![LiveAlias {
                    id: a,
                    alias: "/moved".into(),
                    source: format!("/item/{x}"),
                    tenant: None,
                }],
                rows: vec![crate::stage::plan::LiveRow {
                    entity_type: URL_ALIAS.into(),
                    id: a,
                    version: "v1".into(),
                    label: "/moved".into(),
                    changed: 6,
                    tenant: None,
                    item: None,
                }],
                ..LiveState::default()
            },
            ..PublishSnapshot::default()
        };
        let resolution = resolution_from(&[format!("{ITEM}:{x}")], false);
        let plan = plan_publish(&snapshot, &resolution);
        let review = build_review(
            snapshot.stage_id,
            &snapshot,
            &plan,
            &resolution,
            &ReviewDetails::default(),
            true,
            100,
        );
        let conflict = review
            .conflicts
            .iter()
            .find(|c| c.entity_type == ITEM)
            .unwrap();
        assert_eq!(conflict.code, ConflictCode::NeededBySkipped);
        assert_eq!(
            conflict.skip_keeps,
            "Skip keeps \u{201c}Page\u{201d} on Live and the deletion on this stage."
        );
        assert_eq!(
            conflict.overwrite_loses,
            "Overwrite deletes it only when Overwrite is chosen for the URL alias /moved too; until \
             then it stays on Live."
        );
        let held = review
            .held_back
            .iter()
            .find(|h| h.reason == HeldReason::NeededBySkipped)
            .unwrap();
        assert_eq!(
            held.detail,
            "\u{201c}Page\u{201d} is not deleted: Skip keeps the URL alias /moved on Live, \
             leading to it."
        );
        assert_eq!(held.waits_on, Some(format!("{URL_ALIAS}:{a}")));
        assert!(render_text(&review).contains("[needed_by_skipped]"));

        // The item was edited on Live too: one decision says what Overwrite
        // loses and what it still waits for, as one sentence.
        let mut edited = snapshot.clone();
        edited.live.items[0].changed = 25;
        let review = build_review(
            edited.stage_id,
            &edited,
            &plan_publish(&edited, &resolution),
            &resolution,
            &ReviewDetails::default(),
            true,
            100,
        );
        let decision = review
            .decisions(&review.groups())
            .into_iter()
            .find(|d| d.conflict_key == format!("{ITEM}:{x}"))
            .unwrap();
        let loses = &decision.overwrite_loses;
        assert!(
            loses.contains("; deletes it only when") && !loses.contains(".;"),
            "{loses}"
        );
    }

    #[test]
    fn the_fingerprint_ignores_read_order_and_follows_the_plan() {
        let mut s = snapshot();
        s.live.items.push(LiveItem {
            id: Uuid::from_u128(0),
            group: Uuid::from_u128(0),
            changed: 1,
            title: "Other".into(),
        });
        let mut reversed = s.clone();
        reversed.live.items.reverse();
        let r = resolution_from(&[], false);
        let a = canonical_snapshot(&s);
        let b = canonical_snapshot(&reversed);
        let none = Covered::default();
        assert_eq!(
            fingerprint(&a, &plan_publish(&a, &r), &none),
            fingerprint(&b, &plan_publish(&b, &r), &none)
        );
        let o = resolution_from(&[format!("item:{}", Uuid::from_u128(1))], false);
        assert_ne!(
            fingerprint(&a, &plan_publish(&a, &r), &none),
            fingerprint(&a, &plan_publish(&a, &o), &none)
        );
    }

    #[test]
    fn the_fingerprint_covers_each_staged_menu_links_own_fields() {
        let s = canonical_snapshot(&snapshot());
        let plan = plan_publish(&s, &resolution_from(&[], false));
        let link = Uuid::from_u128(5);
        let mut covered = Covered::default();
        covered.menu_links.insert(
            link,
            StagedLinkFields {
                title: "About".into(),
                menu: "main".into(),
                weight: 0,
                hidden: false,
            },
        );
        let before = fingerprint(&s, &plan, &covered);
        for change in [
            |f: &mut StagedLinkFields| f.title = "About us".into(),
            |f: &mut StagedLinkFields| f.menu = "footer".into(),
            |f: &mut StagedLinkFields| f.weight = 3,
            |f: &mut StagedLinkFields| f.hidden = true,
        ] {
            let mut edited = covered.clone();
            change(edited.menu_links.get_mut(&link).unwrap());
            assert_ne!(fingerprint(&s, &plan, &edited), before);
        }
    }

    #[test]
    fn a_hidden_stage_is_another_stage_and_sentences_name_the_editor() {
        let mut s = snapshot();
        let other = Uuid::from_u128(77);
        s.other_stages.push(crate::stage::plan::OtherStageTouch {
            stage_id: other,
            touch: crate::stage::plan::OtherTouch::ItemGroup {
                group: Uuid::from_u128(1),
            },
        });
        let mut details = ReviewDetails::default();
        details.stage_labels.insert(other, "Secret launch".into());
        details.items.insert(
            Uuid::from_u128(1),
            ItemDetail {
                title: "Page".into(),
                revision: Some(Uuid::from_u128(5)),
                author: Some("Anna".into()),
                revised_at: Some(200),
            },
        );
        let r = resolution_from(&[], false);
        let plan = plan_publish(&s, &r);
        let hidden = build_review(Uuid::from_u128(99), &s, &plan, &r, &details, false, 200);
        let json = serde_json::to_string(&hidden).unwrap();
        assert!(!json.contains("Secret launch"), "{json}");
        assert!(json.contains(ANOTHER_STAGE));
        let shown = build_review(Uuid::from_u128(99), &s, &plan, &r, &details, true, 200);
        assert!(
            serde_json::to_string(&shown)
                .unwrap()
                .contains("Secret launch")
        );
        let live_modified = shown
            .conflicts
            .iter()
            .find(|c| c.code == ConflictCode::LiveModified)
            .unwrap();
        assert_eq!(
            live_modified.overwrite_loses,
            "Overwrite replaces the Live edit Anna made on 1 January."
        );
        assert_eq!(shown.items[0].live_revision_id, Some(Uuid::from_u128(5)));
        assert_eq!(shown.held_back.len(), 1);
    }

    #[test]
    fn discard_keys_parse() {
        let id = Uuid::from_u128(3);
        assert_eq!(
            DiscardTarget::parse(&format!("item:{id}")),
            Ok(DiscardTarget::Item(id))
        );
        assert_eq!(
            DiscardTarget::parse("url_alias:/about"),
            Ok(DiscardTarget::AliasPath("/about".into()))
        );
        assert_eq!(
            DiscardTarget::parse(&format!("deletion:item:{id}")),
            Ok(DiscardTarget::Deletion {
                entity_type: "item".into(),
                entity_id: id.to_string()
            })
        );
        assert!(DiscardTarget::parse("item:nope").is_err());
        assert!(DiscardTarget::parse("nothing").is_err());
        assert_eq!(
            deletion_key("item", &id.simple().to_string().to_uppercase()),
            format!("deletion:item:{id}")
        );
    }
}
