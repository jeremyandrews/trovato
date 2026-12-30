//! Placing tiles (BG15 part 14): adding, changing and deleting a placement of
//! a tile item, checked in one place.
//!
//! A placement is its site's: it is written where the request is, by whoever
//! may open the tile screens there
//! ([`crate::services::tile_edit::permission_here`]), and a placement or a
//! tile of anywhere else is none at all.
//!
//! What is checked is what the site has now, and a value the placement holds
//! already is never refused, so a role deleted later stands in the way of no
//! other change. Every write is recorded in the audit log and purges the
//! site's pages from the edge cache, as a write of a tile does.

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::i18n::UiMessage;
use crate::models::tile_conditions::GivenConditions;
use crate::models::tile_placement::{CreatePlacement, MAX_PER_THEME, Placement, UpdatePlacement};
use crate::routes::helpers::is_valid_machine_name;
use crate::services::audit::AuditTrail;
use crate::services::people::site;
use crate::services::tile_edit::{Problem, permission_here};
use crate::tap::UserContext;
use crate::tenant_scope::write_tenant;
use crate::theme::{default_tiles, regions, registry};

/// The longest machine name `tile_placement` holds, the longest of a tile.
const MACHINE_NAME_MAX: usize = 128;

/// Why a placement was not written. Nothing is stored then.
#[derive(Debug)]
pub enum PlacementError {
    /// Who asked may not place tiles here.
    Denied,
    /// Values were refused, each under its field's or condition's name.
    Invalid(Vec<Problem>),
    /// There is no such placement here.
    NotFound,
    /// The database failed.
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for PlacementError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<sqlx::Error> for PlacementError {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(error.into())
    }
}

/// Service for the placements of tile items.
#[derive(Clone)]
pub struct TilePlacementService {
    db: PgPool,
    audit: AuditTrail,
}

impl TilePlacementService {
    /// Create the service.
    pub fn new(db: PgPool, audit: AuditTrail) -> Self {
        Self { db, audit }
    }

    /// Every placement of the request's site, by theme, region and weight.
    /// Who may see them is the caller's to decide.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub async fn list(&self) -> anyhow::Result<Vec<Placement>> {
        Placement::list(&self.db).await
    }

    /// Place a tile item of the request's site.
    ///
    /// # Errors
    ///
    /// [`PlacementError::Denied`] to who may not, and
    /// [`PlacementError::Invalid`] when a value is refused, the
    /// [`MAX_PER_THEME`] bound and a name already taken among them.
    pub async fn create(
        &self,
        user: &UserContext,
        input: &CreatePlacement,
    ) -> Result<Placement, PlacementError> {
        may_place(user)?;
        let mut problems = Vec::new();
        if !is_valid_machine_name(&input.machine_name) {
            problems.push(problem(
                "machine_name",
                UiMessage::new(
                    "The machine name must be lowercase letters, digits and underscores, starting with a letter.",
                ),
            ));
        } else if input.machine_name.len() > MACHINE_NAME_MAX {
            problems.push(problem(
                "machine_name",
                UiMessage::new("A machine name is at most {max} characters.")
                    .arg("max", MACHINE_NAME_MAX.to_string()),
            ));
        }
        check_place(Some(&input.theme), Some(&input.region), &mut problems);
        // Before the lock, which the site's other saves wait for.
        let given = GivenConditions::read(&input.conditions);
        let patterns = given.patterns();

        let mut tx = self.db.begin().await?;
        default_tiles::lock_names(&mut tx, write_tenant()).await?;
        check_tile(&mut tx, input.tile_id, &mut problems).await?;
        let (conditions, wrong) = given.check(&mut tx, site(), None).await?;
        problems.extend(wrong);
        check_room(&mut tx, &input.theme, &mut problems).await?;
        if !problems.is_empty() {
            return Err(PlacementError::Invalid(problems));
        }
        let placement = Placement {
            id: Uuid::now_v7(),
            machine_name: input.machine_name.clone(),
            tile_id: input.tile_id,
            theme: input.theme.clone(),
            region: input.region.clone(),
            weight: input.weight,
            active: input.active,
            conditions: Some(conditions),
        };
        if !placement.insert(&mut tx).await? {
            return Err(PlacementError::Invalid(vec![problem(
                "machine_name",
                UiMessage::new("A placement with the machine name '{name}' already exists.")
                    .arg("name", &input.machine_name),
            )]));
        }
        tx.commit().await?;
        patterns.keep();
        self.written("create", user, &placement).await;
        Ok(placement)
    }

    /// Change the placement `id` of the request's site.
    ///
    /// # Errors
    ///
    /// [`PlacementError::Denied`] to who may not, [`PlacementError::NotFound`]
    /// when there is none here, and [`PlacementError::Invalid`] when a value
    /// that is not the stored one is refused.
    pub async fn update(
        &self,
        user: &UserContext,
        id: Uuid,
        input: &UpdatePlacement,
    ) -> Result<Placement, PlacementError> {
        may_place(user)?;
        // Before the lock, which the site's other saves wait for.
        let given = input.conditions.as_ref().map(GivenConditions::read);
        let patterns = given.as_ref().map(GivenConditions::patterns);
        let mut tx = self.db.begin().await?;
        default_tiles::lock_names(&mut tx, write_tenant()).await?;
        // The tile before the placement, the order its deletion takes them in.
        let mut no_tile = Vec::new();
        if let Some(tile) = input.tile_id {
            check_tile(&mut tx, tile, &mut no_tile).await?;
        }
        let before = Placement::find_for_update(&mut tx, id)
            .await?
            .ok_or(PlacementError::NotFound)?;

        let mut problems = Vec::new();
        let mut after = before.clone();
        if let Some(tile) = input.tile_id.filter(|tile| *tile != before.tile_id) {
            problems.append(&mut no_tile);
            after.tile_id = tile;
        }
        let theme = input.theme.as_ref().filter(|t| **t != before.theme);
        let region = input.region.as_ref().filter(|r| **r != before.region);
        check_place(
            theme.map(String::as_str),
            region.map(String::as_str),
            &mut problems,
        );
        if let Some(theme) = theme {
            check_room(&mut tx, theme, &mut problems).await?;
            after.theme.clone_from(theme);
        }
        if let Some(region) = region {
            after.region.clone_from(region);
        }
        after.weight = input.weight.unwrap_or(before.weight);
        after.active = input.active.unwrap_or(before.active);
        if let Some(given) = given {
            let (conditions, wrong) = given
                .check(&mut tx, site(), before.conditions.as_ref())
                .await?;
            problems.extend(wrong);
            after.conditions = Some(conditions);
        }
        if !problems.is_empty() {
            return Err(PlacementError::Invalid(problems));
        }
        after.store(&mut tx).await?;
        tx.commit().await?;
        if let Some(patterns) = patterns {
            patterns.keep();
        }
        self.written("update", user, &after).await;
        Ok(after)
    }

    /// Delete the placement `id` of the request's site. The tile stays.
    ///
    /// # Errors
    ///
    /// [`PlacementError::Denied`] to who may not and
    /// [`PlacementError::NotFound`] when there is none here.
    pub async fn delete(&self, user: &UserContext, id: Uuid) -> Result<(), PlacementError> {
        may_place(user)?;
        let gone = Placement::delete(&self.db, id)
            .await?
            .ok_or(PlacementError::NotFound)?;
        self.written("delete", user, &gone).await;
        Ok(())
    }

    /// What follows every committed write.
    async fn written(&self, action: &str, user: &UserContext, placement: &Placement) {
        crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
        self.audit
            .record(
                action,
                "tile_placement",
                placement.id,
                Some(user.id),
                serde_json::json!({
                    "machine_name": placement.machine_name,
                    "tile": placement.tile_id,
                    "theme": placement.theme,
                    "region": placement.region,
                }),
            )
            .await;
    }
}

