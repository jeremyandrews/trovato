//! The tile tools (BG151): list, read, add, change and delete a tile.
//!
//! Each acts on the tiles of where it is called. On the network host and on a
//! single site those are the network's, for a holder of `administer site`; on
//! a site's own host they are that site's own, for a holder of `administer
//! site tiles`. None has an input that names a site, and a tile of anywhere
//! else is no tile at all, whatever its id.
//!
//! What they check and write is [`crate::services::tile_edit`]. The tile
//! screens (`routes::tile_admin`) save through these tools.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::builtin::internal;
use super::definition::{Description, Effect, Tool, ToolContext};
use super::error::ToolError;
use super::registry::{Registry, RegistryError};
use crate::models::tile::Tile;
use crate::services::tile_edit::{
    self, ADMINISTER_SITE_TILES, Problem, SaveError, TileFields, text_is_kept,
};

/// The name of the list.
pub const TILE_LIST: &str = "tile_list";
/// The name of the read of one tile.
pub const TILE_GET: &str = "tile_get";
/// The name of the add.
pub const TILE_CREATE: &str = "tile_create";
/// The name of the change.
pub const TILE_UPDATE: &str = "tile_update";
/// The name of the delete.
pub const TILE_DELETE: &str = "tile_delete";

const ADMINISTER_SITE: &str = "administer site";

/// Register the tile tools.
pub(super) fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry.register(tile_list())?;
    registry.register(tile_get())?;
    registry.register(tile_create())?;
    registry.register(tile_update())?;
    registry.register(tile_delete())?;
    Ok(())
}

fn no_tile() -> ToolError {
    ToolError::not_found("no such tile")
}

