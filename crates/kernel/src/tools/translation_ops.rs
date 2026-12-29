//! The operations on the history of one language of an item: going back to a
//! version of it, and deleting the language for good. Both name the item that is
//! translated and the language, never the translation's own id
//! (`docs/design/translations-as-items.md`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::builtin::{internal, item_error};
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::content::translation_history::{TranslationDeleted, TranslationHistory};
use crate::content::{ACCESS_CONTENT, RevisionAccess, RevisionSelection, TranslationRefused};

pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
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
    /// Whether that made a version: false when the words were these already.
    changed: bool,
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
                left_behind: done.left_behind,
            })
        },
    )
    .with_describe(
        |ctx: ToolContext, input: TranslationRevertInput| async move {
            let history = version_of(&ctx, &input).await?;
            Ok(Description {
                summary: format!(
                    "Go back to version {} of the {} translation of \"{}\".",
                    input.revision_id, input.language, history.original.title
                ),
                details: serde_json::json!({
                    "id": input.id, "language": input.language, "revision_id": input.revision_id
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
    /// The UUID of the newest version there is, as the caller knows it: with one
    /// saved since, nothing is deleted.
    #[serde(default)]
    newest: Option<Uuid>,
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
        "Delete an item's words in one language with every version of them. This is permanent: \
         to take a language off the site and keep its words, remove the translation instead. \
         Needs delete access to the item.",
        Effect::Destructive,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: TranslationDeleteInput| async move {
            let deleted = ctx
                .state
                .items()
                .delete_translation_for_good(input.id, &input.language, input.newest, &ctx.user)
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
                    return Err(ToolError::conflict(
                        "The translation was saved again meanwhile, so nothing was deleted.",
                        None,
                    ));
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
            let deletion = ctx
                .state
                .items()
                .translation_deletion(input.id, &input.language, &ctx.user)
                .await
                .map_err(|refusal| refused(refusal, &input.language, "delete the item"))?;
            Ok(Description {
                summary: format!(
                    "Permanently delete the {} translation of \"{}\" and its versions ({}).",
                    input.language, deletion.original.title, deletion.versions
                ),
                details: serde_json::json!({
                    "id": input.id, "language": input.language, "versions": deletion.versions,
                    "stages": deletion.stages
                }),
            })
        },
    )
}