fn may_place(user: &UserContext) -> Result<(), PlacementError> {
    if user.can(permission_here()) {
        Ok(())
    } else {
        Err(PlacementError::Denied)
    }
}

fn problem(field: &'static str, message: UiMessage) -> Problem {
    Problem { field, message }
}

/// A new theme and region are well formed names. Whether the site has them now
/// is not asked: a placement outlives a theme switch.
fn check_place(theme: Option<&str>, region: Option<&str>, problems: &mut Vec<Problem>) {
    if theme.is_some_and(|t| !t.is_empty() && t != registry::STOCK && !registry::is_machine_name(t))
    {
        problems.push(problem(
            "theme",
            UiMessage::new("The theme must be a theme's machine name, or empty for every theme."),
        ));
    }
    if region.is_some_and(|r| !regions::is_region_name(r)) {
        problems.push(problem(
            "region",
            UiMessage::new("The region must be a region's machine name."),
        ));
    }
}

/// `tile` is a tile item of the request's site, held as it is until the
/// transaction ends. The database asks the same
/// (`tile_placement_of_its_site`).
async fn check_tile(
    conn: &mut PgConnection,
    tile: Uuid,
    problems: &mut Vec<Problem>,
) -> sqlx::Result<()> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM item WHERE id = $1 AND tenant_id = $2 AND kind = $3 FOR SHARE",
    )
    .bind(tile)
    .bind(write_tenant())
    .bind(crate::content::kind::TILE_CODE)
    .fetch_optional(conn)
    .await?;
    if found.is_none() {
        problems.push(problem(
            "tile_id",
            UiMessage::new("Choose one of this site's tiles."),
        ));
    }
    Ok(())
}

/// The site has room for one placement more for `theme`. Asked under the lock
/// every save takes, so two at once cannot both take the last place.
async fn check_room(
    conn: &mut PgConnection,
    theme: &str,
    problems: &mut Vec<Problem>,
) -> anyhow::Result<()> {
    if Placement::count_for(conn, theme).await? >= MAX_PER_THEME {
        problems.push(problem(
            "theme",
            UiMessage::new("A site may have at most {max} placements for one theme.")
                .arg("max", MAX_PER_THEME.to_string()),
        ));
    }
    Ok(())
}
