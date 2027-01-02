//! Stage model and CRUD operations.
//!
//! Stages represent publishing workflow states, stored as category tags
//! in the `category_tag` table with stage-specific metadata in `stage_config`. Live is one stage
//! for every site; any other is the stage of one site, which its tag names. A stage of another
//! site than the main one has its name and its default mark in `site_stage`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cache::generation::{CacheKind, bump};
use crate::gather::category_service::bump_site;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::routes::helpers::is_valid_machine_name;
use crate::tenant_scope::write_tenant;

/// Deterministic UUID for the "live" stage tag, matching the migration seed.
///
/// This is a synthetic UUIDv7 with valid version (7) and variant (RFC 4122)
/// bits, but its timestamp and random portions are near-zero. It will sort
/// **before** every real `Uuid::now_v7()` value, which is intentional — the
/// live stage is the earliest-created stage in any deployment.
///
/// Hex: `0193a5a0-0000-7000-8000-000000000001`
pub const LIVE_STAGE_ID: Uuid = Uuid::from_bytes([
    0x01, 0x93, 0xa5, 0xa0, 0x00, 0x00, 0x70, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
]);

/// The machine name of Live, which no stage of a site may have: the access rules know Live
/// by it.
const LIVE_NAME: &str = "live";

/// Stage visibility level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StageVisibility {
    /// Only visible to editors with stage access.
    Internal,
    /// Visible to all visitors (the live/published stage).
    Public,
    /// Accessible only via direct URL, not in listings.
    Accessible,
}

impl StageVisibility {
    /// Return the string representation stored in the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Public => "public",
            Self::Accessible => "accessible",
        }
    }
}

impl std::str::FromStr for StageVisibility {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "internal" => Ok(Self::Internal),
            "public" => Ok(Self::Public),
            "accessible" => Ok(Self::Accessible),
            _ => Err(anyhow::anyhow!(
                "invalid stage visibility: {s:?} (expected internal, public, or accessible)"
            )),
        }
    }
}

impl From<&str> for StageVisibility {
    /// Parse a visibility string, defaulting to `Internal` for unrecognized
    /// values. Prefer [`std::str::FromStr`] when you want errors on bad input.
    fn from(s: &str) -> Self {
        match s {
            "public" => Self::Public,
            "accessible" => Self::Accessible,
            other => {
                if other != "internal" {
                    tracing::warn!(
                        visibility = other,
                        "unrecognized stage visibility, defaulting to internal"
                    );
                }
                Self::Internal
            }
        }
    }
}

impl std::fmt::Display for StageVisibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stage record, joined from `category_tag` + `stage_config`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stage {
    /// Tag UUID (category_tag.id).
    pub id: Uuid,

    /// Human-readable label (category_tag.label).
    pub label: String,

    /// Optional description (category_tag.description).
    pub description: Option<String>,

    /// Machine-readable identifier, unique on its site.
    pub machine_name: String,

    /// Visibility level (stage_config.visibility).
    pub visibility: StageVisibility,

    /// Whether new content of the site in scope lands here when nothing names a stage.
    pub is_default: bool,

    /// Whether the upgrade that gave each site its own stages copied this one from a stage
    /// every site had.
    #[serde(skip)]
    pub copied: bool,

    /// Sort weight (category_tag.weight).
    pub weight: i16,

    /// Unix timestamp when created (category_tag.created).
    #[serde(default = "crate::models::unix_now")]
    pub created: i64,

    /// Unix timestamp when last changed (category_tag.changed).
    #[serde(default = "crate::models::unix_now")]
    pub changed: i64,
}

/// Row type for reading Stage from DB (visibility stored as VARCHAR).
#[derive(sqlx::FromRow)]
struct StageRow {
    id: Uuid,
    label: String,
    description: Option<String>,
    machine_name: String,
    visibility: String,
    is_default: bool,
    copied: bool,
    weight: i16,
    created: i64,
    changed: i64,
}

