//! The kernel's own tools: the operations the MCP server offers, declared
//! once, on the existing services. A handler here calls a
//! service and nothing else; object level checks stay in the services.

use std::borrow::Cow;
use std::collections::HashMap;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::content::MAX_TITLE_LENGTH;
use crate::content::PUBLISH_STAGES;
use crate::content::WriteDenied;
use crate::content::media_uploads::MediaUpload;
use crate::content::owned_vocabulary;
use crate::gather::types::{FilterValue, QueryContext};
use crate::models::Item;
use crate::models::item::{CreateItem, UpdateItem};
use crate::models::stage::LIVE_STAGE_ID;
use crate::pagination::{Page, PageParams, Window};
use crate::search::MAX_QUERY_LENGTH;
use crate::stage::review::{StageRequestError, StaleReview, resolution_from};

/// The permission every read here takes.
const ACCESS_CONTENT: &str = "access content";

/// Register every kernel tool.
pub(super) fn register_all(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(item_list())?;
    registry.register(item_get())?;
    registry.register(item_create())?;
    registry.register(item_update())?;
    registry.register(item_delete())?;
    registry.register(search_query())?;
    registry.register(content_type_list())?;
    registry.register(category_list())?;
    registry.register(category_list_tags())?;
    registry.register(gather_run())?;
    registry.register(stage_list())?;
    registry.register(stage_review())?;
    registry.register(stage_publish())?;
    registry.register(stage_discard())?;
    registry.register(undo_stage_publish_review())?;
    registry.register(undo_stage_publish())?;
    registry.register(proposal_get())?;
    super::item_ops::register(registry)?;
    super::content_type_ops::register(registry)?;
    super::gather_ops::register(registry)?;
    super::image_style_ops::register(registry)?;
    super::menu_ops::register(registry)?;
    super::oauth_ops::register(registry)?;
    super::role_ops::register(registry)?;
    super::site_settings_ops::register(registry)?;
    super::theme_ops::register(registry)?;
    super::tile_ops::register(registry)?;
    super::translation_ops::register(registry)?;
    super::user_ops::register(registry)?;
    Ok(())
}

// =============================================================================
// Output shapes
// =============================================================================

/// Any JSON object a service serializes.
#[derive(Debug, Serialize)]
#[serde(transparent)]
struct Obj(Value);

impl JsonSchema for Obj {
    fn schema_name() -> Cow<'static, str> {
        "Object".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": "object"})
    }
}

/// A content item with all its fields.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(super) struct ItemOut(pub(super) Value);

/// Take out of `item`, just written, what the caller may not see: the fields
/// kept from them and the links to items they may not view.
pub(super) async fn as_shown(ctx: &ToolContext, item: &mut crate::models::Item) {
    ctx.state
        .items()
        .filter_item_fields(item, &ctx.user, "view")
        .await;
    crate::display::link_targets::without_hidden(&ctx.state, &ctx.user, item).await;
}

impl JsonSchema for ItemOut {
    fn schema_name() -> Cow<'static, str> {
        "Item".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "description": "A content item: its identity, type, title, status, author, timestamps and dynamic fields.",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "type": {"type": "string", "description": "Content type machine name."},
                "title": {"type": "string"},
                "status": {"type": "integer", "description": "1 published, 0 unpublished."},
                "author_id": {"type": "string", "format": "uuid"},
                "created": {"type": "integer", "description": "Unix time."},
                "changed": {"type": "integer", "description": "Unix time."},
                "fields": {"type": "object", "description": "Content type specific fields."}
            },
            "required": ["id", "type", "title"]
        })
    }
}

/// One page of a list.
#[derive(Debug, Serialize, JsonSchema)]
struct PageOut<T> {
    /// The entries on this page.
    data: Vec<T>,
    /// How many entries the whole list has.
    total: u64,
    /// This page's number, from 1.
    page: i64,
    /// The page size asked for.
    per_page: i64,
}

fn page_of<T: Serialize>(page: Page<T>) -> Result<PageOut<Obj>, ToolError> {
    let data = page
        .data
        .iter()
        .map(|entry| serde_json::to_value(entry).map(Obj))
        .collect::<Result<Vec<_>, _>>()
        .map_err(ToolError::internal)?;
    Ok(PageOut {
        data,
        total: page.total,
        page: page.page,
        per_page: page.per_page,
    })
}

/// An item in a list.
#[derive(Debug, Serialize, JsonSchema)]
struct ItemSummary {
    id: Uuid,
    title: String,
    #[serde(rename = "type")]
    #[schemars(rename = "type")]
    item_type: String,
    status: i16,
    created: i64,
    changed: i64,
}

fn summary(item: &Item) -> ItemSummary {
    ItemSummary {
        id: item.id,
        title: item.title.clone(),
        item_type: item.item_type.clone(),
        status: item.status,
        created: item.created,
        changed: item.changed,
    }
}

