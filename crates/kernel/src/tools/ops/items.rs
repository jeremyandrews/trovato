//! `item_list`, `item_get`, `item_create`, `item_update`, `item_delete`: the
//! kernel's [`crate::content::ItemService`] as tools, ensuring every tap
//! integration (insert, update, delete, view, access) still runs — the same
//! handlers the MCP server's hand-written tools called before this part.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::content::MAX_TITLE_LENGTH;
use crate::models::Item;
use crate::models::item::{CreateItem, UpdateItem};
use crate::pagination::Page;
use crate::tools::{Description, Effect, ToolDef};

use super::{parse_uuid, window};

/// What `item_list` takes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ItemListInput {
    /// Filter by content type machine name (e.g. "article", "page").
    pub content_type: Option<String>,
    /// Filter by status: 1 = published, 0 = unpublished.
    pub status: Option<i16>,
    /// Filter by author user ID.
    pub author_id: Option<String>,
    /// Page number (1-indexed, default: 1).
    pub page: Option<u32>,
    /// Items per page (max 100, default: 20).
    pub per_page: Option<u32>,
    /// Alias of `per_page`.
    pub limit: Option<u32>,
    /// Items to skip; alias of `page`.
    pub offset: Option<u32>,
}

/// One row of `item_list`'s output: an item's listing fields, not its
/// dynamic fields (`item_get` returns those).
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ItemSummary {
    pub id: Uuid,
    pub title: String,
    #[serde(rename = "type")]
    pub item_type: String,
    pub status: i16,
    pub created: i64,
    pub changed: i64,
}

impl From<&Item> for ItemSummary {
    fn from(item: &Item) -> Self {
        Self {
            id: item.id,
            title: item.title.clone(),
            item_type: item.item_type.clone(),
            status: item.status,
            created: item.created,
            changed: item.changed,
        }
    }
}

/// `item_get`, `item_create` and `item_update`'s output: the full item.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ItemOutput {
    pub id: Uuid,
    pub item_type: String,
    pub title: String,
    pub author_id: Uuid,
    pub status: i16,
    pub created: i64,
    pub changed: i64,
    pub promote: i16,
    pub sticky: i16,
    pub fields: Value,
    pub stage_id: Uuid,
    pub language: String,
}

impl From<Item> for ItemOutput {
    fn from(item: Item) -> Self {
        Self {
            id: item.id,
            item_type: item.item_type,
            title: item.title,
            author_id: item.author_id,
            status: item.status,
            created: item.created,
            changed: item.changed,
            promote: item.promote,
            sticky: item.sticky,
            fields: item.fields,
            stage_id: item.stage_id,
            language: item.language,
        }
    }
}

/// What `item_get` and `item_delete` take.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ItemIdInput {
    /// The UUID of the item.
    pub id: String,
}

/// What `item_create` takes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ItemCreateInput {
    /// Content type machine name (e.g. "article").
    pub content_type: String,
    /// Item title.
    pub title: String,
    /// Status: 1 = published (default), 0 = unpublished.
    pub status: Option<i16>,
    /// Dynamic fields as a JSON object (content-type specific).
    pub fields: Option<Value>,
}

/// What `item_update` takes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ItemUpdateInput {
    /// The UUID of the item to update.
    pub id: String,
    /// New title (optional).
    pub title: Option<String>,
    /// New status (optional): 1 = published, 0 = unpublished.
    pub status: Option<i16>,
    /// Updated dynamic fields as a JSON object (optional).
    pub fields: Option<Value>,
    /// Revision log message describing the change (optional).
    pub log: Option<String>,
}

/// `item_delete`'s output.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ItemDeleteOutput {
    pub deleted: bool,
    pub id: Uuid,
}

pub(super) fn definitions() -> Vec<ToolDef> {
    vec![list(), get(), create(), update(), delete()]
}

fn list() -> ToolDef {
    ToolDef::builder::<ItemListInput, Page<ItemSummary>>(
        "item_list",
        "List items",
        "List content items with optional filtering by content type, status, and author. \
         Returns paginated results with item ID, title, type, status, and timestamps.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, input: ItemListInput| async move {
        let window = window(input.page, input.per_page, input.limit, input.offset);
        let author_id = input.author_id.as_deref().map(parse_uuid).transpose()?;

        // Non-admin callers can only see published items, exactly as the
        // JSON API and the hand-written MCP tool this replaces did: a
        // request for unpublished (status=0) or all (status=None) is forced
        // to published-only.
        let status = if ctx.principal.is_admin() {
            input.status
        } else {
            Some(input.status.unwrap_or(1).max(1))
        };

        let (items, total) = ctx
            .state
            .items()
            .list_filtered(
                input.content_type.as_deref(),
                status,
                author_id,
                window.per_page,
                window.offset,
            )
            .await?;

        let page_size = usize::try_from(window.per_page).unwrap_or(0);
        let visible = ctx
            .state
            .items()
            .filter_page_for_view(items, &ctx.principal, "view", page_size)
            .await;

        Ok(Page::new(
            visible.iter().map(ItemSummary::from).collect(),
            u64::try_from(total).unwrap_or(0),
            window,
        ))
    })
    .build()
}