impl From<StageRow> for Stage {
    fn from(row: StageRow) -> Self {
        Self {
            id: row.id,
            label: row.label,
            description: row.description,
            machine_name: row.machine_name,
            visibility: StageVisibility::from(row.visibility.as_str()),
            is_default: row.is_default,
            copied: row.copied,
            weight: row.weight,
            created: row.created,
            changed: row.changed,
        }
    }
}

/// Input for creating a new stage.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateStage {
    /// Human-readable label.
    pub label: String,
    /// Machine name (e.g., "draft", "review").
    pub machine_name: String,
    /// Optional description.
    pub description: Option<String>,
    /// Visibility level (defaults to "internal").
    pub visibility: Option<String>,
    /// Whether this is the default stage (defaults to false).
    pub is_default: Option<bool>,
    /// Sort weight (defaults to 0).
    pub weight: Option<i16>,
}

/// What still references a stage, table by table.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct StageReferences {
    /// Content items.
    pub items: i64,
    /// URL aliases.
    pub url_aliases: i64,
    /// Menu links.
    pub menu_links: i64,
    /// Tiles.
    pub tiles: i64,
    /// Pending revisions of items on other stages (B441): an edit in this
    /// stage not yet published.
    pub revisions: i64,
}

impl StageReferences {
    /// Total across every table.
    pub fn total(&self) -> i64 {
        self.items + self.url_aliases + self.menu_links + self.tiles + self.revisions
    }

    /// A human-readable list of the non-zero counts.
    ///
    /// "3 items and 1 menu link" rather than "4 things", because the operator has
    /// to go and find them.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        for (count, singular, plural) in [
            (self.items, "item", "items"),
            (self.url_aliases, "URL alias", "URL aliases"),
            (self.menu_links, "menu link", "menu links"),
            (self.tiles, "tile", "tiles"),
            (self.revisions, "item revision", "item revisions"),
        ] {
            if count > 0 {
                let noun = if count == 1 { singular } else { plural };
                parts.push(format!("{count} {noun}"));
            }
        }
        match parts.len() {
            0 => "nothing".to_string(),
            1 => parts.remove(0),
            _ => {
                let last = parts.pop().unwrap_or_default();
                format!("{} and {last}", parts.join(", "))
            }
        }
    }
}

/// Fields an update may change. `None` leaves a field as it is.
///
/// `machine_name` is included because a stage's machine name is what config files
/// and workflow definitions refer to it by, so an editable label with a frozen
/// machine name would be a form that cannot fix a typo made at creation.
#[derive(Debug, Clone, Default)]
pub struct UpdateStage {
    /// Human-readable label.
    pub label: Option<String>,
    /// Machine name.
    pub machine_name: Option<String>,
    /// Description. `Some(None)` clears it.
    pub description: Option<Option<String>>,
    /// Visibility level.
    pub visibility: Option<String>,
    /// Whether this becomes the default stage. `Some(false)` is refused when this
    /// is the only default, because content has to land somewhere.
    pub is_default: Option<bool>,
    /// Sort weight.
    pub weight: Option<i16>,
}

/// A stage's columns as its site reads them: its own name (`site_stage.local_name`, never
/// the generated one `stage_config` keeps) and whether new content of the site lands on
/// it. `$1` is the site. Live is every site's. Ends in a condition to add to.
macro_rules! stage_of_site {
    ($more:literal) => {
        concat!(
            "SELECT ct.id, ct.label, ct.description, ct.weight, ct.created, ct.changed, \
             COALESCE(s.local_name, sc.machine_name)::text AS machine_name, sc.visibility, \
             ct.id = default_stage_of($1) AS is_default, s.copied_from IS NOT NULL AS copied \
             FROM category_tag ct JOIN stage_config sc ON sc.tag_id = ct.id \
             LEFT JOIN site_stage s ON s.tag_id = ct.id \
             WHERE ct.category_id = 'stages' \
               AND (ct.tenant_id = $1 OR ct.id = '0193a5a0-0000-7000-8000-000000000001')",
            $more
        )
    };
}

