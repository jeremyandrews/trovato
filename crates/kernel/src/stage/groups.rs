//! A stage review as groups of entries: what every screen reads (B430).
//!
//! [`StageReview`] lists what a publish changes one kind at a time (items,
//! aliases, menu links, deletions), because the engine plans them one kind at
//! a time. A screen should not care: it shows groups of entries, each entry
//! addressed by its key, with a change in words, who staged it and when, what
//! the publish does with it, and how to compare it with Live.
//!
//! Each kind of entry is one [`GroupKind`], registered in order: today
//! Items, URL aliases, Menu links and Deletions. [`StageReview::groups`] asks
//! each for its entries. A new kind (menu links as items, say) is one more
//! registration and its tests; no route or template names a kind.
//! [`register_group_kind`] is the seam a test registers a kind through.
//!
//! [`StageReview::decisions`] and [`StageReview::held`] present the conflicts
//! and what is held back the same way, by key.
//!
//! Each kind also supplies the pair an undo of a publish needs (B432):
//! [`GroupKind::snapshot_before`], what Live held of an entry before a
//! publish wrote it, and [`GroupKind::restore`], how the undo's generated
//! stage puts it back. A later kind adds its own pair; the publish record
//! does not change.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::StageService;
use super::plan::{ITEM, MENU_LINK, URL_ALIAS};
use super::review::{
    ConflictCode, DiscardPreview, EntryOutcome, ItemChange, REVISION, StageReview,
};
use super::{ConflictResolution, Resolution};
use crate::models::stage::LIVE_STAGE_ID;
use crate::tap::UserContext;

// ─────────────────────────────────────────────────────────────────────────────
// Groups and entries
// ─────────────────────────────────────────────────────────────────────────────

/// One group of entries a review shows under one heading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewGroup {
    /// The kind's stable name (`items`, `url_aliases`, ...).
    pub kind: String,
    /// The heading, in English; a screen translates it.
    pub heading: String,
    /// Its entries, in the kind's order.
    pub entries: Vec<ReviewEntry>,
}

/// One entry of a group: one change a publish makes, or holds back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEntry {
    /// What `discard`, compare and every screen address it by.
    pub key: String,
    /// The HTML id of the entry on a page, from its key ([`anchor`]).
    pub anchor: String,
    /// What it is: a title, an alias path, a menu link title.
    pub label: String,
    /// New, changed or deleted.
    pub change: ItemChange,
    /// Who staged it, when known.
    pub staged_by: Option<String>,
    /// When it was staged (Unix seconds), when known.
    pub staged_at: Option<i64>,
    /// What the publish does with it.
    pub outcome: EntryOutcome,
    /// How to compare it with Live, when it can be.
    pub compare: Option<CompareSpec>,
    /// Where it is seen on Live, when it is there.
    pub live_url: Option<String>,
    /// Where its staged version is seen, when a kind has such a page: an
    /// item's page read in the stage ([`stage_item_url`]). Aliases and menu
    /// links have none.
    pub stage_url: Option<String>,
    /// What else goes from Live with it (a deletion's aliases and menu
    /// links), each in words.
    pub takes_with: Vec<String>,
    /// The key an Overwrite of its conflict names (`type:id`), when a
    /// conflict could name it.
    pub conflict_key: Option<String>,
}

impl ReviewEntry {
    /// An entry that publishes, with nothing to compare or link.
    pub fn new(key: impl Into<String>, label: impl Into<String>, change: ItemChange) -> Self {
        let key = key.into();
        Self {
            anchor: anchor("entry", &key),
            key,
            label: label.into(),
            change,
            staged_by: None,
            staged_at: None,
            outcome: EntryOutcome::Publishes,
            compare: None,
            live_url: None,
            stage_url: None,
            takes_with: Vec::new(),
            conflict_key: None,
        }
    }
}

