//! The item domain's other operations as tools (B419h): publish and
//! unpublish, revert to a revision, delete a revision, clone, and the content
//! list's bulk actions, and the delete of a media item with its files
//! (`media_delete`). `item_create`, `item_update` and `item_delete` are in
//! `builtin`. The HTML forms call these through the invoker as the signed in
//! person, so a form and an agent make the same change and leave the same audit
//! row.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::builtin::{ItemOut, as_shown, internal, item_error};
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::content::translation_history::told_together;
use crate::content::{RevisionAccess, RevisionDeleted, RevisionSelection};
use crate::models::item::UpdateItem;

/// The permission every one of these takes: the services decide the rest.
const ACCESS_CONTENT: &str = "access content";

/// Register the item domain's tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(item_publish())?;
    registry.register(item_unpublish())?;
    registry.register(item_revert())?;
    registry.register(item_revision_delete())?;
    registry.register(item_clone())?;
    registry.register(item_bulk())?;
    registry.register(media_delete())?;
    Ok(())
}

fn item_not_found(id: Uuid) -> ToolError {
    ToolError::not_found(format!("item not found: {id}"))
}

fn out(item: &crate::models::Item) -> Result<ItemOut, ToolError> {
    Ok(ItemOut(
        serde_json::to_value(item).map_err(ToolError::internal)?,
    ))
}

// =============================================================================
// item_publish, item_unpublish
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemIdInput {
    /// The UUID of the item.
    id: Uuid,
}

/// Set an item's published state through the one update path, which holds the
/// publish gate and a type's moderation workflow.
async fn set_status(ctx: &ToolContext, id: Uuid, status: i16) -> Result<ItemOut, ToolError> {
    let update = UpdateItem {
        author_id: None,
        created: None,
        stage_id: None,
        title: None,
        status: Some(status),
        promote: None,
        sticky: None,
        fields: None,
        log: Some(format!(
            "{} via {}",
            if status == 1 {
                "Published"
            } else {
                "Unpublished"
            },
            ctx.channel.as_str()
        )),
    };
    must_be_shown(ctx, id).await?;
    let mut item = ctx
        .state
        .items()
        .update(id, update, &ctx.user)
        .await
        .map_err(|e| item_error(e, id))?
        .ok_or_else(|| item_not_found(id))?;
    as_shown(ctx, &mut item).await;
    out(&item)
}

/// Refuses an id that is no item a tool may show or change: a missing one, and
/// a menu link ([`crate::content::ItemService::load_shown`]).
pub(super) async fn must_be_shown(ctx: &ToolContext, id: Uuid) -> Result<(), ToolError> {
    match ctx.state.items().load_shown(id).await.map_err(internal)? {
        Some(_) => Ok(()),
        None => Err(item_not_found(id)),
    }
}

async fn describe_status(
    ctx: ToolContext,
    input: ItemIdInput,
    verb: &str,
) -> Result<Description, ToolError> {
    let item = ctx
        .state
        .items()
        .load_for_view_filtered(input.id, &ctx.user, "edit")
        .await
        .map_err(internal)?
        .ok_or_else(|| item_not_found(input.id))?;
    Ok(Description {
        summary: format!("{verb} the {} item \"{}\".", item.item_type, item.title),
        details: serde_json::json!({"id": item.id, "title": item.title, "status": item.status}),
    })
}

fn item_publish() -> Tool {
    Tool::new(
        "item_publish",
        "Publish a content item",
        "Publish a content item by UUID. Needs the permission to publish; a type with a \
         moderation workflow publishes by moving to a published state. Returns the item.",
        Effect::Write,
        "publish content",
        |ctx: ToolContext, input: ItemIdInput| async move { set_status(&ctx, input.id, 1).await },
    )
    .with_describe(|ctx: ToolContext, input: ItemIdInput| async move {
        describe_status(ctx, input, "Publish").await
    })
}