fn window(
    page: Option<u32>,
    per_page: Option<u32>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Window {
    PageParams {
        page: page.map(i64::from),
        per_page: per_page.map(i64::from),
        limit: limit.map(i64::from),
        offset: offset.map(i64::from),
    }
    .window(20, 100)
}

/// A service failure the caller cannot act on.
pub(super) fn internal(e: anyhow::Error) -> ToolError {
    ToolError::internal(format!("{e:#}"))
}

/// A write one of the item write gates refused, or the error as it is.
pub(super) fn write_error(e: anyhow::Error) -> ToolError {
    if let Some(invalid) = e.downcast_ref::<crate::content::PageBuilderInvalid>()
        && let Some((field, _)) = invalid.0.first()
    {
        // One `pointer (code): message` segment per refused value, the pointer
        // naming the component field, so a caller can show each at its place.
        let message = invalid
            .0
            .iter()
            .map(|(name, error)| {
                let mut pointer = format!("/fields/{name}");
                for part in [&error.location, &error.field] {
                    if !part.is_empty() {
                        pointer.push('/');
                        pointer.push_str(&part.replace('.', "/"));
                    }
                }
                let text = if error.component.is_empty() {
                    error.message.clone()
                } else {
                    format!("{}: {}", error.component, error.message)
                };
                format!("{pointer} (invalid): {text}")
            })
            .collect::<Vec<_>>()
            .join("; ");
        return ToolError::invalid(format!("/fields/{field}"), message);
    }
    if let Some(invalid) = e.downcast_ref::<crate::content::InvalidFieldValues>()
        && let Some(first) = invalid.0.first()
    {
        return invalid_field_values(invalid, &first.field);
    }
    if let Some(not_owned) = e.downcast_ref::<owned_vocabulary::TermsNotOwned>()
        && let Some((first, _)) = not_owned.0.first()
    {
        let message = not_owned
            .0
            .iter()
            .map(|(field, message)| format!("/fields/{field} (terms_not_owned): {message}"))
            .collect::<Vec<_>>()
            .join("; ");
        return ToolError::invalid(format!("/fields/{first}"), message);
    }
    // An item that is not content saved in a stage, or moved to one.
    if let Some(refused) = e.downcast_ref::<crate::content::kind::LiveOnly>() {
        return ToolError::conflict(refused.to_string(), None);
    }
    // A comment written as another item is, or without the right.
    if let Some(refused) = e.downcast_ref::<crate::content::comment_kind::CommentRefused>() {
        return match refused {
            crate::content::comment_kind::CommentRefused::Denied => {
                ToolError::forbidden(refused.to_string())
            }
            _ => ToolError::conflict(refused.to_string(), None),
        };
    }
    // A menu link written as another item is, or without the right.
    if let Some(refused) = e.downcast_ref::<crate::content::menu_link_kind::MenuLinkRefused>() {
        return match refused {
            crate::content::menu_link_kind::MenuLinkRefused::Denied => {
                ToolError::forbidden(refused.to_string())
            }
            _ => ToolError::conflict(refused.to_string(), None),
        };
    }
    // A profile made or deleted as another item is.
    if let Some(refused) = e.downcast_ref::<crate::content::profile_kind::ProfileRefused>() {
        return ToolError::conflict(refused.to_string(), None);
    }
    // One whose account somebody is changing or deleting.
    if let Some(held) = e.downcast_ref::<crate::content::profile_kind::AccountHeld>() {
        return ToolError::conflict(held.to_string(), None);
    }
    match e.downcast_ref::<WriteDenied>() {
        Some(denied) => ToolError::forbidden(denied.to_string()),
        None => internal(e),
    }
}

/// The invalid input for field values the one field check refused: at the
/// first refused field's pointer, the message naming every refused field
/// (`/fields/<name>`, `/title` for the item title a rule or title constraint
/// names) with its code and message, so a caller can fix them all at once.
fn invalid_field_values(invalid: &crate::content::InvalidFieldValues, first: &str) -> ToolError {
    let pointer = |field: &str| {
        if field == crate::content::rules::TITLE {
            "/title".to_string()
        } else {
            format!("/fields/{field}")
        }
    };
    let message = invalid
        .0
        .iter()
        .map(|v| {
            let at = v.path.as_deref().unwrap_or(&v.field).replace('.', "/");
            format!("{} ({}): {}", pointer(&at), v.code, v.message)
        })
        .collect::<Vec<_>>()
        .join("; ");
    ToolError::invalid(pointer(first), message)
}

/// A retention window must be a whole number of days in range; `zero_clears`
/// lets an update spell "keep it" as 0.
pub(super) fn check_retention(days: Option<i32>, zero_clears: bool) -> Result<(), ToolError> {
    match days {
        Some(0) if zero_clears => Ok(()),
        Some(d) if !(1..=crate::content::MAX_RETENTION_DAYS).contains(&d) => {
            Err(ToolError::invalid(
                "/retention_days",
                "retention must be between 1 and 36500 days",
            ))
        }
        _ => Ok(()),
    }
}

/// An item-level access denial answers as "not found" so existence is not
/// revealed; a write gate or field check refusal is the error it is.
pub(super) fn item_error(e: anyhow::Error, id: Uuid) -> ToolError {
    if let Some(crate::content::media_usage::MediaInUse(uses)) =
        e.downcast_ref::<crate::content::media_usage::MediaInUse>()
    {
        return ToolError::conflict(e.to_string(), serde_json::to_value(uses).ok());
    }
    if e.is::<WriteDenied>()
        || e.is::<crate::content::PageBuilderInvalid>()
        || e.is::<owned_vocabulary::TermsNotOwned>()
        || e.is::<crate::content::InvalidFieldValues>()
        || e.is::<crate::content::kind::LiveOnly>()
        || e.is::<crate::content::profile_kind::ProfileRefused>()
        || e.is::<crate::content::profile_kind::AccountHeld>()
        || e.downcast_ref::<crate::content::comment_kind::CommentRefused>()
            .is_some_and(|r| *r != crate::content::comment_kind::CommentRefused::Denied)
        || e.downcast_ref::<crate::content::menu_link_kind::MenuLinkRefused>()
            .is_some_and(|r| *r != crate::content::menu_link_kind::MenuLinkRefused::Denied)
    {
        return write_error(e);
    }
    if e.to_string().contains("access denied") {
        return ToolError::not_found(format!("item not found: {id}"));
    }
    internal(e)
}

fn machine_name(name: &str, param: &str) -> Result<(), ToolError> {
    if crate::routes::helpers::is_valid_machine_name(name) {
        Ok(())
    } else {
        Err(ToolError::invalid(
            format!("/{param}"),
            format!("invalid {param}: must be lowercase letters, digits, and underscores"),
        ))
    }
}

/// An object schema for a free form `fields` map.
pub(super) type FieldsMap = Option<serde_json::Map<String, Value>>;

pub(super) fn fields_value(fields: FieldsMap) -> Option<Value> {
    fields.map(Value::Object)
}

// =============================================================================
// item_list
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemListInput {
    /// Filter by content type machine name (e.g. "article", "page").
    content_type: Option<String>,
    /// Filter by status: 1 = published, 0 = unpublished.
    status: Option<i16>,
    /// Filter by author user ID.
    author_id: Option<Uuid>,
    /// Page number (1-indexed, default: 1).
    page: Option<u32>,
    /// Items per page (max 100, default: 20).
    per_page: Option<u32>,
    /// Alias of `per_page`.
    limit: Option<u32>,
    /// Items to skip; alias of `page`.
    offset: Option<u32>,
}

fn item_list() -> Tool {
    Tool::new(
        "item_list",
        "List content items",
        "List content items with optional filtering by content type, status, and author. \
         Returns paginated results with item ID, title, type, status, and timestamps. \
         Callers other than the site administrator see published items only.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemListInput| async move {
            let window = window(input.page, input.per_page, input.limit, input.offset);
            // Non-admin users can only see published items.
            let status = if ctx.user.is_admin() {
                input.status
            } else {
                Some(input.status.unwrap_or(1).max(1))
            };
            // Grouped items the caller may not see are left out by the query,
            // and from its total (B298b).
            let queried_types = input.content_type.clone().map(|t| vec![t]);
            let group = ctx
                .state
                .items()
                .listing_group_predicate(&ctx.user, queried_types.as_deref())
                .await;
            let (items, total) = ctx
                .state
                .items()
                .list_filtered(
                    input.content_type.as_deref(),
                    status,
                    input.author_id,
                    group.as_ref(),
                    window.per_page,
                    window.offset,
                )
                .await
                .map_err(internal)?;
            let page_size = usize::try_from(window.per_page).unwrap_or(0);
            let visible = ctx
                .state
                .items()
                .filter_page_for_view(items, &ctx.user, "view", page_size)
                .await;
            let data = visible.iter().map(summary).collect::<Vec<_>>();
            Ok::<_, ToolError>(PageOut {
                data,
                total: u64::try_from(total).unwrap_or(0),
                page: window.page,
                per_page: window.per_page,
            })
        },
    )
}

// =============================================================================
// item_get
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemIdInput {
    /// The UUID of the item.
    id: Uuid,
}

