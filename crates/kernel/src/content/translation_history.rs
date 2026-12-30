//! The history of one language of an item: its versions, going back to one, and
//! Delete for good (`docs/design/translations-as-items.md`, T4).
//!
//! A translation is an item, so its versions are an item's, and the screens that
//! show them are the item's own (`routes/item.rs`). What is its own is here:
//! everything is asked of the **original**, by its id and the language, never by
//! the translation's id.
//!
//! - Who may translate the original reads the history and goes back
//!   ([`ItemService::may_translate`]). An old version may never have been public,
//!   so `view revisions` is not enough.
//! - A field is judged by the original's type and the original.
//! - Going back is a save of the old words, through the one writer of
//!   translations, so it changes no other language and nothing that is shared.
//! - Who may delete the original deletes a translation for good. It is the only
//!   thing here that deletes words.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tracing::info;
use uuid::Uuid;

use super::item_service::{ItemService, RevisionAccess, RevisionSelection};
use super::translation::{self, Part, Source, TranslationChange, TranslationWrite};
use super::translation_drafts::Asked;
use super::{ItemTranslation, kind, moderation, revision_compare};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, ItemRevision};
use crate::tap::UserContext;
use trovato_sdk::types::FieldDefinition;

/// The versions of a translation that a user asked for, each cut to the fields
/// that user may view.
#[derive(Debug, Clone)]
pub struct TranslationHistory {
    /// The item that is translated, as stored.
    pub original: Item,
    /// The version that is the translation now.
    pub current: Option<Uuid>,
    /// The draft that waits beside it, when one does.
    pub waiting: Option<Uuid>,
    /// The versions, in the order the selection gives.
    pub versions: Vec<TranslationVersion>,
}

/// One version of a translation.
#[derive(Debug, Clone)]
pub struct TranslationVersion {
    /// The version. Its fields are its words, each link whole, as readers are
    /// shown it.
    pub revision: ItemRevision,
    /// The fields of the page these words make over the original as it is now.
    /// Empty in a list of every version.
    pub page: Value,
    /// The fields whose words here going back would not bring back.
    pub left_behind: Vec<String>,
}

/// What going back in one language did.
#[derive(Debug, Clone)]
pub struct TranslationReverted {
    /// The translation as it is now.
    pub translation: ItemTranslation,
    /// Whether that made a version: not when the words were these already.
    pub changed: bool,
    /// Whether that is a draft, which readers are not shown.
    pub draft: bool,
    /// Whether the words are those of the old version now. Not when some of them
    /// stay there, or when it has none of a field the user may not change.
    pub same: bool,
    /// The fields whose words stayed in the old version.
    pub left_behind: Vec<String>,
}

/// What changed on the original since a translation was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalChange {
    /// The version of the original it was written from.
    pub source: Uuid,
    /// Whether that version is still there. Without it, what changed is not
    /// known.
    pub kept: bool,
    /// Whether the title changed.
    pub title: bool,
    /// The translated fields that changed, of those the user may view.
    pub fields: Vec<String>,
    /// Whether a save by the user settles it: not when a field changed that they
    /// may not view, which is for somebody else to look at.
    pub settled_by_save: bool,
}

/// What a language's readers are shown differently once an item goes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageChange {
    /// The language.
    pub language: String,
    /// Whether the item is on the site.
    pub published: bool,
    /// Whether the title: a language can be without one of its own.
    pub title: bool,
    /// Its fields, in the order of the type.
    pub fields: Vec<String>,
}

/// The changes of [`ItemService::languages_changed_by_revert`] to one version as
/// a person is told of them: the languages that change in the same way together,
/// by their `names`, and what changes, by its label.
pub fn told_together(
    changes: &[LanguageChange],
    definitions: &[FieldDefinition],
    names: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut said: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for change in changes {
        let mut what = Vec::new();
        if change.published {
            what.push(crate::i18n::text("Published", &[]));
        }
        if change.title {
            what.push(crate::i18n::text("Title", &[]));
        }
        if !change.fields.is_empty() {
            what.push(revision_compare::field_labels(definitions, &change.fields));
        }
        let name = names.get(&change.language).unwrap_or(&change.language);
        said.entry(what.join(", ")).or_default().push(name);
    }
    let mut together: Vec<(String, String)> = said
        .into_iter()
        .map(|(what, mut languages)| {
            languages.sort_unstable();
            (languages.join(", "), what)
        })
        .collect();
    together.sort();
    together
}