/// How an entry compares with Live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompareSpec {
    /// Two revisions of one item: Live's current one and the staged one.
    /// `live` is `None` for an item not on Live yet, `staged` for one the
    /// stage deletes.
    Revisions {
        /// The item.
        item_id: Uuid,
        /// Live's current revision.
        live: Option<Uuid>,
        /// The staged revision.
        staged: Option<Uuid>,
    },
    /// Values the review already holds, as named fields: an alias or menu
    /// link row before and after.
    Values {
        /// What is compared.
        title: String,
        /// On Live, `None` when not there.
        live: Option<serde_json::Value>,
        /// On the stage, `None` when the stage removes it.
        staged: Option<serde_json::Value>,
    },
}

/// Item `id`'s page as Live shows it, whatever stage the session reads.
pub fn live_item_url(id: Uuid) -> String {
    format!("/item/{id}?stage={LIVE_STAGE_ID}")
}

/// Item `id`'s page as stage `stage_id` shows it, whatever stage the
/// session reads.
pub fn stage_item_url(id: Uuid, stage_id: Uuid) -> String {
    format!("/item/{id}?stage={stage_id}")
}

/// A page anchor for `key`: `prefix-` and the key with every character
/// that is not a letter or digit made a hyphen.
pub fn anchor(prefix: &str, key: &str) -> String {
    let body: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("{prefix}-{body}")
}

// ─────────────────────────────────────────────────────────────────────────────
// Kinds and their registry
// ─────────────────────────────────────────────────────────────────────────────

/// One kind of entry a stage holds: its group, and how one of its entries is
/// discarded.
#[async_trait::async_trait]
pub trait GroupKind: Send + Sync {
    /// The kind's stable name.
    fn kind(&self) -> &str;

    /// The group's heading, in English.
    fn heading(&self) -> &str;

    /// What one entry of the kind is called, for a conflict's legend.
    fn noun(&self) -> &str {
        self.heading()
    }

    /// The kind's entries in `review`, in order. None, for a review that
    /// has none of the kind.
    fn entries(&self, review: &StageReview) -> Vec<ReviewEntry>;

    /// Whether `key` names an entry of this kind.
    fn claims(&self, key: &str) -> bool;

    /// What else goes from the stage with the entry `key` of `review`, each
    /// in words. Nothing on Live, ever.
    async fn discard_preview(
        &self,
        service: &StageService,
        review: &StageReview,
        key: &str,
    ) -> Result<Vec<String>> {
        let preview = service.discard_preview(review.stage_id, key).await?;
        Ok(describe_discard(review, key, &preview))
    }

    /// Remove the entry `key` from stage `stage_id`, as `user`.
    async fn discard(
        &self,
        service: &StageService,
        stage_id: Uuid,
        user: &UserContext,
        key: &str,
    ) -> Result<()> {
        service.discard(stage_id, user, key).await.map(|_| ())
    }

    /// What Live holds of `entry` of `review` before a publish writes it,
    /// read on `conn` in the publish's transaction before its first write,
    /// for the record an undo is built from (B432). `None`, the default,
    /// keeps nothing: a publish of such an entry cannot be undone.
    async fn snapshot_before(
        &self,
        _conn: &mut sqlx::PgConnection,
        _review: &StageReview,
        _entry: &ReviewEntry,
    ) -> Result<Option<serde_json::Value>> {
        Ok(None)
    }

    /// Put into the undo stage `target` what makes its publish return Live
    /// to what `entry` kept (B432): a pending revision, a deletion record,
    /// or a row with its original id. Never a write to Live: only the
    /// publish of that stage writes Live. The default refuses.
    async fn restore(
        &self,
        _conn: &mut sqlx::PgConnection,
        _target: &super::undo::RestoreTarget,
        entry: &super::undo::UndoEntry,
    ) -> Result<()> {
        Err(super::undo::refused(format!(
            "Entries of the kind \u{201c}{}\u{201d} cannot be undone.",
            entry.kind
        )))
    }
}

/// The kinds, in the order their groups are shown.
static KINDS: LazyLock<RwLock<Vec<Arc<dyn GroupKind>>>> = LazyLock::new(|| {
    RwLock::new(vec![
        Arc::new(Items) as Arc<dyn GroupKind>,
        Arc::new(Aliases),
        Arc::new(MenuLinks),
        Arc::new(Deletions),
    ])
});