/// The refusal of a change with something wrong with it. More than one
/// problem is one `pointer (code): message` segment each, as the item field
/// check answers.
fn refused(problems: &[Problem]) -> ToolError {
    let message = |problem: &Problem| problem.message.text(None, "en");
    match problems {
        [] => ToolError::invalid("", "nothing to save"),
        [only] => ToolError::invalid(format!("/{}", only.field), message(only)),
        [first, ..] => ToolError::invalid(
            format!("/{}", first.field),
            problems
                .iter()
                .map(|problem| format!("/{} (invalid): {}", problem.field, message(problem)))
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

fn save_error(error: SaveError) -> ToolError {
    match error {
        SaveError::Invalid(problems) => refused(&problems),
        SaveError::NotFound => no_tile(),
        SaveError::Busy => ToolError::conflict("the tile is being changed; try again", None),
        SaveError::Failed(e) => internal(e),
    }
}

/// The tile `id` of here.
async fn find(ctx: &ToolContext, id: Uuid) -> Result<Tile, ToolError> {
    Tile::find_by_id(ctx.state.db(), id)
        .await
        .map_err(internal)?
        .ok_or_else(no_tile)
}

/// One tile.
#[derive(Debug, Serialize, JsonSchema)]
struct TileOutput {
    /// The tile's id.
    id: Uuid,
    /// The name its HTML id is made of; it never changes.
    machine_name: String,
    /// The name people see.
    label: String,
    /// The region it is placed in.
    region: String,
    /// What kind of tile it is.
    tile_type: String,
    /// The settings of its type, as stored.
    config: Value,
    /// Who sees it and on which pages, as stored.
    visibility: Value,
    /// Its place in the region: a lower weight comes first.
    weight: i32,
    /// Whether it is shown.
    active: bool,
    /// True when its text format is one the caller may not use: its body,
    /// format and type cannot be changed by them.
    text_is_kept: bool,
}

impl TileOutput {
    fn of(ctx: &ToolContext, tile: Tile) -> Self {
        Self {
            text_is_kept: text_is_kept(&ctx.user, &tile),
            id: tile.id,
            machine_name: tile.machine_name,
            label: tile.label,
            region: tile.region,
            tile_type: tile.tile_type,
            config: tile.config,
            visibility: tile.visibility,
            weight: tile.weight,
            active: tile.status == 1,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListInput {}

/// Something a tile may name: its machine name, and what people call it.
#[derive(Debug, Serialize, JsonSchema)]
struct Choice {
    /// What a tile stores.
    value: String,
    /// What people read.
    label: String,
}

fn choices(pairs: impl IntoIterator<Item = (String, String)>) -> Vec<Choice> {
    pairs
        .into_iter()
        .map(|(value, label)| Choice { value, label })
        .collect()
}

#[derive(Debug, Serialize, JsonSchema)]
struct ListOutput {
    /// The tiles, by region and then weight.
    tiles: Vec<TileOutput>,
    /// The regions the site's theme declares.
    regions: Vec<Choice>,
    /// The tile types that can be chosen.
    tile_types: Vec<Choice>,
    /// The text formats the caller may use.
    formats: Vec<Choice>,
    /// The gathers a gather_query tile can list.
    gathers: Vec<Choice>,
    /// The menus a menu tile can show.
    menus: Vec<String>,
    /// The content types a tile can be limited to.
    item_types: Vec<Choice>,
}

fn tile_list() -> Tool {
    Tool::new(
        TILE_LIST,
        "List the tiles",
        "Every tile of this site by region, active or not, with its type, settings, visibility \
         and weight, and what a tile can be given here: the theme's regions, the tile types, the \
         text formats the caller may use, the gathers, the menus and the content types.",
        Effect::Read,
        ADMINISTER_SITE,
        |ctx: ToolContext, _input: ListInput| async move {
            let state = &ctx.state;
            let tiles = Tile::list_all(state.db()).await.map_err(internal)?;
            let named = |(value, label): (&str, &str)| (value.to_string(), label.to_string());
            Ok(ListOutput {
                regions: choices(
                    state
                        .theme()
                        .front_regions(tile_edit::tenant_here())
                        .into_iter()
                        .map(|region| (region.name, region.label)),
                ),
                tile_types: choices(tile_edit::tile_types(state).await.into_iter().map(named)),
                formats: choices(tile_edit::formats(&ctx.user)),
                gathers: choices(tile_edit::gathers(state)),
                menus: tile_edit::menus(state).await.map_err(internal)?,
                item_types: choices(tile_edit::content_types(state)),
                tiles: tiles
                    .into_iter()
                    .map(|tile| TileOutput::of(&ctx, tile))
                    .collect(),
            })
        },
    )
    .on_a_site(ADMINISTER_SITE_TILES)
}

#[derive(Debug, Deserialize, JsonSchema)]
struct IdInput {
    /// The tile's id.
    id: Uuid,
}

fn tile_get() -> Tool {
    Tool::new(
        TILE_GET,
        "Read a tile",
        "One tile of this site: its label, region, type, settings, visibility, weight and whether \
         it is shown.",
        Effect::Read,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: IdInput| async move {
            let tile = find(&ctx, input.id).await?;
            Ok(TileOutput::of(&ctx, tile))
        },
    )
    .on_a_site(ADMINISTER_SITE_TILES)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct CreateInput {
    /// The tile's machine name: lowercase letters, digits and underscores,
    /// used by no other tile of this site. It never changes.
    machine_name: String,
    #[serde(flatten)]
    fields: TileFields,
}

fn tile_create() -> Tool {
    Tool::new(
        TILE_CREATE,
        "Add a tile",
        "Add a tile to a region of this site's pages. The machine name, label, region and type \
         are required, and a gather_query tile needs a query_id. A setting belongs to one type \
         and is refused on another. The tile shows on the next page read, unless active is \
         false.",
        Effect::Write,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: CreateInput| async move {
            let tile = tile_edit::create(&ctx.state, &ctx.user, &input.machine_name, &input.fields)
                .await
                .map_err(save_error)?;
            Ok(TileOutput::of(&ctx, tile))
        },
    )
    .on_a_site(ADMINISTER_SITE_TILES)
    .with_describe(|ctx: ToolContext, input: CreateInput| async move {
        // A change that could only be refused never waits for a reviewer.
        let problems =
            tile_edit::create_problems(&ctx.state, &ctx.user, &input.machine_name, &input.fields)
                .await
                .map_err(internal)?;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        Ok(Description {
            summary: format!(
                "Add the tile \"{}\" to the region {}.",
                input.fields.label.as_deref().unwrap_or_default().trim(),
                input.fields.region.as_deref().unwrap_or_default(),
            ),
            details: serde_json::to_value(&input).map_err(ToolError::internal)?,
        })
    })
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct UpdateInput {
    /// The tile's id.
    id: Uuid,
    #[serde(flatten)]
    fields: TileFields,
}

fn tile_update() -> Tool {
    Tool::new(
        TILE_UPDATE,
        "Change a tile",
        "Change a tile of this site: move it to another region, reorder it, hide it with active \
         false, or change what it shows and to whom. A field left out stays as it is, and so does \
         every setting this tool has no field for. Changing the type starts its settings afresh. \
         The body, format and type of a tile whose text format the caller may not use cannot be \
         changed.",
        Effect::Write,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: UpdateInput| async move {
            let tile = tile_edit::update(&ctx.state, &ctx.user, input.id, &input.fields)
                .await
                .map_err(save_error)?;
            Ok(TileOutput::of(&ctx, tile))
        },
    )
    .idempotent(true)
    .on_a_site(ADMINISTER_SITE_TILES)
    .with_describe(|ctx: ToolContext, input: UpdateInput| async move {
        let tile = find(&ctx, input.id).await?;
        let problems = tile_edit::update_problems(&ctx.state, &ctx.user, &tile, &input.fields)
            .await
            .map_err(internal)?;
        if !problems.is_empty() {
            return Err(refused(&problems));
        }
        let details = serde_json::to_value(&input).map_err(ToolError::internal)?;
        let changes: Vec<&str> = details
            .as_object()
            .into_iter()
            .flat_map(|fields| fields.keys())
            .map(String::as_str)
            .filter(|field| *field != "id")
            .collect();
        Ok(Description {
            summary: if changes.is_empty() {
                format!("Change nothing in the tile \"{}\".", tile.label)
            } else {
                format!(
                    "Change the tile \"{}\": {}.",
                    tile.label,
                    changes.join(", ")
                )
            },
            details,
        })
    })
}

#[derive(Debug, Serialize, JsonSchema)]
struct DeleteOutput {
    /// The id of the tile that is gone.
    id: Uuid,
}

fn tile_delete() -> Tool {
    Tool::new(
        TILE_DELETE,
        "Delete a tile",
        "Delete a tile of this site. A tile the site's theme placed does not come back when the \
         theme is saved again. To hide a tile and keep it, change it to active false instead.",
        Effect::Destructive,
        ADMINISTER_SITE,
        |ctx: ToolContext, input: IdInput| async move {
            if !tile_edit::delete(&ctx.state, &ctx.user, input.id)
                .await
                .map_err(internal)?
            {
                return Err(no_tile());
            }
            Ok(DeleteOutput { id: input.id })
        },
    )
    .on_a_site(ADMINISTER_SITE_TILES)
    .with_describe(|ctx: ToolContext, input: IdInput| async move {
        let tile = find(&ctx, input.id).await?;
        Ok(Description {
            summary: format!(
                "Delete the tile \"{}\" from the region {}.",
                tile.label, tile.region
            ),
            details: serde_json::json!({
                "id": tile.id,
                "machine_name": tile.machine_name,
            }),
        })
    })
}