fn item_get() -> Tool {
    Tool::new(
        "item_get",
        "Get a content item",
        "Get a single content item by its UUID. Returns the full item including title, type, \
         status, author, timestamps, and all dynamic fields the caller may see.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemIdInput| async move {
            let mut item = ctx
                .state
                .items()
                .load_for_view_filtered(input.id, &ctx.user, "view")
                .await
                .map_err(internal)?
                .ok_or_else(|| ToolError::not_found(format!("item not found: {}", input.id)))?;
            crate::display::link_targets::without_hidden(&ctx.state, &ctx.user, &mut item).await;
            Ok::<_, ToolError>(ItemOut(
                serde_json::to_value(&item).map_err(ToolError::internal)?,
            ))
        },
    )
}

// =============================================================================
// item_create
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemCreateInput {
    /// Content type machine name (e.g. "article").
    content_type: String,
    /// Item title.
    #[schemars(length(max = 1000))]
    title: String,
    /// Status: 1 = published, 0 = unpublished (the default for a caller who may not publish).
    status: Option<i16>,
    /// Delete the item this many days after it is created (1 to 36500). Needs the
    /// `set item retention` permission. Omit to keep it, or to take the author's own default.
    retention_days: Option<i32>,
    /// Dynamic fields as a JSON object (content type specific).
    fields: FieldsMap,
    /// Revision log message. Omit it and the channel names itself.
    log: Option<String>,
    /// Show on the front page: 1 or 0. Needs the permission to publish.
    promote: Option<i16>,
    /// Stick to the top of lists: 1 or 0. Needs the permission to publish.
    sticky: Option<i16>,
    /// The author, when not the caller. Needs `administer content`.
    author_id: Option<Uuid>,
    /// Authored on, a Unix timestamp. Needs `administer content`.
    created: Option<i64>,
    /// The language code; omit it for the site's default.
    language: Option<String>,
    /// Create in this stage rather than the default stage.
    stage_id: Option<Uuid>,
    /// The workflow state to start in, for a type with a moderation workflow.
    moderation_state: Option<String>,
    /// The item's own comment setting: `open`, `closed` or `hidden`.
    comment_mode: Option<String>,
    /// The item's web address, such as `/about-us`. Omit it, or give an empty
    /// value, for the type's automatic address, if it has one. An address
    /// another item holds is refused.
    url_alias: Option<String>,
    /// Media items to make with the item, from files uploaded already. Each is
    /// named by its id in the Media field of `fields` it is for. Needs the
    /// permission to create media.
    #[serde(default)]
    uploads: Vec<MediaUpload>,
}

pub(super) fn check_title(title: &str) -> Result<(), ToolError> {
    if title.len() > MAX_TITLE_LENGTH {
        return Err(ToolError::invalid(
            "/title",
            format!("title exceeds maximum length of {MAX_TITLE_LENGTH} characters"),
        ));
    }
    Ok(())
}

fn item_create() -> Tool {
    Tool::new(
        "item_create",
        "Create a content item",
        "Create a new content item. Requires the content type and a title. Dynamic fields depend \
         on the content type schema. Returns the created item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemCreateInput| async move {
            // `create {type} content` alone, as the forms, the API and a
            // plugin's own create ask. A media type is created by the media
            // rule's create alone.
            if !ctx.user.authenticated {
                return Err(ToolError::Unauthenticated);
            }
            if !ctx
                .state
                .items()
                .may_create_type(&input.content_type, &ctx.user)
                .await
                .map_err(ToolError::internal)?
            {
                return Err(ToolError::forbidden(format!(
                    "create {} content",
                    input.content_type
                )));
            }
            check_title(&input.title)?;
            check_retention(input.retention_days, false)?;
            if ctx.state.content_types().get(&input.content_type).is_none() {
                return Err(ToolError::invalid(
                    "/content_type",
                    format!("unknown content type: {}", input.content_type),
                ));
            }
            let create = CreateItem {
                item_type: input.content_type,
                title: input.title,
                author_id: input.author_id.unwrap_or(ctx.user.id),
                status: input.status,
                promote: input.promote,
                sticky: input.sticky,
                fields: fields_value(input.fields),
                stage_id: input.stage_id,
                language: input.language,
                log: input
                    .log
                    .or_else(|| Some(format!("Created via {}", ctx.channel.as_str()))),
            };
            // The service runs the field and publish gates.
            let mut item = ctx
                .state
                .items()
                .create_with_media(
                    create,
                    input.created,
                    input.moderation_state.as_deref(),
                    input.retention_days,
                    crate::content::item_alias::AliasWrite::requested(input.url_alias.as_deref()),
                    input.uploads,
                    &ctx.user,
                )
                .await
                .map_err(write_error)?;
            // The item's own comment setting is not revisioned: its own write
            // once the create has succeeded.
            if let Some(mode) = input.comment_mode.as_deref() {
                let id = item.id;
                if let Some(reloaded) = ctx
                    .state
                    .items()
                    .set_comment_mode(id, mode, &ctx.user)
                    .await
                    .map_err(write_error)?
                {
                    item = reloaded;
                }
            }
            as_shown(&ctx, &mut item).await;
            Ok(ItemOut(
                serde_json::to_value(&item).map_err(ToolError::internal)?,
            ))
        },
    )
    .with_input_gate(|user, input| {
        let kind = input
            .get("content_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        // A media create permission passes here too, and the tile rule's
        // (BG15 part 13); the tool itself then decides by the type's kind
        // (`ItemService::may_create_type`).
        let viewer = crate::access::ViewerFacts::of(user);
        if user.can(&format!("create {kind} content"))
            || crate::access::media::may_create_media(&viewer)
            || crate::access::tile::manages_tiles_here(&viewer)
        {
            Ok(())
        } else if user.authenticated {
            Err(ToolError::forbidden(format!("create {kind} content")))
        } else {
            Err(ToolError::Unauthenticated)
        }
    })
    .with_describe(|ctx: ToolContext, input: ItemCreateInput| async move {
        check_title(&input.title)?;
        // Nobody may, so it is no proposal either.
        if input.content_type == crate::content::kind::PROFILE_TYPE {
            let refused = crate::content::profile_kind::ProfileRefused::MadeWithAccount;
            return Err(ToolError::invalid("/content_type", refused.to_string()));
        }
        if ctx.state.content_types().get(&input.content_type).is_none() {
            return Err(ToolError::invalid(
                "/content_type",
                format!("unknown content type: {}", input.content_type),
            ));
        }
        let status = match input.status {
            Some(1) => "published",
            Some(_) => "unpublished",
            None => "with the default status",
        };
        Ok(Description {
            summary: format!(
                "Create a new {} item titled \"{}\", {status}.",
                input.content_type, input.title
            ),
            details: serde_json::json!({
                "content_type": input.content_type,
                "title": input.title,
                "status": input.status,
                "fields": input.fields.map(|f| f.keys().cloned().collect::<Vec<_>>()),
            }),
        })
    })
}