fn item_unpublish() -> Tool {
    Tool::new(
        "item_unpublish",
        "Unpublish a content item",
        "Take a content item off the site by UUID, keeping it as a draft. Needs the permission \
         to publish. Returns the item.",
        Effect::Write,
        "publish content",
        |ctx: ToolContext, input: ItemIdInput| async move { set_status(&ctx, input.id, 0).await },
    )
    .with_describe(|ctx: ToolContext, input: ItemIdInput| async move {
        describe_status(ctx, input, "Unpublish").await
    })
}

// =============================================================================
// item_revert, item_revision_delete
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemRevisionInput {
    /// The UUID of the item.
    id: Uuid,
    /// The UUID of one of the item's revisions.
    revision_id: Uuid,
}

fn item_revert() -> Tool {
    Tool::new(
        "item_revert",
        "Revert a content item to a revision",
        "Make a past revision of an item its current content again, as a new revision. Returns \
         the item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemRevisionInput| async move {
            must_be_shown(&ctx, input.id).await?;
            let mut item = ctx
                .state
                .items()
                .revert_to_revision(input.id, input.revision_id, &ctx.user)
                .await
                .map_err(|e| revert_error(e, input.id))?;
            as_shown(&ctx, &mut item).await;
            out(&item)
        },
    )
    .with_describe(|ctx: ToolContext, input: ItemRevisionInput| async move {
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(input.id, &ctx.user, "edit")
            .await
            .map_err(internal)?
            .ok_or_else(|| item_not_found(input.id))?;
        // What the list of revisions says beside the version: a value that is the
        // same in every language changes in all of them.
        let ids: Vec<Uuid> = item
            .current_revision_id
            .into_iter()
            .chain([input.revision_id])
            .collect();
        let items = ctx.state.items();
        let loaded = items
            .load_revisions(input.id, RevisionSelection::Ids(&ids), &ctx.user)
            .await
            .map_err(|refusal| match refusal {
                RevisionAccess::NotFound => ToolError::not_found("revision not found"),
                RevisionAccess::Forbidden => ToolError::forbidden("edit the item"),
                RevisionAccess::Failed(e) => internal(e),
            })?;
        let mut changes = items
            .languages_changed_by_revert(&loaded.item, &loaded.revisions, &ctx.user)
            .await
            .map_err(internal)?;
        let also = match changes.remove(&input.revision_id) {
            Some(changes) => {
                let names = crate::models::Language::names(ctx.state.db()).await;
                let definitions = items.field_definitions(&item.item_type);
                told_together(&changes, &definitions, &names)
            }
            None => Vec::new(),
        };
        let mut summary = format!(
            "Revert the {} item \"{}\" to revision {}.",
            item.item_type, item.title, input.revision_id
        );
        for (languages, fields) in &also {
            summary.push_str(&format!(" Also changes {languages}: {fields}."));
        }
        let also: Vec<_> = also
            .into_iter()
            .map(
                |(languages, fields)| serde_json::json!({"languages": languages, "fields": fields}),
            )
            .collect();
        Ok(Description {
            summary,
            details: serde_json::json!({
                "id": item.id, "revision_id": input.revision_id, "also_changes": also
            }),
        })
    })
}

/// A revert the service refused: a missing item or revision is not found, the
/// rest as a write refusal.
fn revert_error(e: anyhow::Error, id: Uuid) -> ToolError {
    let text = e.to_string();
    if text.contains("not found") {
        return ToolError::not_found(text);
    }
    item_error(e, id)
}

#[derive(Debug, Serialize, JsonSchema)]
struct RevisionDeleteOutput {
    /// The item the revision belonged to.
    id: Uuid,
    /// The revision that was deleted.
    revision_id: Uuid,
    /// Always true: a missing revision is an error.
    deleted: bool,
}

