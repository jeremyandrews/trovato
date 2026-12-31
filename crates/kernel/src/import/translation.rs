//! Translations, with the ids and the dates the file gives.
//!
//! A `translation` record is an item's words in one language as they are now, and
//! a `revision` record that names it is a version from before. Each is checked
//! here as an item's record is, by the fields of the item it is of, and written
//! by the one function that writes a translation
//! ([`ItemService::write_translation`]), unless it is stored already. What a
//! translation stores of a record is not always what the record says, and depends
//! on the original of the time (`content::translation`), so that is compared by
//! [`translation::recorded`].
//!
//! The original is held before the translation is, on every path here, as every
//! writer of a translation does (`stage::hosted`).

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use super::record::{RevisionRecord, TranslationRecord};
use super::{
    Outcome, Run, SiteTable, author_of, refuse_other_site, require_flag, require_id,
    require_language, require_order, require_user,
};
use crate::content::translation::{
    self, Recorded, Source, TranslationChange, TranslationWrite, TranslationWritten,
};
use crate::content::translation_drafts::{Asked, Seen};
use crate::content::{ItemService, TranslationRefused, WriteDenied};
use crate::models::stage::LIVE_STAGE_ID;
use trovato_sdk::types::FieldDefinition;

/// The item a record's words are of, held until the import ends.
#[derive(sqlx::FromRow)]
struct Original {
    #[sqlx(flatten)]
    of: translation::Original,
    #[sqlx(rename = "type")]
    item_type: String,
    fields: Value,
    stage_id: Uuid,
    /// The stage an import writes on.
    default_stage: Option<Uuid>,
}

/// A stored translation, as far as a record can contradict it.
#[derive(sqlx::FromRow)]
struct Stored {
    host_id: Uuid,
    language: String,
    title: String,
    fields: Value,
    status: i16,
    author_id: Uuid,
    created: i64,
    changed: i64,
}

/// A stored version of a translation, as far as a record says what it is.
#[derive(sqlx::FromRow)]
struct Version {
    item_id: Uuid,
    author_id: Uuid,
    title: String,
    status: i16,
    fields: Value,
    created: i64,
    log: Option<String>,
    source_revision_id: Option<Uuid>,
}

/// What an import did not store of the fields of a record, for its report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NotStored {
    /// A past version's own value of what is the same in every language.
    Shared,
    /// A value of a record that is stored already, without it.
    Before,
}

/// The lines of which something was not stored, by why and which fields: one
/// message for all lines of a kind, so that a long file makes a short report.
#[derive(Debug, Default)]
pub(crate) struct Notes(BTreeMap<(NotStored, String), (usize, Vec<usize>)>);

impl Notes {
    /// The lines a message names.
    const LINES: usize = 10;
    /// The messages, of which the last is for all other fields.
    const MESSAGES: usize = 100;

    fn add(&mut self, why: NotStored, line: usize, fields: &[String]) {
        if fields.is_empty() {
            return;
        }
        let fields: Vec<String> = fields.iter().map(|f| format!("'{f}'")).collect();
        let mut key = (why, fields.join(", "));
        if self.0.len() >= Self::MESSAGES && !self.0.contains_key(&key) {
            key.1 = "other fields".to_string();
        }
        let (count, lines) = self.0.entry(key).or_default();
        *count += 1;
        if lines.len() < Self::LINES {
            lines.push(line);
        }
    }