// =============================================================================
// item_update
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ItemUpdateInput {
    /// The UUID of the item to update.
    id: Uuid,
    /// New title.
    #[schemars(length(max = 1000))]
    title: Option<String>,
    /// New status: 1 = published, 0 = unpublished.
    status: Option<i16>,
    /// Updated dynamic fields as a JSON object.
    fields: FieldsMap,
    /// Revision log message describing the change.
    log: Option<String>,
    /// Delete the item this many days after it was created (1 to 36500), or 0 to keep it
    /// indefinitely. Needs the `set item retention` permission. Omit to leave it.
    retention_days: Option<i32>,
    /// Show on the front page: 1 or 0. Needs the permission to publish.
    promote: Option<i16>,
    /// Stick to the top of lists: 1 or 0. Needs the permission to publish.
    sticky: Option<i16>,
    /// A new author. Needs `administer content`.
    author_id: Option<Uuid>,
    /// A new authored on time, a Unix timestamp. Needs `administer content`.
    created: Option<i64>,
    /// Move the item to this stage.
    stage_id: Option<Uuid>,
    /// Save as a revision pending in this stage, over the stage's version of the item.
    write_stage: Option<Uuid>,
    /// The workflow state to move to, for a type with a moderation workflow.
    moderation_state: Option<String>,
    /// The item's own comment setting: `open`, `closed` or `hidden`.
    comment_mode: Option<String>,
    /// The item's new web address, such as `/about-us`; an empty value removes
    /// it. Omit it to leave it. In a stage it changes the stage's address only.
    /// An address another item holds is refused.
    url_alias: Option<String>,
    /// Media items to make with the save, from files uploaded already. Each is
    /// named by its id in the Media field of `fields` it is for. Needs the
    /// permission to create media.
    #[serde(default)]
    uploads: Vec<MediaUpload>,
}

/// Whether a save was a revision pending in a stage rather than a change to
/// the item's row: the save was in a stage, did not move the item, the item's
/// row is on another stage, and the saved version is in the stage written.
pub fn is_staged_revision(
    write_stage: Option<Uuid>,
    moves: bool,
    row_stage: Uuid,
    saved_stage: Uuid,
) -> bool {
    write_stage.is_some()
        && !moves
        && Some(row_stage) != write_stage
        && Some(saved_stage) == write_stage
}

fn item_update() -> Tool {
    Tool::new(
        "item_update",
        "Update a content item",
        "Update an existing content item by UUID. All fields are optional: only the ones given \
         are changed. Returns the updated item.",
        Effect::Write,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemUpdateInput| async move {
            if let Some(title) = &input.title {
                check_title(title)?;
            }
            check_retention(input.retention_days, true)?;
            let id = input.id;
            let live_write = input
                .write_stage
                .is_none_or(|s| s == crate::models::stage::LIVE_STAGE_ID);
            // A save in a stage is built over the stage's version of the item.
            let stored = ctx
                .state
                .items()
                .load_in_stage(id, input.write_stage)
                .await
                .map_err(internal)?
                .ok_or_else(|| ToolError::not_found(format!("item not found: {id}")))?;
            let row_stage = stored.stage_id;
            // Before the retention window below is written: a save the stage
            // rule refuses changes nothing.
            ctx.state
                .items()
                .refuse_stage_before(&stored, input.write_stage, input.stage_id, &ctx.user)
                .await
                .map_err(|e| item_error(e, id))?;
            // The window is on the item row, not in a stage: a different one
            // asked for from a stage is refused rather than dropped.
            if let Some(days) = input.retention_days
                && !live_write
                && stored.retention_days != (days != 0).then_some(days)
            {
                return Err(ToolError::invalid(
                    "/retention_days",
                    "The retention window can only be changed on the live site, not in a stage.",
                ));
            }
            // Set first, so the save's new revision carries the window.
            if let Some(days) = input.retention_days
                && live_write
            {
                ctx.state
                    .items()
                    .set_retention(id, (days != 0).then_some(days), &ctx.user)
                    .await
                    .map_err(|e| match e.downcast_ref::<WriteDenied>() {
                        Some(_) => write_error(e),
                        None => item_error(e, id),
                    })?;
            }
            let moves = input.stage_id.is_some_and(|to| to != row_stage);
            let update = UpdateItem {
                author_id: input.author_id,
                created: input.created,
                stage_id: input.stage_id,
                title: input.title,
                status: input.status,
                promote: input.promote,
                sticky: input.sticky,
                fields: fields_value(input.fields),
                log: input
                    .log
                    .or_else(|| Some(format!("Updated via {}", ctx.channel.as_str()))),
            };
            let mut item = ctx
                .state
                .items()
                .update_with_media(
                    id,
                    update,
                    input.moderation_state.as_deref(),
                    input.write_stage,
                    crate::content::item_alias::AliasWrite::requested(input.url_alias.as_deref()),
                    input.uploads,
                    &ctx.user,
                )
                .await
                .map_err(|e| item_error(e, id))?
                .ok_or_else(|| ToolError::not_found(format!("item not found: {id}")))?;
            // The comment setting is on the item row, not revisioned: a stage's
            // edit of a Live item leaves it as it is.
            let staged = is_staged_revision(input.write_stage, moves, row_stage, item.stage_id);
            if let Some(mode) = input.comment_mode.as_deref().filter(|_| !staged)
                && let Some(reloaded) = ctx
                    .state
                    .items()
                    .set_comment_mode(id, mode, &ctx.user)
                    .await
                    .map_err(|e| item_error(e, id))?
            {
                item = reloaded;
            }
            as_shown(&ctx, &mut item).await;
            Ok(ItemOut(
                serde_json::to_value(&item).map_err(ToolError::internal)?,
            ))
        },
    )
    .with_describe(|ctx: ToolContext, input: ItemUpdateInput| async move {
        if let Some(title) = &input.title {
            check_title(title)?;
        }
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(input.id, &ctx.user, "edit")
            .await
            .map_err(internal)?
            .ok_or_else(|| ToolError::not_found(format!("item not found: {}", input.id)))?;
        let mut changes = Vec::new();
        if let Some(title) = &input.title {
            changes.push(format!("rename it to \"{title}\""));
        }
        if let Some(status) = input.status {
            changes.push(
                if status == 1 {
                    "publish it"
                } else {
                    "unpublish it"
                }
                .to_string(),
            );
        }
        if let Some(fields) = &input.fields {
            let names = fields.keys().cloned().collect::<Vec<_>>().join(", ");
            changes.push(format!("change the fields {names}"));
        }
        let what = if changes.is_empty() {
            "change nothing".to_string()
        } else {
            changes.join(", ")
        };
        Ok(Description {
            summary: format!(
                "Update the {} item \"{}\": {what}.",
                item.item_type, item.title
            ),
            details: serde_json::json!({
                "id": item.id,
                "current_title": item.title,
                "title": input.title,
                "status": input.status,
                "fields": input.fields.map(|f| f.keys().cloned().collect::<Vec<_>>()),
            }),
        })
    })
}

// =============================================================================
// item_delete
// =============================================================================

#[derive(Debug, Serialize, JsonSchema)]
struct ItemDeleteOutput {
    /// The item that was deleted.
    id: Uuid,
    /// Always true: a missing item is an error.
    deleted: bool,
}