/// What a change of a stage is refused for, in words for the person who asked.
#[derive(Debug, thiserror::Error)]
pub enum StageRefused {
    /// Live belongs to every site, so only the main site changes it.
    #[error(
        "Live is shared by every site, so only the main site changes it. A site can make it \
         its default."
    )]
    LiveIsShared,
    /// Live is the one public stage.
    #[error("only Live is public: choose internal or accessible")]
    OnlyLiveIsPublic,
    /// `live` names Live alone.
    #[error("the name \"live\" is the Live stage's: choose another")]
    NamedLive,
}

/// The name `stage_config` keeps for a stage: the main site's own, and for another site's
/// one made from its id, since that column is unique over the install and the release
/// before sites had stages reads it. Nothing shows it.
fn stored_name(site: Uuid, id: Uuid, machine_name: &str) -> String {
    if site == DEFAULT_TENANT_ID {
        machine_name.to_string()
    } else {
        format!("s_{}", id.simple())
    }
}

/// Take the default mark off whichever stage of `site` has it, before another takes it:
/// one stage a site, which two partial unique indexes hold.
async fn clear_default(conn: &mut sqlx::PgConnection, site: Uuid) -> Result<()> {
    if site == DEFAULT_TENANT_ID {
        sqlx::query("UPDATE stage_config SET is_default = false WHERE is_default")
            .execute(conn)
            .await
    } else {
        sqlx::query("UPDATE site_stage SET is_default = false WHERE is_default AND tenant_id = $1")
            .bind(site)
            .execute(conn)
            .await
    }
    .context("failed to clear the previous default stage")?;
    Ok(())
}

/// A machine name a stage of `site` may have.
fn check_name(site: Uuid, machine_name: &str) -> Result<()> {
    if !is_valid_machine_name(machine_name) {
        anyhow::bail!(
            "invalid machine_name {machine_name:?}: must be lowercase alphanumeric with \
             underscores, starting with a letter"
        );
    }
    if site != DEFAULT_TENANT_ID && machine_name == LIVE_NAME {
        return Err(StageRefused::NamedLive.into());
    }
    Ok(())
}

/// The stages of items, by the item's id and its stage's: see [`Stage::of_items`].
pub type StagesOfItems = std::collections::HashMap<(Uuid, Uuid), (Stage, bool)>;

impl Stage {
    /// Create a new stage of the site in scope.
    ///
    /// Validates `machine_name` (lowercase alphanumeric + underscores, starts with letter)
    /// and `visibility` ("internal" or "accessible": Live is the one public stage).
    pub async fn create(pool: &PgPool, input: CreateStage) -> Result<Self> {
        Self::create_with_id(pool, Uuid::now_v7(), input).await
    }