/// What Delete for good would take.
#[derive(Debug, Clone)]
pub struct TranslationDeletion {
    /// The item that is translated.
    pub original: Item,
    /// Whether readers have the translation now.
    pub published: bool,
    /// How many versions it has, a stage's too.
    pub versions: i64,
    /// The newest of them; nil when there is none. The deletion is asked against
    /// both.
    pub newest: Uuid,
    /// The stages that hold one, by name.
    pub stages: Vec<String>,
}

/// Why [`ItemService::delete_translation_for_good`] deleted nothing.
#[derive(Debug)]
pub enum TranslationDeleted {
    /// No such item, one the user may not view, or no words in the language.
    NotFound,
    /// The user may view the item but not delete it.
    Forbidden,
    /// There are other versions than those the user was told of.
    Changed,
    /// A load, an access decision or the delete failed.
    Failed(anyhow::Error),
}

/// A translation as its history needs it.
#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    current_revision_id: Option<Uuid>,
    status: i16,
    stage_id: Uuid,
    fields: Value,
    /// The draft that waits beside the current version.
    #[sqlx(skip)]
    waiting: Option<Uuid>,
}

impl ItemService {
    /// The translation of `item_id` into `language`, published or not. Its fields
    /// are the latest words, which a save goes on from: a waiting draft's.
    async fn stored_translation(&self, item_id: Uuid, language: &str) -> Result<Option<Stored>> {
        let stored: Option<Stored> = sqlx::query_as(
            "SELECT id, current_revision_id, status, stage_id, fields FROM item \
             WHERE host_id = $1 AND language = $2 AND kind = 8",
        )
        .bind(item_id)
        .bind(language)
        .fetch_optional(self.pool())
        .await
        .context("failed to load a translation")?;
        let Some(mut stored) = stored else {
            return Ok(None);
        };
        if let Some(latest) = Item::latest_revision(self.pool(), stored.id).await?
            && Some(latest.id) != stored.current_revision_id
        {
            stored.fields = latest.fields;
            stored.waiting = Some(latest.id);
        }
        Ok(Some(stored))
    }

    /// The original of a history, when `user` may view it.
    async fn viewed_original(
        &self,
        item_id: Uuid,
        user: &UserContext,
    ) -> std::result::Result<Item, RevisionAccess> {
        let original = self.load_original(item_id).await;
        let original = original
            .map_err(RevisionAccess::Failed)?
            .ok_or(RevisionAccess::NotFound)?;
        match self.check_access(&original, "view", user).await {
            Ok(true) => Ok(original),
            Ok(false) => Err(RevisionAccess::NotFound),
            Err(e) => Err(RevisionAccess::Failed(e)),
        }
    }

