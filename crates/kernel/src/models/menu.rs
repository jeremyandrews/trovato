//! A menu: the record its links share a name with (BG100).
//!
//! The links are [`super::MenuLink`]s, joined by `menu_name`. Every menu with a
//! link has a record: a write of a link makes the one that is missing
//! (`menu_link_store::hold_menus`), and the database refuses a link that names
//! none. Records are one site's, as links are: every
//! statement here names the site of where it runs
//! ([`crate::tenant_scope::write_tenant`]).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::menu::entries::{self, EntryOverride};
use crate::tenant_scope::write_tenant;

/// The menus every site has, by name and label: offered whether or not the
/// site has a record of them yet, and never deleted.
pub const STANDARD_MENUS: [(&str, &str); 6] = [
    ("main", "Main navigation"),
    ("footer", "Footer"),
    ("social", "Social links"),
    ("legal", "Legal"),
    ("utility", "Utility"),
    ("account", "Account"),
];

/// How deep a menu nests when its record does not say.
const DEFAULT_MAX_DEPTH: i32 = 9;

/// Whether `name` is one of [`STANDARD_MENUS`].
pub fn is_standard(name: &str) -> bool {
    STANDARD_MENUS.iter().any(|(menu, _)| *menu == name)
}

/// One menu's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Menu {
    /// Its machine name, which its links and tiles name. It never changes.
    pub name: String,
    /// What people call it.
    pub label: String,
    /// What it is for, for the people who edit it.
    #[serde(default)]
    pub description: String,
    /// How many levels its links may nest.
    #[serde(default = "default_max_depth")]
    pub max_depth: i32,
    /// The link types its links may be; empty for any.
    #[serde(default)]
    pub link_types: Vec<String>,
    /// Anything else it is configured with.
    #[serde(default = "empty_settings")]
    pub settings: serde_json::Value,
}

fn default_max_depth() -> i32 {
    DEFAULT_MAX_DEPTH
}

fn empty_settings() -> serde_json::Value {
    serde_json::json!({})
}

impl Menu {
    /// A menu with nothing set but its name and label.
    pub fn named(name: &str, label: &str) -> Self {
        Self {
            name: name.to_string(),
            label: label.to_string(),
            description: String::new(),
            max_depth: DEFAULT_MAX_DEPTH,
            link_types: Vec::new(),
            settings: empty_settings(),
        }
    }