fn item_revision_delete() -> Tool {
    Tool::new(
        "item_revision_delete",
        "Delete a past revision of a content item",
        "Delete one past revision of an item. The current revision is never deleted. This is \
         permanent. Needs `delete revisions` and delete access to the item.",
        Effect::Destructive,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemRevisionInput| async move {
            must_be_shown(&ctx, input.id).await?;
            match ctx
                .state
                .items()
                .delete_revision(input.id, input.revision_id, &ctx.user)
                .await
            {
                Ok(()) => Ok(RevisionDeleteOutput {
                    id: input.id,
                    revision_id: input.revision_id,
                    deleted: true,
                }),
                Err(RevisionDeleted::NotFound) => Err(ToolError::not_found(format!(
                    "revision not found: {}",
                    input.revision_id
                ))),
                Err(RevisionDeleted::Forbidden) => Err(ToolError::forbidden("delete revisions")),
                Err(RevisionDeleted::Current) => Err(ToolError::conflict(
                    "The current revision cannot be deleted.",
                    None,
                )),
                Err(RevisionDeleted::Failed(e)) => Err(internal(e)),
            }
        },
    )
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: ItemRevisionInput| async move {
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(input.id, &ctx.user, "delete")
            .await
            .map_err(internal)?
            .ok_or_else(|| item_not_found(input.id))?;
        Ok(Description {
            summary: format!(
                "Permanently delete revision {} of the {} item \"{}\".",
                input.revision_id, item.item_type, item.title
            ),
            details: serde_json::json!({"id": item.id, "revision_id": input.revision_id}),
        })
    })
}

// =============================================================================
// item_clone
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemCloneInput {
    /// The UUID of the item to copy.
    id: Uuid,
    /// Copy the item's translations too.
    #[serde(default)]
    with_translations: bool,
}

fn item_clone() -> Tool {
    Tool::new(
        "item_clone",
        "Clone a content item",
        "Copy an item, its fields and optionally its translations, as a new unpublished draft \
         with the caller as author. Needs permission to clone and to view the source. Returns \
         the new item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemCloneInput| async move {
            must_be_shown(&ctx, input.id).await?;
            let mut item = ctx
                .state
                .items()
                .clone_item_localized(
                    input.id,
                    &ctx.user,
                    input.with_translations,
                    ctx.state.locale().map(|l| l.as_ref()),
                )
                .await
                .map_err(|e| {
                    if e.to_string().contains("does not exist") {
                        item_not_found(input.id)
                    } else {
                        item_error(e, input.id)
                    }
                })?;
            as_shown(&ctx, &mut item).await;
            out(&item)
        },
    )
    .with_describe(|ctx: ToolContext, input: ItemCloneInput| async move {
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(input.id, &ctx.user, "view")
            .await
            .map_err(internal)?
            .ok_or_else(|| item_not_found(input.id))?;
        Ok(Description {
            summary: format!(
                "Clone the {} item \"{}\" as a new unpublished draft.",
                item.item_type, item.title
            ),
            details: serde_json::json!({"id": item.id, "with_translations": input.with_translations}),
        })
    })
}