    /// Create a new stage under a caller-supplied UUID.
    ///
    /// Config import needs this: a `stage.{uuid}.yml` file declares the stage's
    /// identity, and generating a fresh UUID instead would make the file's `id`
    /// a lie, break re-import (the second run would not find the stage and would
    /// try to create it again, colliding on `machine_name`), and make export not
    /// round-trip.
    pub async fn create_with_id(pool: &PgPool, id: Uuid, input: CreateStage) -> Result<Self> {
        let site = write_tenant();
        check_name(site, &input.machine_name)?;

        let now = chrono::Utc::now().timestamp();
        // Reject an unknown visibility rather than silently defaulting.
        let visibility: StageVisibility = input
            .visibility
            .as_deref()
            .unwrap_or("internal")
            .parse()
            .context("invalid visibility for new stage")?;
        if visibility == StageVisibility::Public && id != LIVE_STAGE_ID {
            return Err(StageRefused::OnlyLiveIsPublic.into());
        }
        let is_default = input.is_default.unwrap_or(false);
        let weight = input.weight.unwrap_or(0);

        let mut tx = pool.begin().await.context("failed to start transaction")?;

        // A site has its `stages` category from its making; one that lost it gets it back.
        if site != DEFAULT_TENANT_ID {
            sqlx::query(
                "INSERT INTO category (tenant_id, id, label, description, hierarchy, weight, \
                                       tag_type) \
                 SELECT $1, id, label, description, hierarchy, weight, tag_type FROM category \
                 WHERE tenant_id = $2 AND id = 'stages' ON CONFLICT DO NOTHING",
            )
            .bind(site)
            .bind(DEFAULT_TENANT_ID)
            .execute(&mut *tx)
            .await
            .context("failed to give the site its stages category")?;
        }

        sqlx::query(
            "INSERT INTO category_tag (id, category_id, label, description, weight, created, \
                                       changed, tenant_id) \
             VALUES ($1, 'stages', $2, $3, $4, $5, $5, $6)",
        )
        .bind(id)
        .bind(&input.label)
        .bind(&input.description)
        .bind(weight)
        .bind(now)
        .bind(site)
        .execute(&mut *tx)
        .await
        .context("failed to insert stage tag")?;

        if is_default {
            clear_default(&mut tx, site).await?;
        }

        sqlx::query(
            "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(stored_name(site, id, &input.machine_name))
        .bind(visibility.as_str())
        .bind(is_default && site == DEFAULT_TENANT_ID)
        .execute(&mut *tx)
        .await
        .context("failed to insert stage config")?;

        if site != DEFAULT_TENANT_ID {
            sqlx::query(
                "INSERT INTO site_stage (tag_id, tenant_id, local_name, is_default) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(site)
            .bind(&input.machine_name)
            .bind(is_default)
            .execute(&mut *tx)
            .await
            .context("failed to insert the site's stage")?;
        }

        tx.commit().await.context("failed to commit transaction")?;
        // A stage is a tag in the site's `stages` category.
        bump_site();
        crate::gather::term_taps::inserted_id(pool, id).await;

        Self::find_by_id(pool, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("failed to fetch created stage"))
    }

    /// The stage of the site in scope, or Live, with this UUID. Another site's is none.
    pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<Self>> {
        let row = sqlx::query_as::<_, StageRow>(stage_of_site!(" AND ct.id = $2"))
            .bind(write_tenant())
            .bind(id)
            .fetch_optional(pool)
            .await
            .context("failed to fetch stage by id")?;

        Ok(row.map(Stage::from))
    }

    /// The stage `stage` for the stored item `item`, and whether it is one the item may be
    /// on: Live, or a stage of the item's own site. The item's site is asked and not the
    /// one in scope, since work outside a request reads every site's items; an item that is
    /// not stored is the site's in scope.
    pub async fn of_item(pool: &PgPool, stage: Uuid, item: Uuid) -> Result<Option<(Self, bool)>> {
        Ok(Self::of_items(pool, &[(item, stage)])
            .await?
            .remove(&(item, stage)))
    }

    /// [`Self::of_item`] for each of `items` (an item's id and its stage's) in one
    /// statement, without those whose stage does not exist.
    pub async fn of_items(pool: &PgPool, items: &[(Uuid, Uuid)]) -> Result<StagesOfItems> {
        #[derive(sqlx::FromRow)]
        struct Row {
            item: Uuid,
            #[sqlx(flatten)]
            stage: StageRow,
            own: bool,
        }
        let (ids, stages): (Vec<Uuid>, Vec<Uuid>) = items.iter().copied().unzip();
        let rows = sqlx::query_as::<_, Row>(
            "WITH here AS MATERIALIZED \
                 (SELECT a.item, a.stage, COALESCE(i.tenant_id, $1) AS site \
                  FROM UNNEST($2::uuid[], $3::uuid[]) AS a(item, stage) \
                  LEFT JOIN item i ON i.id = a.item) \
             SELECT here.item, \
             ct.id, ct.label, ct.description, ct.weight, ct.created, ct.changed, \
             COALESCE(s.local_name, sc.machine_name)::text AS machine_name, sc.visibility, \
             ct.id = default_stage_of(here.site) AS is_default, \
             s.copied_from IS NOT NULL AS copied, \
             stage_is_open_to(ct.id, here.site) AS own \
             FROM here JOIN category_tag ct ON ct.id = here.stage \
             JOIN stage_config sc ON sc.tag_id = ct.id \
             LEFT JOIN site_stage s ON s.tag_id = ct.id \
             WHERE ct.category_id = 'stages'",
        )
        .bind(write_tenant())
        .bind(ids)
        .bind(stages)
        .fetch_all(pool)
        .await
        .context("failed to fetch items' stages")?;

        Ok(rows
            .into_iter()
            .map(|row| {
                let stage = Stage::from(row.stage);
                ((row.item, stage.id), (stage, row.own))
            })
            .collect())
    }

    /// The stage of the site in scope, or Live, with this machine name: the name the site
    /// gave it.
    pub async fn find_by_machine_name(pool: &PgPool, machine_name: &str) -> Result<Option<Self>> {
        let row = sqlx::query_as::<_, StageRow>(stage_of_site!(
            " AND COALESCE(s.local_name, sc.machine_name) = $2"
        ))
        .bind(write_tenant())
        .bind(machine_name)
        .fetch_optional(pool)
        .await
        .context("failed to fetch stage by machine name")?;

        Ok(row.map(Stage::from))
    }

    /// Which stages the site in scope has, by weight: Live and its own. What every screen,
    /// tool, rule and import asks.
    pub async fn list_all(db: impl sqlx::PgExecutor<'_>) -> Result<Vec<Self>> {
        let rows =
            sqlx::query_as::<_, StageRow>(stage_of_site!(" ORDER BY ct.weight ASC, ct.label ASC"))
                .bind(write_tenant())
                .fetch_all(db)
                .await
                .context("failed to list stages")?;

        Ok(rows.into_iter().map(Stage::from).collect())
    }

    /// Where new content of the site in scope lands when nothing names a stage: its
    /// default, or Live. A statement that stores an item asks the same database function
    /// itself, `default_stage_of`.
    pub async fn default_of_site(db: impl sqlx::PgExecutor<'_>) -> Result<Uuid> {
        sqlx::query_scalar("SELECT default_stage_of($1)")
            .bind(write_tenant())
            .fetch_one(db)
            .await
            .context("failed to read the default stage")
    }

    /// Apply an update to a stage of the site in scope.
    ///
    /// One transaction, because a stage is two rows and a half-applied edit is a
    /// stage whose label and visibility disagree about which stage it is.
    ///
    /// Four rules the form does not get to bypass, enforced here so the CLI and
    /// any future caller get them too:
    ///
    /// - **The Live stage stays public, and is the only public one.** `stage_config` has a
    ///   partial unique index on `visibility = 'public'`, and the render layer resolves
    ///   published content through it. Demoting it would take every site's published
    ///   content off the site.
    /// - **Live is every site's.** Another site than the main one can make it its own
    ///   default and change nothing of it.
    /// - **Exactly one default a site.** Setting `is_default` clears it on the site's other
    ///   stages in the same transaction, which is also what the partial unique indexes
    ///   require. Clearing the last one is refused: new content has to land somewhere.
    /// - **A machine name is a machine name.** Same rule as creation.
    ///
    /// # Errors
    ///
    /// Returns an error when a rule above is broken or the write fails. Returns
    /// `Ok(None)` when the site has no such stage.
    pub async fn update(pool: &PgPool, id: Uuid, input: UpdateStage) -> Result<Option<Self>> {
        let site = write_tenant();
        let Some(existing) = Self::find_by_id(pool, id).await? else {
            return Ok(None);
        };

        let visibility = match input.visibility.as_deref() {
            Some(raw) => {
                let parsed: StageVisibility =
                    raw.parse().context("invalid visibility for stage update")?;
                if id == LIVE_STAGE_ID && parsed != StageVisibility::Public {
                    anyhow::bail!(
                        "the live stage must stay public: published content is resolved through it"
                    );
                }
                if id != LIVE_STAGE_ID && parsed == StageVisibility::Public {
                    return Err(StageRefused::OnlyLiveIsPublic.into());
                }
                parsed
            }
            None => existing.visibility,
        };

        let is_default = input.is_default.unwrap_or(existing.is_default);
        if existing.is_default && !is_default {
            anyhow::bail!(
                "cannot clear the default stage: new content has to land somewhere, so make \
                 another stage the default instead"
            );
        }

        let label = input.label.unwrap_or_else(|| existing.label.clone());
        let machine_name = input
            .machine_name
            .unwrap_or_else(|| existing.machine_name.clone());
        let description = input
            .description
            .unwrap_or_else(|| existing.description.clone());
        let weight = input.weight.unwrap_or(existing.weight);
        let now = chrono::Utc::now().timestamp();

        if site != DEFAULT_TENANT_ID && id == LIVE_STAGE_ID {
            if label != existing.label
                || machine_name != existing.machine_name
                || description.as_deref().unwrap_or_default()
                    != existing.description.as_deref().unwrap_or_default()
                || weight != existing.weight
            {
                return Err(StageRefused::LiveIsShared.into());
            }
            // Live is the default of a site none of whose stages is marked.
            if is_default && !existing.is_default {
                let mut conn = pool
                    .acquire()
                    .await
                    .context("failed to reach the database")?;
                clear_default(&mut conn, site).await?;
                bump_site();
            }
            return Self::find_by_id(pool, id).await;
        }
        check_name(site, &machine_name)?;

        let mut tx = pool.begin().await.context("failed to start transaction")?;

        // Clear any other default first: the partial unique index would otherwise
        // reject the write, and "there is exactly one default" is the invariant
        // this is maintaining rather than a side effect.
        if is_default && !existing.is_default {
            clear_default(&mut tx, site).await?;
        }

        sqlx::query(
            "UPDATE category_tag SET label = $1, description = $2, weight = $3, changed = $4 \
             WHERE id = $5 AND category_id = 'stages' AND tenant_id = $6",
        )
        .bind(&label)
        .bind(&description)
        .bind(weight)
        .bind(now)
        .bind(id)
        .bind(site)
        .execute(&mut *tx)
        .await
        .context("failed to update stage tag")?;

        sqlx::query(
            "UPDATE stage_config SET machine_name = $1, visibility = $2, is_default = $3 \
             WHERE tag_id = $4",
        )
        .bind(stored_name(site, id, &machine_name))
        .bind(visibility.as_str())
        .bind(is_default && site == DEFAULT_TENANT_ID)
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to update stage config")?;

        if site != DEFAULT_TENANT_ID {
            sqlx::query("UPDATE site_stage SET local_name = $2, is_default = $3 WHERE tag_id = $1")
                .bind(id)
                .bind(&machine_name)
                .bind(is_default)
                .execute(&mut *tx)
                .await
                .context("failed to update the site's stage")?;
        }

        tx.commit().await.context("failed to commit transaction")?;
        if id == LIVE_STAGE_ID {
            // Every site's.
            bump(CacheKind::Categories);
        } else {
            bump_site();
        }
        crate::gather::term_taps::updated_id(pool, id).await;

        Self::find_by_id(pool, id).await
    }

    /// How much content references this stage, table by table.
    ///
    /// Returned rather than summed so a refusal can say where the content is. Every
    /// one of these columns is a `RESTRICT` foreign key, so without this the
    /// refusal is a raw constraint error naming a constraint instead of a count.
    /// Pending revisions are counted too: their pointers are `RESTRICT` like
    /// the rest, and a stage holding one keeps unpublished edits that a
    /// delete must not drop. A translation is on a stage only beside its
    /// original, which is counted. Live holds every site's content: what is counted there
    /// is the site in scope's own.
    pub async fn reference_counts(pool: &PgPool, id: Uuid) -> Result<StageReferences> {
        let of_site = crate::tenant_scope::sql_filter("tenant_id");
        // The only text spliced is the scope's own site id.
        let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT (SELECT COUNT(*) FROM item WHERE stage_id = $1 AND kind NOT IN (6, 7, 8){of_site}), \
                    (SELECT COUNT(*) FROM url_alias WHERE stage_id = $1{of_site}), \
                    (SELECT COUNT(*) FROM item WHERE stage_id = $1 AND kind = 7{of_site}), \
                    (SELECT COUNT(*) FROM item WHERE stage_id = $1 AND kind = 6{of_site}), \
                    (SELECT COUNT(*) FROM stage_item_revision WHERE stage_id = $1)"
        )))
        .bind(id)
        .fetch_one(pool)
        .await
        .context("failed to count what references a stage")?;