    /// The messages.
    pub(crate) fn into_warnings(self) -> impl Iterator<Item = String> {
        self.0.into_iter().map(|((why, fields), (count, lines))| {
            let named: Vec<String> = lines.iter().map(usize::to_string).collect();
            let more = match count - lines.len() {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            let line = if count == 1 { "line" } else { "lines" };
            let why = match why {
                NotStored::Shared => {
                    "a past version has another value than the item, which was not kept: it is the \
                     same in every language"
                }
                NotStored::Before => {
                    "the record and what is stored of it are not the same, because the item or \
                     the settings of its type were others when it was imported; nothing was \
                     written. To write it, give a translation a later 'changed', and a revision \
                     another id"
                }
            };
            format!("{line} {}{more}: {fields}: {why}", named.join(", "))
        })
    }
}

/// Hold the item `id` that a translation is of, in the way a write of one does: of a
/// profile, its account and the `writers`' first.
async fn hold_original(run: &mut Run<'_>, id: Uuid, writers: &[Uuid]) -> Result<Original> {
    let account: Option<Uuid> = sqlx::query_scalar(
        "SELECT author_id FROM item WHERE id = $1 AND tenant_id = $2 AND kind = 4",
    )
    .bind(id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to read whose profile is translated")?;
    if let Some(account) = account {
        let accounts: Vec<Uuid> = writers.iter().copied().chain([account]).collect();
        crate::content::profile_kind::hold_accounts(&mut run.tx, &accounts).await?;
    }
    let original: Option<Original> = sqlx::query_as(
        "SELECT language::text AS language, kind, type, fields, stage_id, \
                (SELECT tag_id FROM stage_config WHERE is_default) AS default_stage \
         FROM item WHERE id = $1 AND tenant_id = $2 FOR NO KEY UPDATE OF item",
    )
    .bind(id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to hold the translated item")?;
    let Some(original) = original else {
        refuse_other_site(run, SiteTable::Item, id).await?;
        anyhow::bail!("item {id} does not exist (stored, or on an earlier line)");
    };
    Ok(original)
}

/// Refuse to write words of `original`, the item `id`, that would be on a stage:
/// with a default stage that is not Live, an import's changes go there, and a
/// language has none there yet.
fn refuse_stage(id: Uuid, original: &Original) -> Result<()> {
    let stage = original.default_stage.unwrap_or(LIVE_STAGE_ID);
    if stage != LIVE_STAGE_ID && original.stage_id != stage {
        anyhow::bail!(
            "translations are not written in a stage: an import writes on stage {stage}, the \
             site's default, and item {id} is not on it"
        );
    }
    Ok(())
}

/// The translation `id`, `None` when no item has the id. Holds nothing: whoever
/// needs it to stay holds its original.
async fn stored_translation(run: &mut Run<'_>, id: Uuid) -> Result<Option<Stored>> {
    let stored: Option<Stored> = sqlx::query_as(
        "SELECT host_id, language::text AS language, title, fields, status, author_id, created, \
                changed FROM item \
         WHERE id = $1 AND tenant_id = $2 AND kind = 8",
    )
    .bind(id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the translation")?;
    if stored.is_some() {
        return Ok(stored);
    }
    refuse_other_site(run, SiteTable::Item, id).await?;
    // A new item is its own logical item, so its id names no other's
    // (`item::import_item`).
    let taken: Option<bool> = sqlx::query_scalar(
        "SELECT id = $1 FROM item WHERE id = $1 OR item_group_id = $1 ORDER BY 1 DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up an id")?;
    match taken {
        None => Ok(None),
        Some(true) => anyhow::bail!("item {id} is not a translation"),
        Some(false) => anyhow::bail!(
            "item {id} is the logical item (item_group_id) of another stored item; a \
             translation needs an id of its own"
        ),
    }
}

/// `refused`, as an import says it.
fn refusal(item: Uuid, language: &str, refused: &TranslationRefused) -> anyhow::Error {
    anyhow::anyhow!("the translation of item {item} into '{language}': {refused}")
}

/// The fields of the type of `original`, as `item::check_fields` reads them: from
/// the database when the registry has no copy.
async fn definitions(run: &Run<'_>, original: &Original) -> Result<Vec<FieldDefinition>> {
    let known = run
        .state
        .content_types()
        .get_or_load(&original.item_type)
        .await?;
    Ok(known.map(|t| t.fields).unwrap_or_default())
}

/// Refuse words that nobody may store of `original`, the item `id`, and check
/// `fields` by its type and put them in their canonical shape; `over` is what they
/// are written over, `None` for a past version.
async fn check_words(
    run: &Run<'_>,
    (id, original): (Uuid, &Original),
    definitions: &[FieldDefinition],
    (language, title): (&str, &str),
    fields: &mut Value,
    over: Option<Option<&Value>>,
) -> Result<()> {
    // The site has the language: it is looked up before this.
    if let Some(refused) = translation::refusal(Some(&original.of), true, language, title, fields) {
        return Err(refusal(id, language, &refused));
    }
    run.state
        .items()
        .check_imported_words(
            &original.item_type,
            definitions,
            fields,
            over.map(|stored| (&original.fields, stored)),
            &run.formats,
        )
        .await
}

/// The fields a record gives, `{}` when it gives none, in the shape they are
/// stored in.
///
/// # Errors
///
/// Fields that are how a title is stored, and not a link.
fn sent_fields(
    run: &Run<'_>,
    definitions: &[FieldDefinition],
    fields: Option<Value>,
) -> Result<Value> {
    let mut fields = fields.unwrap_or_else(|| Value::Object(Default::default()));
    if fields.get(translation::WORDS).is_some() {
        anyhow::bail!(
            "fields has '{}', which is how the title of a link is stored: give the link itself, \
             with its title",
            translation::WORDS
        );
    }
    let kinds = run.state.items().field_kinds();
    crate::content::field_value::canonicalize_field_values(&mut fields, definitions, None, &kinds);
    Ok(fields)
}

/// Refuse a `source_revision_id` that is no version of `item`: the words would
/// be said to be made from another one.
async fn made_from(run: &mut Run<'_>, item: Uuid, id: Option<Uuid>) -> Result<Source> {
    let Some(id) = id else {
        return Ok(Source::Current);
    };
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM item_revision WHERE id = $1 AND item_id = $2)",
    )
    .bind(id)
    .bind(item)
    .fetch_one(&mut *run.tx)
    .await
    .context("failed to look up what the words were made from")?;
    if !found {
        anyhow::bail!(
            "source_revision_id {id} is not a version of item {item} (stored, or on an earlier \
             line)"
        );
    }
    Ok(Source::Shown(id))
}

/// Hand `write` to the one writer, and say why it refused in the words of an
/// import. `None` when nothing was written.
async fn write(
    run: &mut Run<'_>,
    write: &TranslationWrite<'_>,
    item_type: &str,
) -> Result<Option<TranslationWritten>> {
    let written = ItemService::write_translation(&mut run.tx, write, &Default::default())
        .await
        .map_err(|e| match e.downcast_ref() {
            Some(WriteDenied::Transition { from, to }) => anyhow::anyhow!(
                "the moderation workflow of type '{item_type}' has no transition this import may \
                 use from '{from}' to '{to}' for the translation of item {} into '{}'",
                write.item_id,
                write.language
            ),
            _ => match e.downcast_ref() {
                Some(refused) => refusal(write.item_id, write.language, refused),
                None => e,
            },
        })?;
    Ok(written.made.then_some(written))
}

/// Import one `translation` record: add the language, change its words with a
/// new version, or find them as the record says and leave them.
pub(crate) async fn import_translation(run: &mut Run<'_>, r: TranslationRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    require_id(r.item_id, "item_id")?;
    require_order(r.created, r.changed)?;
    let status = r.status.unwrap_or(1);
    require_flag(status, "status")?;
    if let Some(id) = r.revision_id {
        require_id(id, "revision_id")?;
    }
    let writers = [r.author_id, r.revision_author_id.unwrap_or(r.author_id)];
    let original = hold_original(run, r.item_id, &writers).await?;
    let stored = stored_translation(run, r.id).await?;
    if let Some(stored) = &stored
        && (stored.host_id != r.item_id || stored.language != r.language)
    {
        anyhow::bail!(
            "translation {} is of item {} into '{}', and a translation keeps its item and its \
             language",
            r.id,
            stored.host_id,
            stored.language
        );
    }
    require_language(run, &r.language).await?;
    let owner = author_of(run, r.author_id).await?;
    let definitions = definitions(run, &original).await?;
    let mut fields = sent_fields(run, &definitions, r.fields)?;
    // The record as it is stored, if it is; asked before anything that only a
    // write needs, and of its words as they are checked too.
    let there = |fields: &Value| {
        let stored = stored.as_ref().filter(|s| {
            (
                s.title.as_str(),
                s.status,
                s.author_id,
                s.created,
                s.changed,
            ) == (r.title.as_str(), status, owner, r.created, r.changed)
        })?;
        translation::recorded(
            &definitions,
            &original.fields,
            (&stored.fields, true),
            fields,
        )
    };
    if let Some(differ) = there(&fields) {
        run.not_stored.add(NotStored::Before, run.line, &differ);
        return Ok(Outcome::Unchanged);
    }
    refuse_stage(r.item_id, &original)?;
    require_user(run, owner, "author_id").await?;
    let author = match r.revision_author_id {
        Some(id) => author_of(run, id).await?,
        None => owner,
    };
    if author != owner {
        require_user(run, author, "revision_author_id").await?;
    }
    let source = made_from(run, r.item_id, r.source_revision_id).await?;
    let over = stored.as_ref().map(|s| &s.fields);
    let of = (r.item_id, &original);
    let words = (r.language.as_str(), r.title.as_str());
    check_words(run, of, &definitions, words, &mut fields, Some(over)).await?;
    if let Some(differ) = there(&fields) {
        run.not_stored.add(NotStored::Before, run.line, &differ);
        return Ok(Outcome::Unchanged);
    }

    let mover = run.mover.clone();
    let record = TranslationWrite {
        item_id: r.item_id,
        language: &r.language,
        change: TranslationChange::Save {
            title: &r.title,
            fields: &fields,
            machine_draft: None,
        },
        asked: Asked::Record(status == 1, &mover),
        seen: Seen::Unsaid,
        at: Some(r.changed),
        author: Some(author),
        source,
        record: Some(Recorded {
            id: r.id,
            version: r.revision_id,
            created: r.created,
            owner,
            log: r.log.as_deref(),
        }),
    };
    let Some(written) = write(run, &record, &original.item_type).await? else {
        return Ok(Outcome::Unchanged);
    };
    run.link_targets
        .extend(written.links.into_iter().map(|link| (run.line, link)));
    Ok(match stored {
        Some(_) => Outcome::Updated,
        None => Outcome::Created,
    })
}

/// Import a `revision` record of a translation: a version of its words from
/// before, written once and never rewritten. `None` when the record's item is no
/// translation, and nothing is held or written then.
pub(crate) async fn import_past(run: &mut Run<'_>, r: &RevisionRecord) -> Result<Option<Outcome>> {
    let stored: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT host_id, language::text FROM item WHERE id = $1 AND tenant_id = $2 AND kind = 8",
    )
    .bind(r.item_id)
    .bind(run.tenant)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the translation")?;
    let Some((item, language)) = stored else {
        return Ok(None);
    };
    let status = r.status.unwrap_or(1);
    let original = hold_original(run, item, &[r.author_id]).await?;
    // It was read before its original was held, so somebody may have deleted it
    // meanwhile.
    if stored_translation(run, r.item_id).await?.is_none() {
        anyhow::bail!(
            "item {} does not exist (stored, or on an earlier line)",
            r.item_id
        );
    }
    let author = author_of(run, r.author_id).await?;
    let definitions = definitions(run, &original).await?;
    let mut fields = sent_fields(run, &definitions, r.fields.clone())?;
    let version: Option<Version> = sqlx::query_as(
        "SELECT item_id, author_id, title, status, fields, created, log, source_revision_id \
         FROM item_revision WHERE id = $1",
    )
    .bind(r.id)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up a past version")?;
    // As in `import_translation`. No version is ever rewritten.
    let there = |fields: &Value| {
        let version = version.as_ref().filter(|v| {
            (
                v.item_id,
                v.author_id,
                v.title.as_str(),
                v.status,
                v.created,
            ) == (r.item_id, author, r.title.as_str(), status, r.created)
                && (&v.log, v.source_revision_id) == (&r.log, r.source_revision_id)
        })?;
        translation::recorded(
            &definitions,
            &original.fields,
            (&version.fields, false),
            fields,
        )
    };
    if let Some(differ) = there(&fields) {
        run.not_stored.add(NotStored::Before, run.line, &differ);
        return Ok(Some(Outcome::Unchanged));
    }
    refuse_stage(item, &original)?;
    require_user(run, author, "author_id").await?;
    let of = (item, &original);
    let words = (language.as_str(), r.title.as_str());
    check_words(run, of, &definitions, words, &mut fields, None).await?;
    if version.is_some() {
        let Some(differ) = there(&fields) else {
            anyhow::bail!(
                "revision {} is stored with other content, and revisions are never rewritten; \
                 give the changed revision a new id",
                r.id
            );
        };
        run.not_stored.add(NotStored::Before, run.line, &differ);
        return Ok(Some(Outcome::Unchanged));
    }
    let source = made_from(run, item, r.source_revision_id).await?;

    let mover = run.mover.clone();
    let past = TranslationWrite {
        item_id: item,
        language: &language,
        change: TranslationChange::Past {
            title: &r.title,
            fields: &fields,
            status,
        },
        asked: Asked::Record(status == 1, &mover),
        seen: Seen::Unsaid,
        at: Some(r.created),
        author: Some(author),
        source,
        record: Some(Recorded {
            id: r.item_id,
            version: Some(r.id),
            created: r.created,
            owner: author,
            log: r.log.as_deref(),
        }),
    };
    let Some(written) = write(run, &past, &original.item_type).await? else {
        return Ok(Some(Outcome::Unchanged));
    };
    run.not_stored
        .add(NotStored::Shared, run.line, &written.left_out);
    Ok(Some(Outcome::Created))
}

/// Import one `delete` record naming a translation: take the language off the
/// site, as Remove does. Its words stay in its versions; only a person deletes
/// them for good. A language that is off the site already, or an id nothing has,
/// is unchanged.
pub(crate) async fn delete_translation(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    let Some(stored) = stored_translation(run, id).await? else {
        return Ok(Outcome::Unchanged);
    };
    let original = hold_original(run, stored.host_id, &[run.mover.id]).await?;
    refuse_stage(stored.host_id, &original)?;
    let mover = run.mover.clone();
    let remove = TranslationWrite {
        item_id: stored.host_id,
        language: &stored.language,
        change: TranslationChange::Remove,
        asked: Asked::Record(false, &mover),
        seen: Seen::Unsaid,
        at: None,
        // The person `--as` names, or the site's `system` account.
        author: (!mover.id.is_nil()).then_some(mover.id),
        source: Source::Current,
        record: None,
    };
    Ok(match write(run, &remove, &original.item_type).await? {
        Some(_) => Outcome::Deleted,
        None => Outcome::Unchanged,
    })
}