/// Register `kind` after every kind registered so far: its group is shown
/// last. The seam a new kind (or a test's) is added through.
pub fn register_group_kind(kind: Arc<dyn GroupKind>) {
    KINDS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(kind);
}

/// Every registered kind, in order.
pub fn group_kinds() -> Vec<Arc<dyn GroupKind>> {
    KINDS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// How many kinds are the kernel's own: the first registered, so a kind
/// registered later never claims a key one of them claims.
const KERNEL_KINDS: usize = 4;

/// The kind that claims `key`, if any: the first registered that does.
pub fn kind_of(key: &str) -> Option<Arc<dyn GroupKind>> {
    group_kinds().into_iter().find(|k| k.claims(key))
}

/// Who answers for the entry `key`: the one rule the discard screen, the
/// `stage_discard` tool and its description all follow.
pub enum Owner {
    /// One of the kernel's kinds, or no kind at all: the service's own
    /// discard reads the key (and refuses one it does not know).
    Kernel,
    /// A kind registered beyond the kernel's.
    Registered(Arc<dyn GroupKind>),
}

/// Who answers for `key`, by [`kind_of`]'s rule: the first kind registered
/// that claims it.
pub fn owner_of(key: &str) -> Owner {
    match group_kinds()
        .into_iter()
        .enumerate()
        .find(|(_, k)| k.claims(key))
    {
        Some((at, kind)) if at >= KERNEL_KINDS => Owner::Registered(kind),
        _ => Owner::Kernel,
    }
}

/// The other entries a discard of `key` takes from the stage, in words,
/// from the ids `preview` names and the labels `review` gives them.
pub fn describe_discard(review: &StageReview, key: &str, preview: &DiscardPreview) -> Vec<String> {
    let mut out = Vec::new();
    let items: HashMap<&str, &str> = review
        .items
        .iter()
        .map(|i| (i.key.as_str(), i.title.as_str()))
        .collect();
    let aliases: HashMap<Uuid, &str> = review
        .aliases
        .iter()
        .map(|a| (a.id, a.alias.as_str()))
        .collect();
    let links: HashMap<Uuid, &str> = review
        .menu_links
        .iter()
        .map(|l| (l.id, l.title.as_str()))
        .collect();
    for id in &preview.items {
        let own = format!("{ITEM}:{id}");
        if own == key {
            continue;
        }
        let title = items
            .get(own.as_str())
            .map_or_else(|| id.to_string(), |t| (*t).to_string());
        out.push(format!("The staged item \u{201c}{title}\u{201d}"));
    }
    if !preview.translations.is_empty() {
        let translations: HashMap<Uuid, String> = review
            .items
            .iter()
            .flat_map(|i| &i.translations)
            .map(|t| (t.id, t.named()))
            .collect();
        for id in &preview.translations {
            let named = translations
                .get(id)
                .map_or_else(|| id.to_string(), Clone::clone);
            out.push(format!("The translation {named}"));
        }
    }
    for id in &preview.aliases {
        if format!("{URL_ALIAS}:{id}") == key {
            continue;
        }
        let path = aliases
            .get(id)
            .map_or_else(|| id.to_string(), |a| (*a).to_string());
        out.push(format!("The staged URL alias {path}"));
    }
    for id in &preview.menu_links {
        if format!("{MENU_LINK}:{id}") == key {
            continue;
        }
        let title = links
            .get(id)
            .map_or_else(|| id.to_string(), |t| (*t).to_string());
        out.push(format!("The staged menu link \u{201c}{title}\u{201d}"));
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// The kernel's kinds
// ─────────────────────────────────────────────────────────────────────────────

/// Staged items and pending revisions of Live items.
struct Items;

#[async_trait::async_trait]
impl GroupKind for Items {
    fn kind(&self) -> &str {
        "items"
    }
    fn heading(&self) -> &str {
        "Items"
    }
    fn noun(&self) -> &str {
        "Item"
    }
    fn claims(&self, key: &str) -> bool {
        key.starts_with(&format!("{ITEM}:")) || key.starts_with(&format!("{REVISION}:"))
    }
    fn entries(&self, review: &StageReview) -> Vec<ReviewEntry> {
        review
            .items
            .iter()
            .filter(|i| i.change != ItemChange::Deleted)
            .map(|i| {
                let on_live = i.change == ItemChange::Changed;
                ReviewEntry {
                    staged_by: i.staged_by.clone(),
                    staged_at: i.staged_at,
                    outcome: i.outcome,
                    compare: Some(CompareSpec::Revisions {
                        item_id: i.id,
                        live: if on_live { i.live_revision_id } else { None },
                        staged: i.revision_id,
                    }),
                    live_url: on_live.then(|| live_item_url(i.id)),
                    stage_url: Some(stage_item_url(i.id, review.stage_id)),
                    conflict_key: Some(format!("{ITEM}:{}", i.id)),
                    ..ReviewEntry::new(i.key.clone(), i.title.clone(), i.change)
                }
            })
            .collect()
    }
    async fn snapshot_before(
        &self,
        _conn: &mut sqlx::PgConnection,
        review: &StageReview,
        entry: &ReviewEntry,
    ) -> Result<Option<serde_json::Value>> {
        Ok(super::undo::items_before(review, entry))
    }
    async fn restore(
        &self,
        conn: &mut sqlx::PgConnection,
        target: &super::undo::RestoreTarget,
        entry: &super::undo::UndoEntry,
    ) -> Result<()> {
        super::undo::restore_item(conn, target, entry).await
    }
}

/// Staged URL aliases.
struct Aliases;

#[async_trait::async_trait]
impl GroupKind for Aliases {
    fn kind(&self) -> &str {
        "url_aliases"
    }
    fn heading(&self) -> &str {
        "URL aliases"
    }
    fn noun(&self) -> &str {
        "URL alias"
    }
    fn claims(&self, key: &str) -> bool {
        key.starts_with(&format!("{URL_ALIAS}:"))
    }
    fn entries(&self, review: &StageReview) -> Vec<ReviewEntry> {
        let row = |source: &str, language: &str, path: &str| serde_json::json!({ "path": path, "points_at": source, "language": language });
        review
            .aliases
            .iter()
            .map(|a| ReviewEntry {
                outcome: a.outcome,
                compare: Some(CompareSpec::Values {
                    title: a.alias.clone(),
                    live: a
                        .live_source
                        .as_deref()
                        .map(|s| row(s, &a.language, &a.alias)),
                    staged: Some(row(&a.source, &a.language, &a.alias)),
                }),
                live_url: a.live_source.as_ref().map(|_| a.alias.clone()),
                conflict_key: Some(format!("{URL_ALIAS}:{}", a.alias)),
                ..ReviewEntry::new(
                    a.key.clone(),
                    a.alias.clone(),
                    if a.live_source.is_some() {
                        ItemChange::Changed
                    } else {
                        ItemChange::New
                    },
                )
            })
            .collect()
    }
    async fn snapshot_before(
        &self,
        conn: &mut sqlx::PgConnection,
        review: &StageReview,
        entry: &ReviewEntry,
    ) -> Result<Option<serde_json::Value>> {
        super::undo::alias_before(conn, review, entry).await
    }
    async fn restore(
        &self,
        conn: &mut sqlx::PgConnection,
        target: &super::undo::RestoreTarget,
        entry: &super::undo::UndoEntry,
    ) -> Result<()> {
        super::undo::restore_new_row(conn, target, entry, URL_ALIAS).await
    }
}

/// Staged menu links.
struct MenuLinks;

#[async_trait::async_trait]
impl GroupKind for MenuLinks {
    fn kind(&self) -> &str {
        "menu_links"
    }
    fn heading(&self) -> &str {
        "Menu links"
    }
    fn noun(&self) -> &str {
        "Menu link"
    }
    fn claims(&self, key: &str) -> bool {
        key.starts_with(&format!("{MENU_LINK}:"))
    }
    fn entries(&self, review: &StageReview) -> Vec<ReviewEntry> {
        review
            .menu_links
            .iter()
            .map(|l| {
                let label = if l.title.is_empty() {
                    l.path.clone()
                } else {
                    l.title.clone()
                };
                ReviewEntry {
                    outcome: l.outcome,
                    compare: Some(CompareSpec::Values {
                        title: label.clone(),
                        live: None,
                        staged: Some(serde_json::json!({
                            "title": l.title,
                            "menu": l.menu,
                            "path": l.path,
                        })),
                    }),
                    conflict_key: Some(l.key.clone()),
                    ..ReviewEntry::new(l.key.clone(), label, ItemChange::New)
                }
            })
            .collect()
    }
    async fn snapshot_before(
        &self,
        conn: &mut sqlx::PgConnection,
        review: &StageReview,
        entry: &ReviewEntry,
    ) -> Result<Option<serde_json::Value>> {
        super::undo::menu_link_before(conn, review, entry).await
    }
    async fn restore(
        &self,
        conn: &mut sqlx::PgConnection,
        target: &super::undo::RestoreTarget,
        entry: &super::undo::UndoEntry,
    ) -> Result<()> {
        super::undo::restore_new_row(conn, target, entry, MENU_LINK).await
    }
}

/// The stage's deletion records.
struct Deletions;

#[async_trait::async_trait]
impl GroupKind for Deletions {
    fn kind(&self) -> &str {
        "deletions"
    }
    fn heading(&self) -> &str {
        "Deletions"
    }
    fn noun(&self) -> &str {
        "Deletion"
    }
    fn claims(&self, key: &str) -> bool {
        key.starts_with("deletion:")
    }
    fn entries(&self, review: &StageReview) -> Vec<ReviewEntry> {
        let items: HashMap<&str, &super::review::ReviewItem> =
            review.items.iter().map(|i| (i.key.as_str(), i)).collect();
        review
            .deletions
            .iter()
            .map(|d| {
                let item = (d.entity_type == ITEM)
                    .then(|| items.get(d.key.as_str()).copied())
                    .flatten();
                let mut takes_with: Vec<String> = d
                    .takes_with_translations
                    .iter()
                    .map(|t| format!("The translation {}", t.named()))
                    .collect();
                takes_with.extend(
                    d.takes_with_aliases
                        .iter()
                        .map(|a| format!("The Live URL alias {}", a.path)),
                );
                takes_with.extend(d.takes_with_menu_links.iter().map(|l| {
                    format!(
                        "The Live menu link \u{201c}{}\u{201d} to {}",
                        l.detail, l.path
                    )
                }));
                ReviewEntry {
                    staged_by: d.deleted_by.clone(),
                    staged_at: d.deleted_at,
                    outcome: d.outcome,
                    compare: item.map(|i| CompareSpec::Revisions {
                        item_id: i.id,
                        live: i.live_revision_id,
                        staged: None,
                    }),
                    live_url: item
                        .filter(|i| i.live_item_id.is_some())
                        .map(|i| live_item_url(i.id)),
                    takes_with,
                    conflict_key: Some(format!("{}:{}", d.entity_type, d.entity_id)),
                    ..ReviewEntry::new(d.key.clone(), d.label.clone(), ItemChange::Deleted)
                }
            })
            .collect()
    }
    async fn snapshot_before(
        &self,
        conn: &mut sqlx::PgConnection,
        review: &StageReview,
        entry: &ReviewEntry,
    ) -> Result<Option<serde_json::Value>> {
        super::undo::deletion_before(conn, review, entry).await
    }
    async fn restore(
        &self,
        conn: &mut sqlx::PgConnection,
        target: &super::undo::RestoreTarget,
        entry: &super::undo::UndoEntry,
    ) -> Result<()> {
        super::undo::restore_deletion(conn, target, entry).await
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The presentation of a review
// ─────────────────────────────────────────────────────────────────────────────

/// One conflict to decide, as a screen asks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    /// The key an Overwrite names (`type:id`).
    pub conflict_key: String,
    /// The HTML id of the decision on a page.
    pub anchor: String,
    /// What it is.
    pub label: String,
    /// What kind of entry, from its group.
    pub noun: String,
    /// The conflict in one sentence.
    pub sentence: String,
    /// What Skip keeps.
    pub skip_keeps: String,
    /// What Overwrite loses, after "Overwrite:".
    pub overwrite_loses: String,
    /// Whether Overwrite is chosen.
    pub overwrite: bool,
    /// The entry it is about, when one of the groups holds it.
    pub entry: Option<ReviewEntry>,
}

/// One entry that will not publish, as a screen shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldEntry {
    /// The entry.
    pub entry: ReviewEntry,
    /// Why, in one sentence.
    pub reason: String,
    /// What it waits on, as `(label, href)`: a decision on the same page,
    /// another entry, or a path.
    pub waits_on: Option<(String, String)>,
}

/// The counts a screen says in sentences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// Entries that reach Live (or, for a deletion, apply to it).
    pub publishes: usize,
    /// Conflicts.
    pub conflicts: usize,
    /// Conflicts chosen as Overwrite.
    pub overwritten: usize,
    /// Conflicts skipped.
    pub skipped: usize,
    /// Entries held back.
    pub held_back: usize,
}

impl StageReview {
    /// The review's entries in groups, one per registered kind that has any,
    /// in the kinds' order.
    pub fn groups(&self) -> Vec<ReviewGroup> {
        group_kinds()
            .iter()
            .filter_map(|kind| {
                let entries = kind.entries(self);
                (!entries.is_empty()).then(|| ReviewGroup {
                    kind: kind.kind().to_string(),
                    heading: kind.heading().to_string(),
                    entries,
                })
            })
            .collect()
    }

    /// The conflicts as decisions, one per conflict key, in the conflicts'
    /// order, with the entry each is about found in `groups` by its conflict
    /// key. One key can carry more than one conflict (a pending revision
    /// another stage also changes, of an item Live changed since): Skip or
    /// Overwrite is one choice for the key, so they are one decision whose
    /// sentence says each.
    pub fn decisions(&self, groups: &[ReviewGroup]) -> Vec<Decision> {
        let kinds = group_kinds();
        let mut by_conflict_key: HashMap<&str, (&ReviewGroup, &ReviewEntry)> = HashMap::new();
        for g in groups {
            for e in &g.entries {
                if let Some(key) = e.conflict_key.as_deref() {
                    by_conflict_key.entry(key).or_insert((g, e));
                }
            }
        }
        let mut out: Vec<Decision> = Vec::new();
        let mut at: HashMap<&str, usize> = HashMap::new();
        for c in &self.conflicts {
            let sentence = match c.code {
                ConflictCode::CrossStage => format!(
                    "{} also changes it.",
                    capitalized(c.other_stage.as_deref().unwrap_or("Another stage"))
                ),
                ConflictCode::LiveModified => match &c.live_changed_by {
                    Some(who) => format!("{who} changed it on Live after it was staged."),
                    None => "It changed on Live after it was staged.".to_string(),
                },
                ConflictCode::MissingTarget => format!(
                    "It points at {}, which will not be on Live.",
                    c.target.as_deref().unwrap_or("something")
                ),
                ConflictCode::NeededBySkipped => {
                    let rows = c.target.as_deref().unwrap_or("a skipped entry");
                    format!("Skip keeps {rows} on Live, leading to it, so it stays on Live too.")
                }
            };
            let loses = c
                .overwrite_loses
                .strip_prefix("Overwrite ")
                .unwrap_or(&c.overwrite_loses)
                .to_string();
            if let Some(&i) = at.get(c.entity_key.as_str()) {
                let d = &mut out[i];
                d.sentence = format!("{} {sentence}", d.sentence);
                if !d.skip_keeps.contains(&c.skip_keeps) {
                    d.skip_keeps = format!("{} {}", d.skip_keeps, c.skip_keeps);
                }
                if !d.overwrite_loses.contains(&loses) {
                    d.overwrite_loses =
                        format!("{}; {loses}", d.overwrite_loses.trim_end_matches('.'));
                }
                continue;
            }
            let found = by_conflict_key.get(c.entity_key.as_str()).copied();
            let noun = found
                .and_then(|(g, _)| kinds.iter().find(|k| k.kind() == g.kind))
                .map(|k| k.noun().to_string())
                .unwrap_or_else(|| c.entity_type.replace('_', " "));
            at.insert(c.entity_key.as_str(), out.len());
            out.push(Decision {
                conflict_key: c.entity_key.clone(),
                anchor: anchor("decision", &c.entity_key),
                label: found.map_or_else(|| c.label.clone(), |(_, e)| e.label.clone()),
                noun,
                sentence,
                skip_keeps: c.skip_keeps.clone(),
                overwrite_loses: loses,
                overwrite: c.choice == Some(Resolution::Overwrite),
                entry: found.map(|(_, e)| e.clone()),
            });
        }
        out
    }

    /// Every entry of `groups` that will not publish, with why and what it
    /// waits on.
    pub fn held(&self, groups: &[ReviewGroup], decisions: &[Decision]) -> Vec<HeldEntry> {
        let entries = || groups.iter().flat_map(|g| g.entries.iter());
        let held_back: HashMap<&str, &super::review::HeldBack> =
            self.held_back.iter().map(|h| (h.key.as_str(), h)).collect();
        let decision_of: HashMap<&str, &Decision> = decisions
            .iter()
            .map(|d| (d.conflict_key.as_str(), d))
            .collect();
        let mut by_conflict_key: HashMap<&str, &ReviewEntry> = HashMap::new();
        for e in entries() {
            if let Some(key) = e.conflict_key.as_deref() {
                by_conflict_key.entry(key).or_insert(e);
            }
        }
        entries()
            .filter(|e| e.outcome == EntryOutcome::HeldBack)
            .map(|e| {
                let held = held_back.get(e.key.as_str()).copied();
                let reason =
                    held.map_or_else(|| "It does not publish.".to_string(), |h| h.detail.clone());
                let waits_on = held.and_then(|h| h.waits_on.as_deref()).and_then(|on| {
                    if on.starts_with('/') {
                        return Some((on.to_string(), on.to_string()));
                    }
                    if let Some(d) = decision_of.get(on) {
                        return Some((
                            format!("the decision on {}", d.label),
                            format!("#{}", d.anchor),
                        ));
                    }
                    by_conflict_key
                        .get(on)
                        .map(|other| (other.label.clone(), format!("#{}", other.anchor)))
                });
                HeldEntry {
                    entry: e.clone(),
                    reason,
                    waits_on,
                }
            })
            .collect()
    }

    /// The counts of `groups` a screen says in sentences. Conflicts count
    /// by key, as [`Self::decisions`] asks them.
    pub fn summary(&self, groups: &[ReviewGroup]) -> Summary {
        let entries = || groups.iter().flat_map(|g| g.entries.iter());
        let mut keys: HashMap<&str, bool> = HashMap::new();
        for c in &self.conflicts {
            keys.insert(
                c.entity_key.as_str(),
                c.choice == Some(Resolution::Overwrite),
            );
        }
        let overwritten = keys.values().filter(|o| **o).count();
        Summary {
            publishes: entries()
                .filter(|e| e.outcome == EntryOutcome::Publishes)
                .count(),
            conflicts: keys.len(),
            overwritten,
            skipped: keys.len() - overwritten,
            held_back: entries()
                .filter(|e| e.outcome == EntryOutcome::HeldBack)
                .count(),
        }
    }

    /// The conflict keys this review's resolution overwrites.
    pub fn overwrites(&self) -> Vec<String> {
        match &self.resolution {
            ConflictResolution::PerEntity(map) => {
                let mut keys: Vec<String> = map
                    .iter()
                    .filter(|(_, r)| **r == Resolution::Overwrite)
                    .map(|(k, _)| k.clone())
                    .collect();
                keys.sort();
                keys
            }
            _ => Vec::new(),
        }
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A kind registered late that claims the kernel's item keys.
    struct Shadow;

    impl GroupKind for Shadow {
        fn kind(&self) -> &str {
            "shadow"
        }
        fn heading(&self) -> &str {
            "Shadow"
        }
        fn entries(&self, _review: &StageReview) -> Vec<ReviewEntry> {
            Vec::new()
        }
        fn claims(&self, key: &str) -> bool {
            key.starts_with("item:") || key.starts_with("shadow:")
        }
    }

    #[test]
    fn a_key_has_one_owner_and_the_kernel_kinds_come_first() {
        register_group_kind(Arc::new(Shadow));
        let item = format!("item:{}", Uuid::from_u128(7));
        assert!(matches!(owner_of(&item), Owner::Kernel));
        assert_eq!(
            kind_of(&item).map(|k| k.kind().to_string()).as_deref(),
            Some("items")
        );
        match owner_of("shadow:1") {
            Owner::Registered(kind) => assert_eq!(kind.kind(), "shadow"),
            Owner::Kernel => panic!("a registered kind owns its own keys"),
        }
        assert!(matches!(owner_of("nothing:1"), Owner::Kernel));
    }

    #[test]
    fn anchors_are_letters_digits_and_hyphens() {
        assert_eq!(anchor("entry", "url_alias:/a b"), "entry-url-alias--a-b");
    }

    #[test]
    fn the_kernel_kinds_claim_their_keys_in_order() {
        let id = Uuid::from_u128(7);
        let kind = |key: &str| kind_of(key).map(|k| k.kind().to_string());
        assert_eq!(kind(&format!("item:{id}")).as_deref(), Some("items"));
        assert_eq!(kind(&format!("revision:{id}")).as_deref(), Some("items"));
        assert_eq!(kind("url_alias:/x").as_deref(), Some("url_aliases"));
        assert_eq!(
            kind(&format!("menu_link:{id}")).as_deref(),
            Some("menu_links")
        );
        assert_eq!(
            kind(&format!("deletion:item:{id}")).as_deref(),
            Some("deletions")
        );
        assert_eq!(kind("nothing:1"), None);
        let names: Vec<String> = group_kinds()
            .iter()
            .take(4)
            .map(|k| k.heading().to_string())
            .collect();
        assert_eq!(names, ["Items", "URL aliases", "Menu links", "Deletions"]);
    }

    /// A pending revision another stage also changes, of an item Live
    /// changed since it was staged: two conflicts, one key.
    fn twice_conflicted() -> StageReview {
        use crate::stage::plan::{
            LiveCurrent, LiveItem, LiveState, OtherStageTouch, OtherTouch, PendingRevision,
            PublishSnapshot, plan_publish,
        };
        use crate::stage::review::{ReviewDetails, build_review, resolution_from};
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
            other_stages: vec![OtherStageTouch {
                stage_id: Uuid::from_u128(77),
                touch: OtherTouch::ItemGroup { group: live },
            }],
            ..PublishSnapshot::default()
        };
        let mut details = ReviewDetails::default();
        details
            .stage_labels
            .insert(Uuid::from_u128(77), "Autumn".into());
        let r = resolution_from(&[], false);
        let plan = plan_publish(&snapshot, &r);
        build_review(
            Uuid::from_u128(99),
            &snapshot,
            &plan,
            &r,
            &details,
            true,
            300,
        )
    }

    #[test]
    fn two_conflicts_on_one_key_are_one_decision() {
        let review = twice_conflicted();
        assert_eq!(review.conflicts.len(), 2, "{:?}", review.conflicts);
        let groups = review.groups();
        let decisions = review.decisions(&groups);
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        let d = &decisions[0];
        assert_eq!(d.conflict_key, format!("item:{}", Uuid::from_u128(1)));
        assert!(
            d.sentence.contains("Autumn also changes it."),
            "{}",
            d.sentence
        );
        assert!(
            d.sentence.contains("changed it on Live") || d.sentence.contains("changed on Live"),
            "{}",
            d.sentence
        );
        let summary = review.summary(&groups);
        assert_eq!((summary.conflicts, summary.skipped), (1, 1), "{summary:?}");
    }
}
