//! The operations on one language of an item: saving its words, taking it off
//! the site, going back to a version of it, and deleting it for good. Each names
//! the item that is translated and the language, never the translation's own id
//! (`docs/design/translations-as-items.md`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::{internal, item_error};
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::content::moderation::Request;
use crate::content::revision_compare::field_labels;
use crate::content::translation_drafts::{DraftUnseen, Seen};
use crate::content::translation_history::{
    TranslationDeleted, TranslationDeletion, TranslationHistory,
};
use crate::content::{
    ACCESS_CONTENT, RevisionAccess, RevisionSelection, TranslationRefused, TranslationSave,
};
use crate::models::{Item, Language};

pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(item_translation_save())?;
    registry.register(item_translation_remove())?;
    registry.register(item_translation_revert())?;
    registry.register(item_translation_delete())
}

/// What the history of a language refused, naming `permission` for a user who
/// sees the item but may not do this.
fn refused(refusal: RevisionAccess, language: &str, permission: &str) -> ToolError {
    match refusal {
        RevisionAccess::NotFound => {
            ToolError::not_found(format!("no such item, version or {language} translation"))
        }
        RevisionAccess::Forbidden => ToolError::forbidden(permission),
        RevisionAccess::Failed(e) => internal(e),
    }
}

/// The name of `language`, or its code when it has none.
async fn name_of(ctx: &ToolContext, language: &str) -> String {
    let mut names = Language::names(ctx.state.db()).await;
    names
        .remove(language)
        .unwrap_or_else(|| language.to_string())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TranslationSaveInput {
    /// The UUID of the item that is translated.
    id: Uuid,
    /// The language of the words, as a code: `it`. One of the site's, and not the
    /// item's own.
    language: String,
    /// The translated title. A profile has none: leave it out.
    #[serde(default)]
    title: String,
    /// The translated values, by field name. They replace what the language has:
    /// send every field that is to stay. A field that is the same in every
    /// language is left out.
    #[serde(default)]
    fields: serde_json::Map<String, serde_json::Value>,
    /// On a type with a moderation workflow, the state to save the words in:
    /// `draft`. Without one they stay in the state they are in, and a first
    /// translation starts where new content does.
    #[serde(default)]
    moderation_state: Option<String>,
    /// On any other type, whether readers get the words. `false` keeps them as a
    /// draft, beside published ones. Without it they are published, unless a
    /// draft waits, which the save then goes on with.
    #[serde(default)]
    published: Option<bool>,
    /// The version of the original the words were made from; its current one
    /// without this.
    #[serde(default)]
    source_revision_id: Option<Uuid>,
    /// The version of the translation you were shown. When its latest words are
    /// not on the site and are another version by now, nothing is saved.
    #[serde(default)]
    seen_revision_id: Option<Uuid>,
    /// Whether you were shown that there was no translation. When there is a
    /// draft by now, nothing is saved. Not read beside `seen_revision_id`.
    #[serde(default)]
    seen_nothing: bool,
    /// Whether the words started from a machine translation. Without it the mark
    /// stays as it is.
    #[serde(default)]
    machine_draft: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct TranslationSaveOutput {
    /// The item that is translated.
    id: Uuid,
    /// The language.
    language: String,
    /// The title as saved.
    title: String,
    /// Whether the words are a draft, which readers are not shown.
    draft: bool,
}

/// The item `id`, for who may translate it; anybody else is told of no item.
async fn translated_by(ctx: &ToolContext, id: Uuid) -> Result<Item, ToolError> {
    let missing = || ToolError::not_found(format!("item not found: {id}"));
    let items = ctx.state.items();
    let item = items.load_original(id).await.map_err(internal)?;
    let item = item.ok_or_else(missing)?;
    if items.may_translate(&item, &ctx.user).await {
        Ok(item)
    } else {
        Err(missing())
    }
}

fn item_translation_save() -> Tool {
    Tool::new(
        "item_translation_save",
        "Save a translation",
        "Write an item's title and texts in one language, as a new version. On a type with a \
         moderation workflow the words go through it, by themselves: without the right to \
         publish, save a draft, and readers keep the published words meanwhile. No other \
         language changes. Needs the right to translate the item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: TranslationSaveInput| async move {
            let asked = match (&input.moderation_state, input.published) {
                (Some(state), _) => Request::State(state),
                (None, Some(published)) => Request::Status(i16::from(published)),
                (None, None) => Request::Unnamed,
            };
            let fields = serde_json::Value::Object(input.fields);
            let mut title = input.title.trim().to_string();
            if title.is_empty() {
                // The one title every profile is stored with.
                let item = translated_by(&ctx, input.id).await?;
                if item.kind == crate::content::kind::PROFILE_CODE {
                    title = item.title;
                }
            }
            let save = TranslationSave {
                title: &title,
                fields: &fields,
                asked,
                machine_draft: input.machine_draft,
                source: input.source_revision_id,
                seen: match input.seen_revision_id {
                    Some(version) => Seen::Version(version),
                    None if input.seen_nothing => Seen::Nothing,
                    None => Seen::Unsaid,
                },
            };
            let (saved, draft) = ctx
                .state
                .items()
                .translate_with(input.id, &input.language, save, &ctx.user)
                .await
                .map_err(|e| save_error(e, input.id))?;
            Ok(TranslationSaveOutput {
                id: input.id,
                language: input.language,
                title: saved.title,
                draft,
            })
        },
    )
    .with_describe(|ctx: ToolContext, input: TranslationSaveInput| async move {
        let item = translated_by(&ctx, input.id).await?;
        let language = name_of(&ctx, &input.language).await;
        let becomes = match (&input.moderation_state, input.published) {
            (Some(state), _) => format!(" in the state {state}"),
            (None, Some(true)) => " and publish it".to_string(),
            (None, Some(false)) => " as a draft".to_string(),
            (None, None) => String::new(),
        };
        let named = match input.title.trim() {
            "" if item.kind != crate::content::kind::PROFILE_CODE => {
                return Err(ToolError::invalid(
                    "/title",
                    TranslationRefused::Title.to_string(),
                ));
            }
            "" => String::new(),
            title => format!(": \"{title}\""),
        };
        Ok(Description {
            summary: format!(
                "Save the {language} translation of \"{}\"{becomes}{named}.",
                item.title
            ),
            details: serde_json::json!({
                "id": input.id, "language": input.language, "title": input.title,
                "fields": input.fields, "moderation_state": input.moderation_state,
                "published": input.published
            }),
        })
    })
}

/// A save the write refused.
fn save_error(e: anyhow::Error, id: Uuid) -> ToolError {
    match e.downcast_ref::<TranslationRefused>() {
        Some(TranslationRefused::Denied | TranslationRefused::NoItem) => {
            ToolError::not_found(format!("item not found: {id}"))
        }
        Some(
            refused @ (TranslationRefused::Title
            | TranslationRefused::LongTitle
            | TranslationRefused::UnstorableTitle),
        ) => ToolError::invalid("/title", refused.to_string()),
        Some(refused @ (TranslationRefused::Language | TranslationRefused::OwnLanguage)) => {
            ToolError::invalid("/language", refused.to_string())
        }
        Some(refused @ (TranslationRefused::Fields | TranslationRefused::UnstorableFields)) => {
            ToolError::invalid("/fields", refused.to_string())
        }
        Some(refused) => ToolError::invalid("/id", refused.to_string()),
        None => match e.downcast_ref::<DraftUnseen>() {
            Some(unseen) => {
                // The version it is told of, for the save that follows.
                let told = serde_json::json!({ "seen_revision_id": unseen.version });
                ToolError::conflict(unseen.to_string(), Some(told))
            }
            None => item_error(e, id),
        },
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TranslationRemoveInput {
    /// The UUID of the item that is translated.
    id: Uuid,
    /// The language to take off the site, as a code: `it`.
    language: String,
}

#[derive(Debug, Serialize, JsonSchema)]
struct TranslationRemoveOutput {
    /// The item that is translated.
    id: Uuid,
    /// The language.
    language: String,
    /// Whether readers had it: false when there was nothing to remove.
    removed: bool,
}

fn item_translation_remove() -> Tool {
    Tool::new(
        "item_translation_remove",
        "Take a translation off the site",
        "Take an item's words in one language away from readers, who get the original instead. \
         The words are kept, with every version, and a draft that waits goes on waiting. On a \
         type with a moderation workflow this is its move from published to archived. Needs \
         the right to translate the item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: TranslationRemoveInput| async move {
            let removed = ctx
                .state
                .items()
                .withdraw_translation(input.id, &input.language, &ctx.user)
                .await
                .map_err(|e| save_error(e, input.id))?;
            Ok(TranslationRemoveOutput {
                id: input.id,
                language: input.language,
                removed,
            })
        },
    )
    .idempotent(true)
    .with_describe(
        |ctx: ToolContext, input: TranslationRemoveInput| async move {
            let item = translated_by(&ctx, input.id).await?;
            Ok(Description {
                summary: format!(
                    "Take the {} translation of \"{}\" off the site.",
                    name_of(&ctx, &input.language).await,
                    item.title
                ),
                details: serde_json::json!({ "id": input.id, "language": input.language }),
            })
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TranslationRevertInput {
    /// The UUID of the item that is translated.
    id: Uuid,
    /// The language to go back in, as a code: `it`.
    language: String,
    /// The UUID of one of the versions of the translation.
    revision_id: Uuid,
}

#[derive(Debug, Serialize, JsonSchema)]
struct TranslationRevertOutput {
    /// The item that is translated.
    id: Uuid,
    /// The language.
    language: String,
    /// The translation's title now.
    title: String,
    /// Whether that made a version.
    changed: bool,
    /// Whether that version is a draft, which readers are not shown.
    draft: bool,
    /// Whether the words are those of the version now: false when some of them
    /// stayed there, or when it has none of a field you may not change.
    same: bool,
    /// The fields whose words stayed in the old version, because the item's type
    /// has no such field any more or the field is the same in every language.
    left_behind: Vec<String>,
}

/// The version a revert names, or the refusal: who may translate the item.
async fn version_of(
    ctx: &ToolContext,
    input: &TranslationRevertInput,
) -> Result<TranslationHistory, ToolError> {
    let which = RevisionSelection::Ids(std::slice::from_ref(&input.revision_id));
    ctx.state
        .items()
        .load_translation_history(input.id, &input.language, which, &ctx.user)
        .await
        .map_err(|refusal| refused(refusal, &input.language, "translate content"))
}

fn item_translation_revert() -> Tool {
    Tool::new(
        "item_translation_revert",
        "Go back to a version of a translation",
        "Make a past version of an item's words in one language the current ones again, as a new \
         version. No other language changes. Needs the right to translate the item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: TranslationRevertInput| async move {
            version_of(&ctx, &input).await?;
            let done = ctx
                .state
                .items()
                .revert_translation(input.id, &input.language, input.revision_id, &ctx.user)
                .await
                .map_err(|e| revert_error(e, input.id))?;
            Ok(TranslationRevertOutput {
                id: input.id,
                language: input.language,
                title: done.translation.title,
                changed: done.changed,
                draft: done.draft,
                same: done.same,
                left_behind: done.left_behind,
            })
        },
    )
    .with_describe(
        |ctx: ToolContext, input: TranslationRevertInput| async move {
            let history = version_of(&ctx, &input).await?;
            let left: Vec<String> = history
                .versions
                .into_iter()
                .flat_map(|v| v.left_behind)
                .collect();
            let mut summary = format!(
                "Go back to version {} of the {} translation of \"{}\".",
                input.revision_id,
                name_of(&ctx, &input.language).await,
                history.original.title
            );
            if !left.is_empty() {
                let items = ctx.state.items();
                let definitions = items.field_definitions(&history.original.item_type);
                let left = field_labels(&definitions, &left);
                summary.push_str(&format!(" These would stay in that version: {left}."));
            }
            Ok(Description {
                summary,
                details: serde_json::json!({
                    "id": input.id, "language": input.language,
                    "revision_id": input.revision_id, "left_behind": left
                }),
            })
        },
    )
}

/// A revert the write refused.
fn revert_error(e: anyhow::Error, id: Uuid) -> ToolError {
    match e.downcast_ref::<TranslationRefused>() {
        Some(TranslationRefused::Denied | TranslationRefused::NoItem) => {
            ToolError::not_found(format!("item not found: {id}"))
        }
        // An old version can hold what nobody may store now.
        Some(refused) => ToolError::invalid("/revision_id", refused.to_string()),
        None if e.to_string() == "revision not found" => ToolError::not_found(e.to_string()),
        None => item_error(e, id),
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TranslationDeleteInput {
    /// The UUID of the item that is translated.
    id: Uuid,
    /// The language to delete, as a code: `it`.
    language: String,
    /// Needed: the UUID of the newest version you were told of. When another is
    /// the newest now, nothing is deleted. A call without it is refused, and the
    /// refusal says what it and `versions` are.
    #[serde(default)]
    newest: Option<Uuid>,
    /// Needed: how many versions you were told of. When there are more or fewer
    /// now, nothing is deleted.
    #[serde(default)]
    versions: Option<i64>,
}

/// The refusal of a deletion that was not asked of what there is: `why`, and what
/// there is, so that the caller can ask again.
fn not_as_told(why: &str, now: &TranslationDeletion) -> ToolError {
    let (newest, versions) = (now.newest, now.versions);
    ToolError::conflict(
        format!(
            "{why} Nothing was deleted. There are {versions} versions now, the newest of them \
             {newest}."
        ),
        Some(serde_json::json!({
            "newest": newest, "versions": versions, "stages": now.stages
        })),
    )
}

/// What a deletion would take, when that is what the caller was told of; for
/// who may do it.
async fn deletion_told(
    ctx: &ToolContext,
    input: &TranslationDeleteInput,
) -> Result<TranslationDeletion, ToolError> {
    let now = ctx
        .state
        .items()
        .translation_deletion(input.id, &input.language, &ctx.user)
        .await
        .map_err(|refusal| refused(refusal, &input.language, "delete the item"))?;
    match (input.newest, input.versions) {
        (Some(newest), Some(versions)) if (newest, versions) == (now.newest, now.versions) => {
            Ok(now)
        }
        (Some(_), Some(_)) => Err(not_as_told(
            "The translation has other versions than those you were told of.",
            &now,
        )),
        _ => Err(not_as_told(
            "Say what you were told would go: `newest` and `versions`.",
            &now,
        )),
    }
}

#[derive(Debug, Serialize, JsonSchema)]
struct TranslationDeleteOutput {
    /// The item that is translated.
    id: Uuid,
    /// The language.
    language: String,
    /// How many versions were deleted.
    versions: i64,
    /// Always true: a language the item does not have is an error.
    deleted: bool,
}

fn item_translation_delete() -> Tool {
    Tool::new(
        "item_translation_delete",
        "Delete a translation for good",
        "Delete an item's words in one language with every version of them. Send the newest \
         version and the number of them you were told of: a call without them says what they \
         are, and one that names others deletes nothing. This is permanent: to take a \
         language off the site and keep its words, remove the translation instead. \
         Needs delete access to the item.",
        Effect::Destructive,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: TranslationDeleteInput| async move {
            let told = deletion_told(&ctx, &input).await?;
            let told = (told.newest, told.versions);
            let deleted = ctx
                .state
                .items()
                .delete_translation_for_good(input.id, &input.language, told, &ctx.user)
                .await;
            let refusal = match deleted {
                Ok(versions) => {
                    return Ok(TranslationDeleteOutput {
                        id: input.id,
                        language: input.language,
                        versions,
                        deleted: true,
                    });
                }
                Err(TranslationDeleted::Changed) => {
                    // Since it was asked a moment ago.
                    return Err(match deletion_told(&ctx, &input).await {
                        Err(refusal) => refusal,
                        Ok(now) => not_as_told("The translation was saved meanwhile.", &now),
                    });
                }
                Err(TranslationDeleted::NotFound) => RevisionAccess::NotFound,
                Err(TranslationDeleted::Forbidden) => RevisionAccess::Forbidden,
                Err(TranslationDeleted::Failed(e)) => RevisionAccess::Failed(e),
            };
            Err(refused(refusal, &input.language, "delete the item"))
        },
    )
    .idempotent(true)
    .with_describe(
        |ctx: ToolContext, input: TranslationDeleteInput| async move {
            let deletion = deletion_told(&ctx, &input).await?;
            let mut summary = format!(
                "Permanently delete the {} translation of \"{}\" with all its versions: {}, the \
                 newest of them {}.",
                name_of(&ctx, &input.language).await,
                deletion.original.title,
                deletion.versions,
                deletion.newest
            );
            if !deletion.stages.is_empty() {
                let stages = deletion.stages.join(", ");
                summary.push_str(&format!(" These stages hold a version: {stages}."));
            }
            Ok(Description {
                summary,
                details: serde_json::json!({
                    "id": input.id, "language": input.language, "newest": deletion.newest,
                    "versions": deletion.versions, "stages": deletion.stages
                }),
            })
        },
    )
}