fn item_delete() -> Tool {
    Tool::new(
        "item_delete",
        "Delete a content item",
        "Delete a content item by UUID. This is permanent and cannot be undone from the UI.",
        Effect::Destructive,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ItemIdInput| async move {
            let id = input.id;
            super::item_ops::must_be_shown(&ctx, id).await?;
            let deleted = ctx
                .state
                .items()
                .delete_unless_used(id, &ctx.user)
                .await
                .map_err(|e| item_error(e, id))?;
            if deleted {
                Ok(ItemDeleteOutput { id, deleted: true })
            } else {
                Err(ToolError::not_found(format!("item not found: {id}")))
            }
        },
    )
    .idempotent(true)
    .with_describe(|ctx: ToolContext, input: ItemIdInput| async move {
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(input.id, &ctx.user, "delete")
            .await
            .map_err(internal)?
            .ok_or_else(|| ToolError::not_found(format!("item not found: {}", input.id)))?;
        Ok(Description {
            summary: format!(
                "Permanently delete the {} item \"{}\". This cannot be undone.",
                item.item_type, item.title
            ),
            details: serde_json::json!({"id": item.id, "title": item.title, "type": item.item_type}),
        })
    })
}

// =============================================================================
// search_query
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchInput {
    /// Search query string (max 1000 characters).
    #[schemars(length(max = 1000))]
    query: String,
    /// Page number (1-indexed, default: 1).
    page: Option<u32>,
    /// Results per page (default: 20, max: 100).
    per_page: Option<u32>,
    /// Alias of `per_page`.
    limit: Option<u32>,
    /// Results to skip; alias of `page`.
    offset: Option<u32>,
}

/// What a search that failed tells the caller: why, if it took too long.
fn search_failed(error: anyhow::Error) -> ToolError {
    if crate::search::SearchTimedOut::is(&error) {
        return ToolError::Unavailable {
            message: crate::search::SearchTimedOut::TOLD.to_string(),
        };
    }
    internal(error)
}

fn search_query() -> Tool {
    Tool::new(
        "search_query",
        "Search published content",
        "Full-text search across all published content. Returns matching items with relevance \
         scores and text snippets highlighting matches.",
        Effect::Read,
        crate::routes::search::SEARCH_PERMISSION,
        |ctx: ToolContext, input: SearchInput| async move {
            // The tool's own permission is `search content`, so the catalog
            // lists it only to a caller who can use it. The HTTP search routes
            // also ask for `access content`, so this does too, refusing the
            // same way the invoker does for `search content`.
            if !ctx.user.can(ACCESS_CONTENT) {
                return Err(ToolError::forbidden(ACCESS_CONTENT));
            }
            let query = input.query.trim();
            if query.is_empty() {
                return Err(ToolError::invalid("/query", "query cannot be empty"));
            }
            if query.len() > MAX_QUERY_LENGTH {
                return Err(ToolError::invalid(
                    "/query",
                    format!("query exceeds maximum length of {MAX_QUERY_LENGTH} characters"),
                ));
            }
            if ctx.state.search().has_too_many_words(query).await {
                return Err(ToolError::invalid(
                    "/query",
                    crate::search::too_many_words_told(),
                ));
            }
            let window = window(input.page, input.per_page, input.limit, input.offset);
            // The same visibility rule `/search` uses (B248).
            let visibility = ctx
                .state
                .items()
                .search_visibility(&ctx.user, &[LIVE_STAGE_ID])
                .await;
            // Unrecorded: search analytics counts what visitors type into the
            // site's search, and a tool call is not that.
            let search = ctx.state.search();
            let filter = crate::search::SearchFilter::default();
            let found = search
                .search_unrecorded(query, &visibility, window.per_page, window.offset)
                .await
                .map_err(search_failed)?;
            let results = ctx
                .state
                .items()
                .shown_search_results(search, found, &visibility, &filter, &ctx.user)
                .await
                .map_err(search_failed)?;
            page_of(Page::new(
                results.results,
                u64::try_from(results.total).unwrap_or(0),
                window,
            ))
        },
    )
}

// =============================================================================
// content_type_list, category_list, category_list_tags
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct NoInput {}

fn content_type_list() -> Tool {
    Tool::new(
        "content_type_list",
        "List content types",
        "List all content type definitions. Returns each type's machine name, label, \
         description, and field definitions including field name, type, label, and whether it \
         is required.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, _input: NoInput| async move {
            page_of(Page::all(ctx.state.content_types().list()))
        },
    )
}

fn category_list() -> Tool {
    Tool::new(
        "category_list",
        "List categories",
        "List the category vocabularies the caller may read. Returns each category's machine \
         name, label, description, and hierarchy type.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, _input: NoInput| async move {
            let categories = owned_vocabulary::visible_categories(&ctx.state, &ctx.user)
                .await
                .map_err(internal)?;
            page_of(Page::all(categories))
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListTagsInput {
    /// Category machine name (e.g. "topics").
    category_id: String,
}

fn category_list_tags() -> Tool {
    Tool::new(
        "category_list_tags",
        "List the tags of a category",
        "List all tags within a specific category. Provide the category machine name. Returns \
         tag ID, label, description, and weight. A category the caller may not read answers as \
         one with no tags.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ListTagsInput| async move {
            machine_name(&input.category_id, "category_id")?;
            let readable =
                owned_vocabulary::visible_category(&ctx.state, &ctx.user, &input.category_id)
                    .await
                    .map_err(internal)?
                    .is_some();
            let tags = if readable {
                ctx.state
                    .categories()
                    .list_tags(&input.category_id)
                    .await
                    .map_err(internal)?
            } else {
                Vec::new()
            };
            page_of(Page::all(tags))
        },
    )
}

// =============================================================================
// gather_run
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct GatherRunInput {
    /// Gather query machine name.
    query_id: String,
    /// Page number (1-indexed, default: 1).
    page: Option<u32>,
    /// Exposed filter values as key-value pairs (strings, numbers, booleans or null).
    filters: Option<HashMap<String, Value>>,
}

/// `key` as one JSON Pointer reference token (RFC 6901).
fn pointer_token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn filter_value(v: &Value) -> Result<FilterValue, &'static str> {
    match v {
        Value::String(s) => Ok(FilterValue::String(s.clone())),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(FilterValue::Integer(i)),
            None => n
                .as_f64()
                .map(FilterValue::Float)
                .ok_or("unsupported number"),
        },
        Value::Bool(b) => Ok(FilterValue::Boolean(*b)),
        Value::Null => Ok(FilterValue::Null(())),
        Value::Array(_) => Err("array"),
        Value::Object(_) => Err("object"),
    }
}