    /// The records of here, by name.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub async fn records(pool: &PgPool) -> Result<Vec<Self>> {
        sqlx::query_as(
            "SELECT name, label, description, max_depth, link_types, settings FROM menu \
             WHERE tenant_id = $1 ORDER BY name",
        )
        .bind(write_tenant())
        .fetch_all(pool)
        .await
        .context("failed to list the menus")
    }

    /// The menus of here: every record, and each standard menu without one as
    /// it would be, the standard menus first and the others by label.
    ///
    /// # Errors
    ///
    /// When they cannot be read.
    pub async fn list(pool: &PgPool) -> Result<Vec<Self>> {
        let mut records = Self::records(pool).await?;
        let mut menus: Vec<Self> = STANDARD_MENUS
            .iter()
            .map(
                |(name, label)| match records.iter().position(|menu| menu.name == *name) {
                    Some(at) => records.remove(at),
                    None => Self::named(name, label),
                },
            )
            .collect();
        records.sort_by_cached_key(|menu| (menu.label.to_lowercase(), menu.name.clone()));
        menus.append(&mut records);
        Ok(menus)
    }

    /// The menu `name` of here, as [`Self::list`] has it.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub async fn find(pool: &PgPool, name: &str) -> Result<Option<Self>> {
        Ok(Self::record(pool, name).await?.or_else(|| {
            STANDARD_MENUS
                .iter()
                .find(|(menu, _)| *menu == name)
                .map(|(name, label)| Self::named(name, label))
        }))
    }

    /// The record of the menu `name` of here.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub async fn record(pool: &PgPool, name: &str) -> Result<Option<Self>> {
        sqlx::query_as(
            "SELECT name, label, description, max_depth, link_types, settings FROM menu \
             WHERE tenant_id = $1 AND name = $2",
        )
        .bind(write_tenant())
        .bind(name)
        .fetch_optional(pool)
        .await
        .context("failed to read a menu")
    }

    /// Store a new record; `false` when here has one of that name.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub async fn insert(&self, pool: &PgPool) -> Result<bool> {
        let done = sqlx::query(
            "INSERT INTO menu (tenant_id, name, label, description, max_depth, link_types, \
             settings) VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (tenant_id, name) DO NOTHING",
        )
        .bind(write_tenant())
        .bind(&self.name)
        .bind(&self.label)
        .bind(&self.description)
        .bind(self.max_depth)
        .bind(&self.link_types)
        .bind(&self.settings)
        .execute(pool)
        .await
        .context("failed to add a menu")?;
        Ok(done.rows_affected() > 0)
    }

    /// Store the record over the one here has, or as a new one. A `max_depth` lower than the record's is
    /// refused while the menu holds links deeper than it, checked under the
    /// menu's lock, as every write of its links is ([`crate::content::menu_tree`]).
    ///
    /// # Errors
    ///
    /// When it cannot be written, or a link is deeper than the new `max_depth`.
    pub async fn save(&self, pool: &PgPool) -> Result<()> {
        self.store(pool, false).await.map(|_| ())
    }

    /// [`Self::save`], as a config import stores a file: links that were there
    /// before a menu had a depth, or before the move of the links into items
    /// raised it, may be deeper than the file says. The menu keeps the levels its
    /// links need then, at most [`crate::content::menu_tree::DEPTH_LIMIT`], and
    /// the answer says so. It also says how many overrides of plugin entries the record had
    /// that the file has not, since the file is the whole record.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub(crate) async fn save_imported(&self, pool: &PgPool) -> Result<Vec<String>> {
        self.store(pool, true).await
    }

    /// Store the record. With `keep`, links deeper than it allows raise its
    /// `max_depth`, and the answer says so, as it says how many overrides are lost and that
    /// the parents they give lead round; without,
    /// links that deep are an error.
    async fn store(&self, pool: &PgPool, keep: bool) -> Result<Vec<String>> {
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        let stored: Option<(i32, serde_json::Value)> = sqlx::query_as(
            "SELECT max_depth, settings FROM menu WHERE tenant_id = $1 AND name = $2 \
             FOR NO KEY UPDATE",
        )
        .bind(write_tenant())
        .bind(&self.name)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to lock a menu")?;
        let most = crate::content::menu_tree::DEPTH_LIMIT;
        let limit = self.max_depth.clamp(1, most);
        let mut max_depth = self.max_depth;
        let mut said = Vec::new();
        let (was, settings) = stored.unwrap_or_default();
        let lost = entries::lost(&settings, &self.settings);
        if keep && lost > 0 {
            said.push(format!(
                "menu '{}': the file leaves out {lost} of its overrides of plugin entries, so \
                 they are removed",
                self.name
            ));
        }
        if let Some(path) = entries::round(&self.settings).filter(|_| keep) {
            said.push(format!(
                "menu '{}': the parents its overrides give lead round, {path} among them, so not \
                 all of them count",
                self.name
            ));
        }
        if self.max_depth < was {
            let past = if keep { most } else { limit };
            let levels = crate::content::menu_tree::levels(&mut tx, &self.name, past).await?;
            if levels > limit && !keep {
                anyhow::bail!(
                    "menu {}: its links go deeper than a max_depth of {}",
                    self.name,
                    self.max_depth
                );
            }
            if levels.min(most) > limit {
                max_depth = levels.min(most);
                said.push(format!(
                    "menu '{}': its links go deeper than a max_depth of {}, so it keeps {max_depth}",
                    self.name, self.max_depth
                ));
            }
        }
        sqlx::query(
            "INSERT INTO menu (tenant_id, name, label, description, max_depth, link_types, \
             settings) VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (tenant_id, name) DO UPDATE SET label = EXCLUDED.label, \
             description = EXCLUDED.description, max_depth = EXCLUDED.max_depth, \
             link_types = EXCLUDED.link_types, settings = EXCLUDED.settings",
        )
        .bind(write_tenant())
        .bind(&self.name)
        .bind(&self.label)
        .bind(&self.description)
        .bind(max_depth)
        .bind(&self.link_types)
        .bind(&self.settings)
        .execute(&mut *tx)
        .await
        .context("failed to save a menu")?;
        tx.commit().await.context("failed to commit a menu")?;
        Ok(said)
    }

    /// Change the label and description of the menu `name` of here, and how many
    /// levels it has when `max_depth` says so: not fewer than its links have, read
    /// under the menu's lock, as every write of its links is
    /// ([`crate::content::menu_tree`]). A standard menu without a record is given
    /// one.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub async fn relabel(
        pool: &PgPool,
        name: &str,
        label: &str,
        description: &str,
        max_depth: Option<i32>,
    ) -> Result<Relabelled> {
        if is_standard(name) {
            Self::named(name, label).insert(pool).await?;
        }
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        let stored: Option<i32> = sqlx::query_scalar(
            "SELECT max_depth FROM menu WHERE tenant_id = $1 AND name = $2 FOR NO KEY UPDATE",
        )
        .bind(write_tenant())
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to lock a menu")?;
        let Some(stored) = stored else {
            return Ok(Relabelled::NoMenu);
        };
        let wanted = max_depth.unwrap_or(stored);
        if wanted < stored {
            let most = crate::content::menu_tree::DEPTH_LIMIT;
            let levels = crate::content::menu_tree::levels(&mut tx, name, most).await?;
            if levels > wanted {
                return Ok(Relabelled::TooShallow(levels));
            }
        }
        sqlx::query(
            "UPDATE menu SET label = $3, description = $4, max_depth = $5 \
             WHERE tenant_id = $1 AND name = $2",
        )
        .bind(write_tenant())
        .bind(name)
        .bind(label)
        .bind(description)
        .bind(wanted)
        .execute(&mut *tx)
        .await
        .context("failed to change a menu")?;
        tx.commit().await.context("failed to commit a menu")?;
        Ok(Relabelled::Done(wanted))
    }

    /// Store what here says of the entry a plugin put at `path` in the menu `name`, or with
    /// nothing said take away what was. The rest of the menu stays as it is.
    ///
    /// `refused` is asked with the menu as it is under its lock, which two changes of its
    /// entries take in turn: what it answers is why nothing is stored. A standard menu
    /// without a record is given one.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub async fn override_entry<P>(
        pool: &PgPool,
        name: &str,
        path: &str,
        over: &EntryOverride,
        refused: impl FnOnce(&Self) -> Vec<P>,
    ) -> Result<Overridden<P>> {
        if !over.is_empty()
            && let Some((_, label)) = STANDARD_MENUS.iter().find(|(menu, _)| *menu == name)
        {
            Self::named(name, label).insert(pool).await?;
        }
        let mut tx = pool.begin().await.context("failed to start transaction")?;
        let stored: Option<Self> = sqlx::query_as(
            "SELECT name, label, description, max_depth, link_types, settings FROM menu \
             WHERE tenant_id = $1 AND name = $2 FOR NO KEY UPDATE",
        )
        .bind(write_tenant())
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to lock a menu")?;
        let Some(mut menu) = stored else {
            // Nothing is said of the entries of a menu without a record.
            return Ok(if over.is_empty() && is_standard(name) {
                Overridden::Unchanged
            } else {
                Overridden::NoMenu
            });
        };
        let problems = refused(&menu);
        if !problems.is_empty() {
            return Ok(Overridden::Refused(problems));
        }
        let before = menu.settings.clone();
        entries::put_in(&mut menu.settings, path, over).context("failed to write an override")?;
        if menu.settings == before {
            return Ok(Overridden::Unchanged);
        }
        sqlx::query("UPDATE menu SET settings = $3 WHERE tenant_id = $1 AND name = $2")
            .bind(write_tenant())
            .bind(name)
            .bind(&menu.settings)
            .execute(&mut *tx)
            .await
            .context("failed to store an override")?;
        tx.commit().await.context("failed to commit a menu")?;
        Ok(Overridden::Done)
    }

    /// Delete the record of the menu `name` of here, its links or not.
    ///
    /// # Errors
    ///
    /// When it cannot be deleted.
    pub async fn delete_record(pool: &PgPool, name: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM menu WHERE tenant_id = $1 AND name = $2")
            .bind(write_tenant())
            .bind(name)
            .execute(pool)
            .await
            .context("failed to delete a menu")?;
        Ok(done.rows_affected() > 0)
    }

    /// What uses the menu `name` of here, on any stage. A `menu` tile that
    /// names no menu shows `main`.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    pub async fn uses<'e, E>(db: E, name: &str) -> Result<MenuUses>
    where
        E: sqlx::PgExecutor<'e>,
    {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM item \
                    WHERE tenant_id = $1 AND menu_name = $2 AND kind = 7) AS links, \
             ARRAY(SELECT DISTINCT s.label::text FROM item i \
                   JOIN category_tag s ON s.id = i.stage_id \
                   WHERE i.tenant_id = $1 AND i.menu_name = $2 AND i.kind = 7 \
                   ORDER BY 1) AS stages, \
             ARRAY(SELECT i.title::text FROM tile_placement p JOIN item i ON i.id = p.tile_id \
                   JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE \
                   WHERE p.tenant_id = $1 AND t.settings->'tile'->>'renderer' = 'menu' \
                   AND COALESCE(NULLIF(COALESCE(i.fields->'menu'->>'value', i.fields->>'menu'), ''), \
                                'main') = $2 \
                   ORDER BY i.title, p.id) AS tiles",
        )
        .bind(write_tenant())
        .bind(name)
        .fetch_one(db)
        .await
        .context("failed to read what uses a menu")
    }
}

/// What [`Menu::relabel`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relabelled {
    /// The menu is changed and has this many levels.
    Done(i32),
    /// Nothing is changed: its links have this many levels, more than were asked for.
    TooShallow(i32),
    /// There is no such menu.
    NoMenu,
}

/// What [`Menu::override_entry`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overridden<P> {
    /// It is stored.
    Done,
    /// It was so already, and nothing is written.
    Unchanged,
    /// Nothing is changed, for these reasons.
    Refused(Vec<P>),
    /// There is no such menu.
    NoMenu,
}

/// What uses a menu ([`Menu::uses`]).
#[derive(Debug, sqlx::FromRow)]
pub struct MenuUses {
    /// How many links it has ([`crate::content::menu_link_kind`]).
    pub links: i64,
    /// The labels of the stages those links are on.
    pub stages: Vec<String>,
    /// The labels of the tiles that show it.
    pub tiles: Vec<String>,
}
