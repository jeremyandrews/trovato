//! Tiles, with the ids and dates the file gives.
//!
//! Checked as the tile form checks one: a machine name of the form's shape
//! and free on the live stage, a type the kernel renders, a custom HTML body
//! in a text format the site has (with `--as`, one that user may use), and a visibility
//! whose `audience` is one the form offers. Tiles are on the live stage,
//! where the form makes them.

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use super::record::TileRecord;
use super::{Outcome, Run, SiteTable, refuse_other_site, require_flag, require_id, require_order};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::tile::{Tile, switcher_languages};
use crate::models::tile_store::{self, TileRow};
use crate::routes::helpers::is_valid_machine_name;
use crate::services::tile_edit::{AUDIENCE_VALUES, TILE_TYPES};

/// Import one `tile` record.
pub(crate) async fn import_tile(run: &mut Run<'_>, r: TileRecord) -> Result<Outcome> {
    require_id(r.id, "id")?;
    require_order(r.created, r.changed)?;
    if !is_valid_machine_name(&r.machine_name) {
        anyhow::bail!(
            "machine_name '{}' must start with a lowercase letter and hold only lowercase \
             letters, digits and underscores",
            r.machine_name
        );
    }
    if r.label.trim().is_empty() || r.region.trim().is_empty() {
        anyhow::bail!("label and region are required");
    }
    let tile_type = r
        .tile_type
        .clone()
        .unwrap_or_else(|| "custom_html".to_string());
    let known = TILE_TYPES.map(|(name, _)| name);
    if !known.contains(&tile_type.as_str()) {
        anyhow::bail!("tile_type '{tile_type}' is not one of {}", known.join(", "));
    }
    let config = r
        .config
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    if !config.is_object() {
        anyhow::bail!("config must be a JSON object");
    }
    if tile_type == "custom_html" {
        if config.get("body").is_some_and(|b| !b.is_string()) {
            anyhow::bail!("config.body must be a string");
        }
        let format = config
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("filtered_html");
        super::require_format(run, format)?;
    }
    if tile_type == "language_switcher" {
        switcher_languages(&config).map_err(|message| anyhow::anyhow!("config.{message}"))?;
    }
    if tile_type == "section_menu" {
        crate::models::tile::section_menu_settings(&config)
            .map_err(|message| anyhow::anyhow!("config: {message}"))?;
    }
    let visibility = r
        .visibility
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    if !visibility.is_object() {
        anyhow::bail!("visibility must be a JSON object");
    }
    if let Some(audience) = visibility.get("audience")
        && !audience
            .as_str()
            .is_some_and(|a| AUDIENCE_VALUES.contains(&a))
    {
        anyhow::bail!(
            "visibility.audience must be one of {}",
            AUDIENCE_VALUES.join(", ")
        );
    }
    let status = r.status.unwrap_or(1);
    require_flag(status, "status")?;

    let wanted = Tile {
        id: r.id,
        machine_name: r.machine_name.clone(),
        label: r.label.clone(),
        region: r.region.clone(),
        tile_type,
        config,
        visibility,
        weight: r.weight.unwrap_or(0),
        status: i32::from(status),
        plugin: crate::plugin::names::CORE.to_string(),
        stage_id: LIVE_STAGE_ID,
        created: r.created,
        changed: r.changed,
        fields: None,
        placed: None,
    };
    let stored = tile_store::lock(&mut run.tx, r.id, Some(run.tenant))
        .await?
        .map(|(stored, _)| stored);
    if stored.is_none() {
        refuse_other_site(run, SiteTable::Tile, r.id).await?;
    }
    let (row, notes) = TileRow::of(&mut run.tx, &wanted, run.tenant, stored.as_ref()).await?;
    if stored
        .as_ref()
        .is_some_and(|stored| TileRow::stored(stored, run.tenant).as_ref() == Some(&row))
    {
        return Ok(Outcome::Unchanged);
    }
    // A new name is one no site's tile has; one another site holds is refused
    // without naming that site's tile. A tile keeping its name may share it: a
    // theme places a tile of the same name on every site using it.
    let keeps_name = stored
        .as_ref()
        .is_some_and(|tile| tile.machine_name == wanted.machine_name);
    let holder: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, tenant_id FROM tile_placement WHERE machine_name = $1 AND id <> $2 \
         AND (tenant_id = $3 OR NOT $4) LIMIT 1",
    )
    .bind(&wanted.machine_name)
    .bind(r.id)
    .bind(run.tenant)
    .bind(keeps_name)
    .fetch_optional(&mut *run.tx)
    .await
    .context("failed to look up the machine name")?;
    match holder {
        Some((_, tenant)) if tenant != run.tenant => anyhow::bail!(
            "machine_name '{}' belongs to another site",
            wanted.machine_name
        ),
        Some((holder, _)) => anyhow::bail!(
            "machine_name '{}' is already tile {holder}",
            wanted.machine_name
        ),
        None => {}
    }

    let outcome = match &stored {
        Some(stored) => {
            row.store(&mut run.tx, stored).await?;
            Outcome::Updated
        }
        None => {
            row.insert(&mut run.tx).await?;
            Outcome::Created
        }
    };
    run.warnings.extend(
        notes
            .iter()
            .map(|note| format!("tile {} ({}): {note}", row.machine_name, row.id)),
    );
    Ok(outcome)
}

/// Import one `delete` record naming a tile: remove it, as
/// `TileService::delete` (the admin delete link) does. An id that is not a
/// stored tile is unchanged, so a rerun is idempotent.
pub(crate) async fn delete_tile(run: &mut Run<'_>, id: Uuid) -> Result<Outcome> {
    require_id(id, "id")?;
    let gone = tile_store::delete(&mut run.tx, &[id], Some(run.tenant)).await?;
    if gone.is_empty() {
        refuse_other_site(run, SiteTable::Tile, id).await?;
        return Ok(Outcome::Unchanged);
    }
    Ok(Outcome::Deleted)
}