// =============================================================================
// item_bulk
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemBulkInput {
    /// The bulk action: `publish`, `unpublish`, `delete`, `promote`, `demote`,
    /// `sticky`, `unsticky` or `move_to_stage`.
    action: String,
    /// The items to act on.
    ids: Vec<Uuid>,
    /// The target stage, for `move_to_stage`.
    stage: Option<Uuid>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct ItemBulkOutput {
    /// The batch that runs (or ran) the action; `/admin/content?batch=<id>`
    /// shows how it ended.
    batch_id: Uuid,
    /// Where the batch is: a selection that fits in one request has run.
    status: String,
}

fn bulk_params(input: &ItemBulkInput) -> Value {
    let mut params = serde_json::json!({ "item_ids": input.ids });
    if let Some(stage) = input.stage {
        params["stage"] = serde_json::json!(stage);
    }
    params
}

fn item_bulk() -> Tool {
    Tool::new(
        "item_bulk",
        "Run a bulk action on content items",
        "Run one action (publish, unpublish, delete, promote, demote, sticky, unsticky or \
         move_to_stage) on a list of items. A short list runs at once, a longer one on the \
         queue; each item is checked for the caller as for a single change. Returns the batch.",
        Effect::Destructive,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemBulkInput| async move {
            let registry = ctx.state.batch_executor().registry();
            let Some(action) = registry.get(&input.action) else {
                return Err(ToolError::invalid(
                    "/action",
                    format!("no bulk action is named \"{}\"", input.action),
                ));
            };
            if !action.permits(&ctx.user) {
                return Err(ToolError::forbidden("the permissions of this bulk action"));
            }
            if input.ids.is_empty() {
                return Err(ToolError::invalid("/ids", "no items selected"));
            }
            if action.needs_stage() && input.stage.is_none() {
                return Err(ToolError::invalid("/stage", "choose a stage"));
            }
            let operation = crate::routes::batch::submit_batch(
                &ctx.state,
                &ctx.user,
                &input.action,
                bulk_params(&input),
            )
            .await
            .map_err(|e| ToolError::internal(format!("{e:?}")))?;
            Ok(ItemBulkOutput {
                batch_id: operation.id,
                status: format!("{:?}", operation.status).to_lowercase(),
            })
        },
    )
    .with_describe(|ctx: ToolContext, input: ItemBulkInput| async move {
        if ctx
            .state
            .batch_executor()
            .registry()
            .get(&input.action)
            .is_none()
        {
            return Err(ToolError::invalid(
                "/action",
                format!("no bulk action is named \"{}\"", input.action),
            ));
        }
        Ok(Description {
            summary: format!("Run \"{}\" on {} items.", input.action, input.ids.len()),
            details: bulk_params(&input),
        })
    })
}

// =============================================================================
// media_delete
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct MediaDeleteInput {
    /// The UUID of the media item.
    id: Uuid,
    /// Delete it even while a published item or an open stage revision uses
    /// it; only for a holder of `administer media`. The items that use it keep
    /// its id, which their display skips.
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct MediaDeleteOutput {
    /// The media item that was deleted.
    id: Uuid,
    /// How many of its files went from storage.
    files: usize,
}

/// The answer for a delete [`crate::content::media_usage::delete`] refused.
fn media_refusal(refused: crate::content::media_usage::Refused, id: Uuid) -> ToolError {
    use crate::content::media_usage::Refused;
    match refused {
        Refused::NotFound => ToolError::not_found(format!("media item not found: {id}")),
        Refused::Denied => ToolError::forbidden(crate::access::media::DELETE_OWN_MEDIA),
        Refused::Used(uses) => ToolError::conflict(
            "The media item is in use by a published item or an open stage revision.",
            serde_json::to_value(uses).ok(),
        ),
    }
}

fn media_delete() -> Tool {
    Tool::new(
        "media_delete",
        "Delete a media item",
        "Delete a media item and its files, refused while a published item or an open stage \
         revision uses it unless forced by a holder of administer media.",
        Effect::Destructive,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: MediaDeleteInput| async move {
            match crate::content::media_usage::delete(&ctx.state, &ctx.user, input.id, input.force)
                .await
                .map_err(internal)?
            {
                Ok(deleted) => Ok(MediaDeleteOutput {
                    id: deleted.id,
                    files: deleted.files,
                }),
                Err(refused) => Err(media_refusal(refused, input.id)),
            }
        },
    )
    .with_describe(|ctx: ToolContext, input: MediaDeleteInput| async move {
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(input.id, &ctx.user, "delete")
            .await
            .map_err(internal)?
            .ok_or_else(|| item_not_found(input.id))?;
        let forced = if input.force {
            ", even if it is used"
        } else {
            ""
        };
        Ok(Description {
            summary: format!(
                "Permanently delete the media item \"{}\" and its files{forced}.",
                item.title
            ),
            details: serde_json::json!({"id": item.id, "title": item.title, "force": input.force}),
        })
    })
}