    /// Load some or all versions of the translation of `item_id` into `language`,
    /// for `user`: what [`Self::load_revisions`] is for an item. An item the user
    /// may not view is not found; one they may not translate is refused, before
    /// it is said whether it has the language.
    ///
    /// # Errors
    ///
    /// The refusal, or a failed read.
    pub async fn load_translation_history(
        &self,
        item_id: Uuid,
        language: &str,
        which: RevisionSelection<'_>,
        user: &UserContext,
    ) -> std::result::Result<TranslationHistory, RevisionAccess> {
        let original = self.viewed_original(item_id, user).await?;
        if !self.may_translate(&original, user).await {
            return Err(RevisionAccess::Forbidden);
        }
        let stored = self
            .stored_translation(item_id, language)
            .await
            .map_err(RevisionAccess::Failed)?
            .ok_or(RevisionAccess::NotFound)?;
        let definitions = self.field_definitions(&original.item_type);
        let page_too = matches!(which, RevisionSelection::Ids(_));
        let mut versions: Vec<TranslationVersion> = self
            .selected_revisions(stored.id, which)
            .await?
            .into_iter()
            .map(|mut revision| {
                let words = std::mem::take(&mut revision.fields);
                let mut page = Value::Null;
                if page_too {
                    page = original.fields.clone();
                    translation::overlay_words(&mut page, &words, &definitions);
                }
                revision.fields = translation::whole_words(&words, &original.fields, &definitions);
                TranslationVersion {
                    revision,
                    page,
                    left_behind: translation::left_behind(
                        &definitions,
                        &original.fields,
                        &stored.fields,
                        &words,
                    ),
                }
            })
            .collect();

        let names = versions.iter().flat_map(|v| {
            let keys = |fields: &Value| -> Vec<String> {
                fields
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k.clone())
                    .collect()
            };
            [
                keys(&v.revision.fields),
                keys(&v.page),
                v.left_behind.clone(),
            ]
            .concat()
        });
        let visible = self.visible_of(&original, names.collect(), user).await;
        for version in &mut versions {
            for fields in [&mut version.revision.fields, &mut version.page] {
                if let Some(fields) = fields.as_object_mut() {
                    fields.retain(|name, _| visible.contains(name));
                }
            }
            version.left_behind.retain(|name| visible.contains(name));
        }
        Ok(TranslationHistory {
            original,
            current: stored.current_revision_id,
            waiting: stored.waiting,
            versions,
        })
    }

    /// The fields of `item` that are translated and that `user` may not view.
    pub(crate) async fn unseen_words(
        &self,
        item: &Item,
        definitions: &[FieldDefinition],
        user: &UserContext,
    ) -> HashSet<String> {
        let translated = definitions.iter().filter(|d| Part::of(d) != Part::Shared);
        let mut names: HashSet<String> = translated.map(|d| d.field_name.clone()).collect();
        let visible = self
            .visible_of(item, names.iter().cloned().collect(), user)
            .await;
        names.retain(|name| !visible.contains(name));
        names
    }

    /// Those of `names`, fields of `item`, that `user` may view.
    async fn visible_of(
        &self,
        item: &Item,
        mut names: Vec<String>,
        user: &UserContext,
    ) -> HashSet<String> {
        names.sort_unstable();
        names.dedup();
        if names.is_empty() {
            return HashSet::new();
        }
        self.accessible_fields_of(user, item, &names, "view")
            .await
            .into_iter()
            .collect()
    }

    /// Go back to version `revision_id` of the translation of `item_id` into
    /// `language`: a save of its words, as `user`, which makes a new version. It
    /// is decided and checked as any save of a translation is ([`Self::translate`]).
    ///
    /// The new version says it was made from the version of the original the old
    /// one was, has its machine draft mark, and is on the site when it was. Words
    /// of a field that readers have the original's value of now, or that the type
    /// no longer has, stay where they are ([`translation::left_behind`]).
    ///
    /// # Errors
    ///
    /// [`super::TranslationRefused`] when the user may not translate the item, what the
    /// save is refused, a version that is not one of this translation's Live
    /// history (`revision not found`), or a failed write.
    pub async fn revert_translation(
        &self,
        item_id: Uuid,
        language: &str,
        revision_id: Uuid,
        user: &UserContext,
    ) -> Result<TranslationReverted> {
        let item = self.translatable(item_id, user).await?;
        let stored = self.stored_translation(item_id, language).await?;
        let stored = stored.context("revision not found")?;
        let version = Item::get_revisions_by_ids(self.pool(), stored.id, &[revision_id])
            .await?
            .pop()
            .context("revision not found")?;
        let source: Option<Uuid> =
            sqlx::query_scalar("SELECT source_revision_id FROM item_revision WHERE id = $1")
                .bind(revision_id)
                .fetch_optional(self.pool())
                .await
                .context("failed to read what the version was made from")?
                .flatten();
        let mut conn = self.pool().acquire().await?;
        let definitions =
            super::file_refs::load_item_field_definitions(&mut conn, item.id, &item.item_type)
                .await?;
        drop(conn);
        let left_behind =
            translation::left_behind(&definitions, &item.fields, &stored.fields, &version.fields);
        let visible = self.visible_of(&item, left_behind.clone(), user).await;
        let words = translation::declared_words(&definitions, &version.fields);
        let write = TranslationWrite {
            item_id,
            language,
            change: TranslationChange::Save {
                title: &version.title,
                fields: &words,
                machine_draft: Some(version.ai_generated.unwrap_or(false)),
            },
            asked: Asked::Back(version.status, version.moderation_state.as_deref(), user),
            seen: crate::content::translation_drafts::Seen::Unsaid,
            at: None,
            author: Some(user.id),
            source: Source::Version {
                version: revision_id,
                source,
            },
            record: None,
        };
        let (translation, written) = self.store_translation(write, user).await?;
        let said = |words: &Value| {
            let words = translation::declared_words(&definitions, words);
            let mut title = json!({});
            // Beside whole links, a title of one the original has not got.
            translation::bring_back_titles(
                &definitions,
                &item.fields,
                (&words, &Value::Null),
                |_| true,
                &mut title,
            );
            let whole = translation::whole_words(&words, &item.fields, &definitions);
            (whole, title)
        };
        let same = translation.title == version.title
            && left_behind.is_empty()
            && said(&translation.fields) == said(&version.fields);
        if written.made {
            if !written.draft {
                self.translation_written(&item, user).await?;
            }
            info!(item_id = %item_id, language, revision_id = %revision_id, "translation reverted");
        }
        Ok(TranslationReverted {
            translation,
            changed: written.made,
            draft: written.draft,
            same,
            left_behind: left_behind
                .into_iter()
                .filter(|name| visible.contains(name))
                .collect(),
        })
    }

    /// What of `original`, the stored item as readers have it, changed since the
    /// latest words of each of its translations, a draft's too, were written, by
    /// language, for a translator who is `user`: only what they would translate,
    /// so a new price is nothing. A language whose version does not say what it
    /// was written from is not here.
    ///
    /// # Errors
    ///
    /// A failed read.
    pub async fn original_changes(
        &self,
        original: &Item,
        user: &UserContext,
    ) -> Result<HashMap<String, OriginalChange>> {
        let behind: Vec<(String, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT t.language::text, r.source_revision_id FROM item t \
             JOIN item_revision r ON r.id = {latest} \
             WHERE t.host_id = $1 AND t.kind = 8 AND r.source_revision_id <> $2",
            latest = crate::models::item::latest_version_sql("t.id")
        )))
        .bind(original.id)
        .bind(original.current_revision_id)
        .fetch_all(self.pool())
        .await
        .context("failed to read what the translations were written from")?;
        if behind.is_empty() {
            return Ok(HashMap::new());
        }
        let mut ids: Vec<Uuid> = behind.iter().map(|(_, id)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        let sources: HashMap<Uuid, ItemRevision> =
            Item::get_revisions_by_ids(self.pool(), original.id, &ids)
                .await?
                .into_iter()
                .map(|r| (r.id, r))
                .collect();
        let definitions = self.field_definitions(&original.item_type);
        let mut changes = HashMap::new();
        for (language, source) in behind {
            let change = sources.get(&source).map(|then| {
                let fields =
                    translation::changed_words(&definitions, &then.fields, &original.fields);
                (then.title != original.title, fields)
            });
            let kept = change.is_some();
            let (title, fields) = change.unwrap_or_default();
            changes.insert(
                language,
                OriginalChange {
                    source,
                    kept,
                    title,
                    fields,
                    settled_by_save: true,
                },
            );
        }
        let names = changes.values().flat_map(|c| c.fields.iter().cloned());
        let visible = self.visible_of(original, names.collect(), user).await;
        changes.retain(|_, c| {
            c.settled_by_save = c.fields.iter().all(|name| visible.contains(name));
            c.fields.retain(|name| visible.contains(name));
            !c.kept || c.title || !c.fields.is_empty()
        });
        Ok(changes)
    }

    /// What going back to each of `revisions` as `user` would change for the
    /// readers of `item`'s translations, beside the item's own: a fact that is the
    /// same in every language, and a text or a title a language has not of its
    /// own. Going back can only make a draft, on a moderated type, or be refused,
    /// and then it changes nothing. `revisions` are
    /// the item's history as [`Self::load_revisions`] cut it, so a field the
    /// user may not view is not named. Only versions that change something, and
    /// languages on the site, are here.
    ///
    /// # Errors
    ///
    /// A failed read.
    pub async fn languages_changed_by_revert(
        &self,
        item: &Item,
        revisions: &[ItemRevision],
        user: &UserContext,
    ) -> Result<HashMap<Uuid, Vec<LanguageChange>>> {
        let current = revisions
            .iter()
            .find(|r| Some(r.id) == item.current_revision_id);
        let Some(current) = current.filter(|_| kind::translatable(item.kind)) else {
            return Ok(HashMap::new());
        };
        let translations: Vec<(String, String, Value)> = sqlx::query_as(
            "SELECT language::text, title, fields FROM item \
             WHERE host_id = $1 AND kind = 8 AND status = 1 ORDER BY language",
        )
        .bind(item.id)
        .fetch_all(self.pool())
        .await
        .context("failed to load the item's translations")?;
        if translations.is_empty() {
            return Ok(HashMap::new());
        }
        let definitions = self.field_definitions(&item.item_type);
        let moderated = match self.moderation_workflow(&item.item_type).await {
            Some(workflow) => {
                let latest = Item::latest_revision(self.pool(), item.id).await?;
                let from = Self::moderation_state_of(&workflow, item, latest.as_ref());
                Some((workflow, from))
            }
            None => None,
        };
        let status = |r: &ItemRevision| kind::status_of_item(item.kind, r.status);
        // The status the item has once it went back to `r`, as its save decides
        // (`Self::revert_to_revision`).
        let becomes = |r: &ItemRevision| match &moderated {
            None => Some(status(r)),
            Some((workflow, from)) => {
                let row = moderation::Row {
                    status: item.status,
                    content: (),
                };
                let asked = moderation::Request::Status(status(r));
                moderation::apply_save(workflow, from, asked, user, row, ())
                    .ok()
                    .filter(|saved| !saved.forward)
                    .map(|saved| saved.row.status)
            }
        };
        let mut changed = HashMap::new();
        for revision in revisions.iter().filter(|r| r.id != current.id) {
            let Some(becomes) = becomes(revision) else {
                continue;
            };
            let published = becomes != status(current);
            let titled = revision.title != current.title;
            let of: Vec<LanguageChange> = translations
                .iter()
                .map(|(language, title, words)| LanguageChange {
                    language: language.clone(),
                    published,
                    title: titled && title.is_empty(),
                    fields: translation::changed_under(
                        &definitions,
                        words,
                        &current.fields,
                        &revision.fields,
                    ),
                })
                .filter(|c| c.published || c.title || !c.fields.is_empty())
                .collect();
            if !of.is_empty() {
                changed.insert(revision.id, of);
            }
        }
        Ok(changed)
    }

    /// The original of a translation that `user` asks to delete for good, when
    /// they may delete it.
    async fn deletable_original(
        &self,
        item_id: Uuid,
        user: &UserContext,
    ) -> std::result::Result<Item, RevisionAccess> {
        let original = self.viewed_original(item_id, user).await?;
        match self.check_access(&original, "delete", user).await {
            Ok(true) => Ok(original),
            Ok(false) => Err(RevisionAccess::Forbidden),
            Err(e) => Err(RevisionAccess::Failed(e)),
        }
    }

    /// What deleting the translation of `item_id` into `language` for good would
    /// take, for `user` who may do it.
    ///
    /// # Errors
    ///
    /// The refusal, or a failed read.
    pub async fn translation_deletion(
        &self,
        item_id: Uuid,
        language: &str,
        user: &UserContext,
    ) -> std::result::Result<TranslationDeletion, RevisionAccess> {
        let original = self.deletable_original(item_id, user).await?;
        let read = async {
            let Some(stored) = self.stored_translation(item_id, language).await? else {
                return Ok(None);
            };
            let mut conn = self.pool().acquire().await?;
            let (versions, newest) = versions_of(&mut conn, stored.id).await?;
            // Its own stage, when its original is not on Live yet, and each that
            // changes it.
            let stages: Vec<String> = sqlx::query_scalar(
                "SELECT t.label::text FROM category_tag t WHERE t.id IN \
                 (SELECT stage_id FROM stage_item_revision WHERE item_id = $1 \
                  UNION SELECT $2 WHERE $2 <> $3) ORDER BY t.label, t.id",
            )
            .bind(stored.id)
            .bind(stored.stage_id)
            .bind(LIVE_STAGE_ID)
            .fetch_all(&mut *conn)
            .await
            .context("failed to read which stages hold the translation")?;
            Ok(Some((stored.status == 1, versions, newest, stages)))
        };
        let (published, versions, newest, stages) = read
            .await
            .map_err(RevisionAccess::Failed)?
            .ok_or(RevisionAccess::NotFound)?;
        Ok(TranslationDeletion {
            original,
            published,
            versions,
            newest,
            stages,
        })
    }

    /// Delete the translation of `item_id` into `language` for good: the item,
    /// with every version of it, a stage's too, by the one deletion of items
    /// (`Item::delete_taking_in`). Who may delete the original may. The number
    /// of versions that went.
    ///
    /// `told` is the newest version and the number of them the user was told of
    /// ([`Self::translation_deletion`]); when either is another now, nothing is
    /// deleted. The original is held first, as each write of a translation holds
    /// it, so a save at the same moment is before the deletion, and seen by it,
    /// or after, and starts the language afresh.
    ///
    /// `tap_item_update` fires with the original when readers had the words, as
    /// when a translation is taken off the site.
    ///
    /// # Errors
    ///
    /// Why nothing was deleted.
    pub async fn delete_translation_for_good(
        &self,
        item_id: Uuid,
        language: &str,
        told: (Uuid, i64),
        user: &UserContext,
    ) -> std::result::Result<i64, TranslationDeleted> {
        Self::refuse_if_too_deep().map_err(TranslationDeleted::Failed)?;
        let original =
            self.deletable_original(item_id, user)
                .await
                .map_err(|refusal| match refusal {
                    RevisionAccess::NotFound => TranslationDeleted::NotFound,
                    RevisionAccess::Forbidden => TranslationDeleted::Forbidden,
                    RevisionAccess::Failed(e) => TranslationDeleted::Failed(e),
                })?;
        let failed = |e: sqlx::Error| TranslationDeleted::Failed(e.into());
        let mut tx = self.pool().begin().await.map_err(failed)?;
        sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR NO KEY UPDATE")
            .bind(item_id)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
        let stored: Option<(Uuid, i16)> = sqlx::query_as(
            "SELECT id, status FROM item WHERE host_id = $1 AND language = $2 AND kind = 8 \
             FOR UPDATE",
        )
        .bind(item_id)
        .bind(language)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let (id, status) = stored.ok_or(TranslationDeleted::NotFound)?;
        let (versions, newest) = versions_of(&mut tx, id)
            .await
            .map_err(TranslationDeleted::Failed)?;
        if told != (newest, versions) {
            return Err(TranslationDeleted::Changed);
        }
        Item::delete_taking_in(&mut tx, id)
            .await
            .map_err(TranslationDeleted::Failed)?
            .ok_or(TranslationDeleted::NotFound)?;
        if status == 1 {
            Self::queue_translated_page(&mut tx, item_id)
                .await
                .map_err(TranslationDeleted::Failed)?;
        }
        tx.commit().await.map_err(failed)?;

        crate::menu::invalidate_config_menus();
        self.forget_translations(&[id]);
        info!(item_id = %item_id, language, versions, "translation deleted for good");
        self.audit(
            "delete_translation_for_good",
            item_id,
            Some(user),
            serde_json::json!({ "language": language, "versions": versions }),
        )
        .await;
        if status == 1 {
            self.translation_written(&original, user)
                .await
                .map_err(TranslationDeleted::Failed)?;
        } else {
            self.invalidate(item_id);
        }
        Ok(versions)
    }
}

/// How many versions translation `id` has, a stage's too, and the newest, nil for
/// none.
async fn versions_of(conn: &mut sqlx::PgConnection, id: Uuid) -> Result<(i64, Uuid)> {
    sqlx::query_as(
        "SELECT count(*), COALESCE((array_agg(id ORDER BY created DESC, id DESC))[1], \
                                   '00000000-0000-0000-0000-000000000000') \
         FROM item_revision WHERE item_id = $1",
    )
    .bind(id)
    .fetch_one(conn)
    .await
    .context("failed to count the translation's versions")
}