fn gather_run() -> Tool {
    Tool::new(
        "gather_run",
        "Run a Gather query",
        "Execute a named Gather query definition. Gather queries are pre-defined content queries \
         with filters, sorts, and pagination. Returns the query results as JSON.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: GatherRunInput| async move {
            machine_name(&input.query_id, "query_id")?;
            // The gather's own permission, checked as every web path checks it.
            if let Some(query) = ctx.state.gather().get_query(&input.query_id) {
                crate::gather::authorize_gather(&ctx.user, &query)
                    .map_err(|denied| ToolError::forbidden(denied.permission()))?;
            }
            let page = input.page.unwrap_or(1).max(1);
            let mut exposed: HashMap<String, FilterValue> = HashMap::new();
            for (key, value) in input.filters.unwrap_or_default() {
                let converted = filter_value(&value).map_err(|kind| {
                    ToolError::invalid(
                        format!("/filters/{}", pointer_token(&key)),
                        format!("unsupported filter value type for key \"{key}\": {kind}"),
                    )
                })?;
                exposed.insert(key, converted);
            }
            let context = QueryContext {
                current_user_id: Some(ctx.user.id),
                viewer: Some((*ctx.user).clone()),
                url_args: HashMap::new(),
                language: None,
                ..Default::default()
            };
            let result = ctx
                .state
                .gather()
                .execute(&input.query_id, page, exposed, LIVE_STAGE_ID, &context)
                .await
                .map_err(internal)?;
            page_of(Page {
                data: result.items,
                total: result.total,
                page: i64::from(result.page),
                per_page: i64::from(result.per_page),
            })
        },
    )
}

// =============================================================================
// stage_list, stage_review, stage_publish, stage_discard (B429)
// =============================================================================

/// The permission listing the stages takes.
const USE_STAGES: &str = "use stages";

/// A stage service error as a tool error: a stale review is a conflict that
/// carries the fresh review, a missing stage or entry is not found, a refusal
/// is invalid input, anything else is internal.
fn stage_error(e: anyhow::Error) -> ToolError {
    if let Some(stale) = e.downcast_ref::<StaleReview>() {
        return ToolError::conflict(stale.to_string(), serde_json::to_value(&stale.review).ok());
    }
    if let Some(changed) = e.downcast_ref::<crate::stage::review::DiscardChanged>() {
        return ToolError::conflict(changed.to_string(), serde_json::to_value(&changed.now).ok());
    }
    match e.downcast_ref::<StageRequestError>() {
        Some(StageRequestError::NotFound(m)) => ToolError::not_found(m.clone()),
        Some(StageRequestError::Refused(m)) => ToolError::invalid("", m.clone()),
        None => internal(e),
    }
}

/// A value a service returned, as the object a tool answers with.
fn obj(value: &impl Serialize) -> Result<Obj, ToolError> {
    serde_json::to_value(value)
        .map(Obj)
        .map_err(ToolError::internal)
}

/// A stage in the list.
#[derive(Debug, Serialize, JsonSchema)]
struct StageSummary {
    id: Uuid,
    machine_name: String,
    label: String,
    /// Whether this is Live.
    is_live: bool,
    /// Whether a publish would carry anything.
    has_changes: bool,
}