fn get() -> ToolDef {
    ToolDef::builder::<ItemIdInput, ItemOutput>(
        "item_get",
        "Get an item",
        "Get a single content item by its UUID. Returns the full item including title, type, \
         status, author, timestamps, and all dynamic fields.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, input: ItemIdInput| async move {
        let id = parse_uuid(&input.id)?;
        // Access denied and missing both answer "access denied" (mapped by
        // the invoker to NotFound), so a caller cannot tell an item they may
        // not see from one that does not exist.
        let item = ctx
            .state
            .items()
            .load_for_view_filtered(id, &ctx.principal, "view")
            .await?
            .ok_or_else(|| anyhow::anyhow!("access denied"))?;
        Ok(ItemOutput::from(item))
    })
    .build()
}

fn create() -> ToolDef {
    ToolDef::builder::<ItemCreateInput, ItemOutput>(
        "item_create",
        "Create an item",
        "Create a new content item. Requires specifying the content type and title. Dynamic \
         fields depend on the content type schema. Returns the created item.",
    )
    .effect(Effect::Write)
    .permission("create content")
    .execute(|ctx, input: ItemCreateInput| async move {
        if input.title.len() > MAX_TITLE_LENGTH {
            anyhow::bail!("title exceeds maximum length of {MAX_TITLE_LENGTH} characters");
        }
        if ctx.state.content_types().get(&input.content_type).is_none() {
            anyhow::bail!("unknown content type: {}", input.content_type);
        }
        let create_input = CreateItem {
            item_type: input.content_type,
            title: input.title,
            author_id: ctx.principal.id,
            status: input.status,
            promote: None,
            sticky: None,
            fields: input.fields,
            // The default stage, as for every other caller: naming Live here
            // would be a move from the default, which a non-administrator
            // may not make.
            stage_id: None,
            language: None,
            log: Some("Created via the tool registry".to_string()),
        };
        // `ItemService::create` runs the field and publish gates itself, so
        // this tool cannot drift from the HTTP write path.
        let item = ctx
            .state
            .items()
            .create(create_input, &ctx.principal)
            .await?;
        Ok(ItemOutput::from(item))
    })
    .describe(|_ctx, input: ItemCreateInput| async move {
        let summary = format!(
            "Create a new {} titled \"{}\"",
            input.content_type, input.title
        );
        Ok(Description {
            summary,
            details: serde_json::json!({
                "content_type": input.content_type,
                "title": input.title,
                "status": input.status,
            }),
        })
    })
    .build()
}

fn update() -> ToolDef {
    ToolDef::builder::<ItemUpdateInput, ItemOutput>(
        "item_update",
        "Update an item",
        "Update an existing content item by UUID. All fields are optional — only provided \
         fields will be changed. Returns the updated item.",
    )
    .effect(Effect::Write)
    .permission("access content")
    .execute(|ctx, input: ItemUpdateInput| async move {
        if let Some(title) = &input.title
            && title.len() > MAX_TITLE_LENGTH
        {
            anyhow::bail!("title exceeds maximum length of {MAX_TITLE_LENGTH} characters");
        }
        let id = parse_uuid(&input.id)?;
        let update_input = UpdateItem {
            author_id: None,
            created: None,
            stage_id: None,
            title: input.title,
            status: input.status,
            promote: None,
            sticky: None,
            fields: input.fields,
            log: input
                .log
                .or_else(|| Some("Updated via the tool registry".to_string())),
        };
        // `ItemService::update` checks edit access via `check_access`
        // (`tap_item_access` + role fallback); denial and "missing" both
        // bail!("access denied"), mapped by the invoker to NotFound.
        let item = ctx
            .state
            .items()
            .update(id, update_input, &ctx.principal)
            .await?
            .ok_or_else(|| anyhow::anyhow!("access denied"))?;
        Ok(ItemOutput::from(item))
    })
    .describe(|_ctx, input: ItemUpdateInput| async move {
        Ok(Description {
            summary: format!("Update item {}", input.id),
            details: serde_json::json!({
                "id": input.id,
                "title": input.title,
                "status": input.status,
            }),
        })
    })
    .build()
}

fn delete() -> ToolDef {
    ToolDef::builder::<ItemIdInput, ItemDeleteOutput>(
        "item_delete",
        "Delete an item",
        "Delete a content item by UUID. This is permanent and cannot be undone.",
    )
    .effect(Effect::Destructive)
    .permission("access content")
    .execute(|ctx, input: ItemIdInput| async move {
        let id = parse_uuid(&input.id)?;
        let deleted = ctx.state.items().delete(id, &ctx.principal).await?;
        if !deleted {
            anyhow::bail!("access denied");
        }
        Ok(ItemDeleteOutput { deleted: true, id })
    })
    .describe(|_ctx, input: ItemIdInput| async move {
        Ok(Description {
            summary: format!("Permanently delete item {}", input.id),
            details: serde_json::json!({"id": input.id}),
        })
    })
    .build()
}