        Ok(StageReferences {
            items: counts.0,
            url_aliases: counts.1,
            menu_links: counts.2,
            tiles: counts.3,
            revisions: counts.4,
        })
    }

    /// Delete a stage of the site in scope. The public, default, and live stages cannot be
    /// deleted, and another site's stage is none.
    ///
    /// Also checks for content referencing this stage (items, aliases, menu links,
    /// tiles) and refuses deletion with a descriptive error if any exist.
    pub async fn delete(pool: &PgPool, id: Uuid) -> Result<bool> {
        if id == LIVE_STAGE_ID {
            anyhow::bail!("cannot delete the live stage");
        }
        let Some(stage) = Self::find_by_id(pool, id).await? else {
            return Ok(false);
        };
        if stage.visibility == StageVisibility::Public || stage.is_default {
            anyhow::bail!("cannot delete the public or default stage");
        }

        // Check for content referencing this stage, before the foreign key does it
        // with a message naming a constraint. Every one of these four columns is a
        // RESTRICT reference; counting only items, as this used to, meant a stage
        // holding a menu link or a tile was refused by Postgres instead.
        let references = Self::reference_counts(pool, id).await?;
        if references.total() > 0 {
            anyhow::bail!(
                "cannot delete stage: {} still reference it; move or delete them first",
                references.describe()
            );
        }

        // Delete from category_tag (cascades to stage_config via ON DELETE CASCADE)
        let result = sqlx::query(
            "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages' AND tenant_id = $2",
        )
        .bind(id)
        .bind(write_tenant())
        .execute(pool)
        .await
        .context("failed to delete stage")?;
        bump_site();
        if result.rows_affected() > 0 {
            crate::gather::term_taps::deleted(id).await;
        }

        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn refs(items: i64, url_aliases: i64, menu_links: i64, tiles: i64) -> StageReferences {
        StageReferences {
            items,
            url_aliases,
            menu_links,
            tiles,
            revisions: 0,
        }
    }

    /// The refusal message an operator reads names where the content is, and
    /// pluralizes, because "1 items" reads as a bug in the thing refusing.
    #[test]
    fn references_describe_only_the_non_zero_counts() {
        assert_eq!(refs(0, 0, 0, 0).describe(), "nothing");
        assert_eq!(refs(1, 0, 0, 0).describe(), "1 item");
        assert_eq!(refs(3, 0, 0, 0).describe(), "3 items");
        assert_eq!(refs(0, 0, 1, 0).describe(), "1 menu link");
        assert_eq!(refs(3, 0, 1, 0).describe(), "3 items and 1 menu link");
        assert_eq!(
            refs(2, 1, 1, 4).describe(),
            "2 items, 1 URL alias, 1 menu link and 4 tiles"
        );
    }

    /// The total is what decides whether a delete is refused at all, so it counts
    /// every table rather than the one `Stage::delete` used to look at.
    #[test]
    fn references_total_covers_every_table() {
        assert_eq!(refs(0, 0, 0, 0).total(), 0);
        assert_eq!(refs(1, 2, 3, 4).total(), 10);
        assert_eq!(
            refs(0, 0, 1, 0).total(),
            1,
            "a menu link alone must block a delete: it is a RESTRICT reference too"
        );
    }

    #[test]
    fn visibility_round_trips_through_its_string_form() {
        for visibility in [
            StageVisibility::Internal,
            StageVisibility::Public,
            StageVisibility::Accessible,
        ] {
            assert_eq!(
                visibility.as_str().parse::<StageVisibility>().unwrap(),
                visibility
            );
        }
        assert!("nonsense".parse::<StageVisibility>().is_err());
    }
}