fn stage_list() -> Tool {
    Tool::new(
        "stage_list",
        "List the stages",
        "List the content stages with their machine name, label, and whether each has changes \
         to publish.",
        Effect::Read,
        USE_STAGES,
        |ctx: ToolContext, _input: NoInput| async move {
            let stages = ctx.state.stage().list_stages().await.map_err(stage_error)?;
            let ids: Vec<Uuid> = stages.iter().map(|s| s.id).collect();
            let with_changes = ctx
                .state
                .stage()
                .stages_with_changes(&ids)
                .await
                .map_err(stage_error)?;
            let data = stages
                .into_iter()
                .map(|stage| StageSummary {
                    is_live: stage.id == LIVE_STAGE_ID,
                    has_changes: with_changes.contains(&stage.id),
                    id: stage.id,
                    machine_name: stage.machine_name,
                    label: stage.label,
                })
                .collect::<Vec<_>>();
            let total = u64::try_from(data.len()).unwrap_or(0);
            let per_page = i64::try_from(data.len()).unwrap_or(0);
            Ok::<_, ToolError>(PageOut {
                data,
                total,
                page: 1,
                per_page,
            })
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
struct StageReviewInput {
    /// The stage, by machine name or UUID.
    stage: String,
    /// Conflicts to plan with Overwrite, as `type:id` (the review's
    /// `entity_key`). Every other conflict is skipped.
    overwrite: Option<Vec<String>>,
    /// Plan to publish nothing if there is any conflict.
    cancel_on_conflict: Option<bool>,
}

fn stage_review() -> Tool {
    Tool::new(
        "stage_review",
        "Review a stage",
        "Review what publishing a stage would change: new, changed and deleted items, aliases, \
         menu links, deletions with what they remove from Live, each conflict with what Skip \
         keeps and what Overwrite loses, what is held back, and the fingerprint stage_publish \
         needs. Writes nothing.",
        Effect::Read,
        PUBLISH_STAGES,
        |ctx: ToolContext, input: StageReviewInput| async move {
            let stage = ctx
                .state
                .stage()
                .require_stage(&input.stage)
                .await
                .map_err(stage_error)?;
            let resolution = resolution_from(
                &input.overwrite.unwrap_or_default(),
                input.cancel_on_conflict.unwrap_or(false),
            );
            let review = ctx
                .state
                .stage()
                .review(stage.id, &ctx.user, &resolution)
                .await
                .map_err(stage_error)?;
            obj(&review)
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
struct StagePublishInput {
    /// The stage, by machine name or UUID.
    stage: String,
    /// The `fingerprint` of the review being published.
    fingerprint: String,
    /// The same `overwrite` list the review was asked with.
    overwrite: Option<Vec<String>>,
    /// The same `cancel_on_conflict` the review was asked with.
    cancel_on_conflict: Option<bool>,
}

fn stage_publish() -> Tool {
    Tool::new(
        "stage_publish",
        "Publish a stage as reviewed",
        "Publish a stage exactly as reviewed: give the review's fingerprint and the same \
         overwrite list. Unnamed conflicts are skipped. If the stage or Live changed since the \
         review, nothing is published and the error carries the fresh review.",
        Effect::Write,
        PUBLISH_STAGES,
        |ctx: ToolContext, input: StagePublishInput| async move {
            let stage = ctx
                .state
                .stage()
                .require_stage(&input.stage)
                .await
                .map_err(stage_error)?;
            let resolution = resolution_from(
                &input.overwrite.unwrap_or_default(),
                input.cancel_on_conflict.unwrap_or(false),
            );
            let outcome = ctx
                .state
                .stage()
                .publish_reviewed(stage.id, &ctx.user, &resolution, &input.fingerprint)
                .await
                .map_err(stage_error)?;
            obj(&outcome)
        },
    )
    .with_describe(|ctx: ToolContext, input: StagePublishInput| async move {
        let stage = ctx
            .state
            .stage()
            .require_stage(&input.stage)
            .await
            .map_err(stage_error)?;
        let resolution = resolution_from(
            &input.overwrite.unwrap_or_default(),
            input.cancel_on_conflict.unwrap_or(false),
        );
        let review = ctx
            .state
            .stage()
            .review(stage.id, &ctx.user, &resolution)
            .await
            .map_err(stage_error)?;
        let c = &review.counts;
        let current = if review.fingerprint == input.fingerprint {
            "as reviewed"
        } else {
            "but the stage or Live changed since that review, so nothing would be published"
        };
        Ok(Description {
            summary: format!(
                "Publish the stage \"{}\" to Live, {current}: {} new, {} changed and {} deleted \
                 items, {} aliases, {} menu links, {} conflicts, {} held back.",
                review.stage_label,
                c.items_new,
                c.items_changed,
                c.items_deleted,
                c.aliases,
                c.menu_links,
                c.conflicts,
                c.held_back
            ),
            details: serde_json::to_value(&review).map_err(ToolError::internal)?,
        })
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct StageDiscardInput {
    /// The stage, by machine name or UUID.
    stage: String,
    /// The entry's key: `item:<id>`, `url_alias:<id or path>`,
    /// `menu_link:<id>` or `deletion:<type>:<id>`.
    entity: String,
    /// What the discard must remove: the `details` this tool's description
    /// gave for the entry. When given, a stage that changed since (the entry
    /// edited, or what goes with it) is a conflict and nothing is removed.
    #[serde(default)]
    expected: Option<serde_json::Value>,
}

fn stage_discard() -> Tool {
    Tool::new(
        "stage_discard",
        "Discard an entry from a stage",
        "Remove one entry from a stage, never touching Live: a staged item (with the stage's \
         aliases and menu links to it), alias, menu link, or deletion.",
        Effect::Destructive,
        PUBLISH_STAGES,
        |ctx: ToolContext, input: StageDiscardInput| async move {
            let stage = ctx
                .state
                .stage()
                .require_stage(&input.stage)
                .await
                .map_err(stage_error)?;
            let expected: Option<crate::stage::review::DiscardPreview> = input
                .expected
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| {
                    ToolError::invalid("/expected", format!("not a discard preview: {e}"))
                })?;
            let outcome = ctx
                .state
                .stage()
                .discard_entry(stage.id, &input.entity, &ctx.user, expected.as_ref())
                .await
                .map_err(stage_error)?;
            obj(&outcome)
        },
    )
    .with_describe(|ctx: ToolContext, input: StageDiscardInput| async move {
        let stage = ctx
            .state
            .stage()
            .require_stage(&input.stage)
            .await
            .map_err(stage_error)?;
        if matches!(
            crate::stage::groups::owner_of(&input.entity),
            crate::stage::groups::Owner::Registered(_)
        ) {
            // An entry of a kind registered beyond the kernel's own.
            let preview = ctx
                .state
                .stage()
                .discard_entry_preview(stage.id, &input.entity, &ctx.user)
                .await
                .map_err(stage_error)?;
            return Ok(Description {
                summary: format!(
                    "Remove {} from the stage \"{}\". Live is not touched.",
                    input.entity, stage.label
                ),
                details: serde_json::to_value(&preview).map_err(ToolError::internal)?,
            });
        }
        let preview = ctx
            .state
            .stage()
            .discard_preview(stage.id, &input.entity)
            .await
            .map_err(stage_error)?;
        Ok(Description {
            summary: format!(
                "Remove {} from the stage \"{}\": {} items, {} aliases, {} menu links and {} \
                 deletions. Live is not touched.",
                input.entity,
                stage.label,
                preview.items.len(),
                preview.aliases.len(),
                preview.menu_links.len(),
                preview.deletions.len()
            ),
            details: serde_json::to_value(&preview).map_err(ToolError::internal)?,
        })
    })
}

// =============================================================================
// undo_stage_publish_review, undo_stage_publish (B432)
// =============================================================================

/// The review of an undo: the review of its generated stage, with the
/// stage and what goes back in a sentence. Before anyone prepared the undo
/// there is no stage to review: `prepared` is false and the review's
/// fields are absent.
#[derive(Debug, Serialize)]
struct UndoReviewOut {
    /// The publish undone.
    publish_id: Uuid,
    /// Whether the generated stage holding the undo has been made.
    prepared: bool,
    /// The generated stage holding the undo, once made.
    undo_stage_id: Option<Uuid>,
    /// What goes back, in a sentence.
    summary: String,
    /// What cannot go back, each in a sentence.
    cannot_go_back: Vec<String>,
    /// The review, as `stage_review` gives it, once prepared.
    #[serde(flatten)]
    review: Option<crate::stage::review::StageReview>,
}

/// A publish record's id from a tool's input.
fn publish_id_of(text: &str) -> Result<Uuid, ToolError> {
    Uuid::parse_str(text)
        .map_err(|_| ToolError::invalid("/publish", format!("not a publish id: {text}")))
}

/// The undo review of `publish` with `overwrite`, as a tool answers it.
/// With `prepare`, the generated stage is made when there is none (a
/// write); without, nothing is written and an unprepared undo answers
/// without a review.
async fn undo_review_of(
    ctx: &ToolContext,
    publish: &str,
    overwrite: Option<Vec<String>>,
    prepare: bool,
) -> Result<UndoReviewOut, ToolError> {
    let publish_id = publish_id_of(publish)?;
    let resolution = resolution_from(&overwrite.unwrap_or_default(), false);
    let stages = ctx.state.stage();
    let found = if prepare {
        Some(
            stages
                .undo_review(publish_id, &ctx.user, &resolution)
                .await
                .map_err(stage_error)?,
        )
    } else {
        stages
            .prepared_undo_review(publish_id, &ctx.user, &resolution)
            .await
            .map_err(stage_error)?
    };
    let record = stages
        .publish_record(publish_id)
        .await
        .map_err(stage_error)?
        .ok_or_else(|| ToolError::not_found(format!("no publish '{publish_id}'")))?;
    let cannot_go_back = stages.undo_gaps(&record).await.map_err(stage_error)?;
    let (undo_stage_id, review) = match found {
        Some((stage, review)) => (Some(stage), Some(review)),
        None => (None, None),
    };
    Ok(UndoReviewOut {
        publish_id,
        prepared: review.is_some(),
        undo_stage_id,
        summary: crate::stage::undo::UndoCounts::of(&record.undo).sentence(),
        cannot_go_back,
        review,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UndoReviewInput {
    /// The publish record to undo, by id.
    publish: String,
    /// Conflicts to plan with Overwrite, as `type:id`. Every other
    /// conflict is skipped, so a Live edit since the publish is kept.
    overwrite: Option<Vec<String>>,
}

fn undo_stage_publish_review() -> Tool {
    Tool::new(
        "undo_stage_publish_review",
        "Review undoing a stage publish",
        "Review what undoing a stage publish would change on Live: every item, alias and menu \
         link the publish touched goes back to how it was before it, each Live edit made since \
         as a conflict (Skip keeps the edit, Overwrite loses it), with the fingerprint \
         undo_stage_publish needs. Changes nothing: until the undo is prepared (by \
         undo_stage_publish with review: true) it answers prepared: false, with what goes back \
         in a sentence and no review.",
        Effect::Read,
        PUBLISH_STAGES,
        |ctx: ToolContext, input: UndoReviewInput| async move {
            let out = undo_review_of(&ctx, &input.publish, input.overwrite, false).await?;
            obj(&out)
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UndoInput {
    /// The publish record to undo, by id.
    publish: String,
    /// The `fingerprint` of the undo review being carried out. Needed
    /// unless `review` is true.
    fingerprint: Option<String>,
    /// The same `overwrite` list the review was asked with.
    overwrite: Option<Vec<String>>,
    /// Only prepare and review the undo: the generated stage holding it is
    /// made when there is none, and nothing is published.
    review: Option<bool>,
}

fn undo_stage_publish() -> Tool {
    Tool::new(
        "undo_stage_publish",
        "Undo a stage publish",
        "Undo a stage publish as reviewed: Live returns to how it was before that publish for \
         everything it touched, through a publish of its own that can itself be undone. Give \
         the undo review's fingerprint and the same overwrite list; unnamed conflicts are \
         skipped, keeping Live edits made since. With review: true, the undo is prepared \
         (its generated stage made) and its review answered; nothing is published. If Live \
         changed since the review, nothing is published and the error carries the fresh review.",
        Effect::Write,
        PUBLISH_STAGES,
        |ctx: ToolContext, input: UndoInput| async move {
            if input.review.unwrap_or(false) {
                let out = undo_review_of(&ctx, &input.publish, input.overwrite, true).await?;
                return obj(&out);
            }
            let publish_id = publish_id_of(&input.publish)?;
            let fingerprint = input.fingerprint.ok_or_else(|| {
                ToolError::invalid(
                    "/fingerprint",
                    "the undo review's fingerprint is needed to undo",
                )
            })?;
            let resolution = resolution_from(&input.overwrite.unwrap_or_default(), false);
            let outcome = ctx
                .state
                .stage()
                .undo(publish_id, &ctx.user, &resolution, &fingerprint)
                .await
                .map_err(stage_error)?;
            obj(&outcome)
        },
    )
    .with_describe(|ctx: ToolContext, input: UndoInput| async move {
        // Said without doing: an unprepared undo is not prepared here.
        let out = undo_review_of(&ctx, &input.publish, input.overwrite, false).await?;
        let summary = match &out.review {
            _ if input.review.unwrap_or(false) => {
                format!("Prepare and review the undo of a publish: {}", out.summary)
            }
            Some(review) => {
                let current = if input.fingerprint.as_deref() == Some(review.fingerprint.as_str()) {
                    "as reviewed"
                } else {
                    "but Live changed since that review, so nothing would be published"
                };
                format!(
                    "Undo the publish of \"{}\", {current}. {} {} conflicts.",
                    review.stage_label, out.summary, review.counts.conflicts
                )
            }
            None => format!(
                "Undo a publish not yet reviewed, so nothing would be published: {}",
                out.summary
            ),
        };
        Ok(Description {
            summary,
            details: serde_json::to_value(&out).map_err(ToolError::internal)?,
        })
    })
}

#[cfg(test)]
mod pointer_tests {
    use super::pointer_token;

    #[test]
    fn a_key_with_slash_or_tilde_is_one_pointer_token() {
        let doc = serde_json::json!({"filters": {"a/b": 1, "c~d": 2}});
        for (key, want) in [("a/b", 1), ("c~d", 2)] {
            let pointer = format!("/filters/{}", pointer_token(key));
            assert_eq!(doc.pointer(&pointer), Some(&serde_json::json!(want)));
        }
    }
}

// =============================================================================
// proposal_get
// =============================================================================

#[derive(Debug, Deserialize, JsonSchema)]
struct ProposalGetInput {
    /// The `proposal_id` a write answered with.
    proposal_id: Uuid,
}

#[derive(Debug, Serialize, JsonSchema)]
struct ProposalGetOutput {
    /// The proposal asked about.
    proposal_id: Uuid,
    /// The tool the proposal would run.
    tool: String,
    /// One sentence saying what applying it does.
    summary: String,
    /// `proposed`, `applied`, `rejected` or `expired`.
    state: String,
    /// What applying it produced, or why the last attempt was refused.
    outcome: Option<String>,
    /// Epoch seconds a person applied, rejected or let it expire.
    decided_at: Option<i64>,
}

fn proposal_get() -> Tool {
    Tool::new(
        "proposal_get",
        "Check a proposal",
        "See whether a person applied a proposal this caller made: its state and, once applied, \
         its outcome. A caller sees only its own proposals.",
        Effect::Read,
        ACCESS_CONTENT,
        |ctx: ToolContext, input: ProposalGetInput| async move {
            let proposal = super::proposals::find(ctx.state.db(), input.proposal_id)
                .await
                .map_err(internal)?
                .filter(|p| ctx.user.authenticated && p.user_id == ctx.user.id)
                .ok_or_else(|| {
                    ToolError::not_found(format!("proposal not found: {}", input.proposal_id))
                })?;
            Ok(ProposalGetOutput {
                proposal_id: proposal.id,
                tool: proposal.tool,
                summary: proposal.summary,
                state: proposal.state,
                outcome: proposal.outcome,
                decided_at: proposal.decided_at,
            })
        },
    )
}

#[cfg(test)]
mod write_error_tests {
    use super::{ToolError, item_error};
    use crate::content::PageBuilderInvalid;
    use crate::content::page_builder_components::FieldError;

    /// A layout refused on an item write is an input error at the field, not
    /// an internal failure or a "not found".
    #[test]
    fn a_refused_layout_is_an_input_error_at_its_field() {
        let refused = PageBuilderInvalid(vec![(
            "field_layout".to_string(),
            FieldError {
                location: String::new(),
                component: String::new(),
                field: String::new(),
                message: "You do not have permission to edit this layout.".to_string(),
            },
        )]);
        match item_error(refused.into(), uuid::Uuid::nil()) {
            ToolError::InvalidInput { pointer, message } => {
                assert_eq!(pointer, "/fields/field_layout");
                assert!(
                    message.contains("permission to edit this layout"),
                    "{message}"
                );
            }
            other => panic!("expected an input error, got {other:?}"),
        }
    }

    /// A media item saved in a stage is a conflict that says media are Live
    /// only, never an internal failure.
    #[test]
    fn a_media_item_in_a_stage_is_a_conflict() {
        let refused = || crate::content::kind::LiveOnly {
            kind: crate::content::kind::MEDIA_KIND.to_string(),
        };
        for error in [
            super::write_error(refused().into()),
            item_error(refused().into(), uuid::Uuid::nil()),
        ] {
            match error {
                ToolError::Conflict { message, .. } => {
                    assert!(message.contains("Live only"), "{message}");
                }
                other => panic!("expected a conflict, got {other:?}"),
            }
        }
        let status = super::write_error(refused().into()).to_app_error().status();
        assert_eq!(status, axum::http::StatusCode::CONFLICT);
    }

    /// A profile whose account is held is a conflict that says to try again, never an
    /// internal failure.
    #[test]
    fn a_profile_whose_account_is_held_is_a_conflict() {
        let held = crate::content::profile_kind::AccountHeld;
        for error in [
            super::write_error(held.into()),
            item_error(held.into(), uuid::Uuid::nil()),
        ] {
            assert_eq!(
                error.to_app_error().status(),
                axum::http::StatusCode::CONFLICT
            );
            match error {
                ToolError::Conflict { message, .. } => {
                    assert!(message.contains("try again"), "{message}");
                }
                other => panic!("expected a conflict, got {other:?}"),
            }
        }
    }
}
