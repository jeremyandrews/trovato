//! How a [`Tile`] is stored (BG15 part 15): a tile item
//! ([`crate::content::tile_kind`]) and the placement
//! ([`crate::models::tile_placement`]) that draws it.
//!
//! A [`Tile`] is one placement with its tile. Its id is the placement's, its
//! settings are the tile's fields and its visibility is the placement's
//! [`TileConditions`], both written as tiles have always been written in
//! forms, tools and files. This module reads and writes the pair, and says
//! what such a setting or rule is stored as ([`settings_of`], [`rules_of`]).
//! `20270101231033_incompatible_tiles_into_items.sql` said the same once, in
//! SQL, for the tiles there were; `tile_move_test` holds the two together.
//!
//! A change of the tile's words or settings is a revision of the item and
//! shows wherever it is placed. A change of the region, the weight, the
//! visibility or whether it is shown is the placement's alone. A tile whose
//! last placement goes, goes with it.
//!
//! Every write names its site. The item is locked before the placement, the
//! order an item's deletion takes the two in.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::stage::LIVE_STAGE_ID;
use super::tile::Tile;
use super::tile_conditions::{self, Audience, MAX_PATTERN_BYTES, MAX_PATTERNS, TileConditions};
use crate::content::item_write::{self, ItemRow, WriteStage};
use crate::content::tile_kind::{self, TileRenderer};

/// A placement with its tile, as a row of one relation named `tile`: what every
/// read of tiles selects from. A placement whose tile is not published counts
/// as not shown.
macro_rules! tiles_sql {
    ($head:literal, $rest:literal) => {
        concat!(
            $head,
            " FROM (SELECT p.id, p.machine_name, i.title AS label, p.region, p.weight, \
             (p.status = 1 AND i.status = 1)::int AS status, i.stage_id, i.created, i.changed, \
             p.tenant_id, p.tile_id, p.theme, p.conditions, i.type AS item_type, i.fields, \
             t.settings->'tile'->>'renderer' AS renderer \
             FROM tile_placement p JOIN item i ON i.id = p.tile_id \
             JOIN LATERAL item_type_of(i.tenant_id, i.type) t ON TRUE) tile ",
            $rest
        )
    };
}
pub(crate) use tiles_sql;

/// Where a tile that was read is stored, and as what.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// The tile item its placement draws.
    pub tile_id: Uuid,
    /// The theme it is drawn under, empty for every one.
    pub theme: String,
    /// The tile's type.
    pub item_type: String,
    /// The renderer its type names, `None` when the kernel has no such one.
    pub renderer: Option<TileRenderer>,
    /// The tile's fields.
    pub fields: Value,
    /// When it is drawn. `None` when what is stored is no [`TileConditions`]:
    /// such a tile is drawn nowhere.
    pub conditions: Option<TileConditions>,
}

impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for Tile {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> sqlx::Result<Self> {
        let item_type: String = row.try_get("item_type")?;
        let fields: Value = row
            .try_get::<Option<Value>, _>("fields")?
            .unwrap_or_else(|| json!({}));
        let renderer = tile_kind::seeded_renderer(&item_type).or_else(|| {
            let named: Option<String> = row.try_get("renderer").ok()?;
            TileRenderer::from_name(named.as_deref()?)
        });
        // One row that cannot be read must not lose a page its others.
        let conditions = row
            .try_get::<Json<TileConditions>, _>("conditions")
            .ok()
            .map(|Json(conditions)| conditions);
        // A type of the site's own has fields the settings do not show, which
        // its template reads.
        let own = tile_kind::seeded_renderer(&item_type).is_none();
        Ok(Self {
            id: row.try_get("id")?,
            machine_name: row.try_get("machine_name")?,
            label: row.try_get("label")?,
            region: row.try_get("region")?,
            tile_type: renderer.map_or_else(
                || item_type.clone(),
                |renderer| tile_kind::drawn_type(&item_type, renderer),
            ),
            config: renderer.map_or_else(
                || json!({}),
                |renderer| tile_kind::stored_config_of(renderer, &fields),
            ),
            visibility: conditions.as_ref().map_or_else(|| json!({}), written_rules),
            weight: row.try_get("weight")?,
            status: row.try_get("status")?,
            plugin: crate::plugin::names::CORE.to_string(),
            stage_id: row.try_get("stage_id")?,
            created: row.try_get("created")?,
            changed: row.try_get("changed")?,
            fields: own.then(|| fields.clone()),
            placed: Some(Box::new(Placed {
                tile_id: row.try_get("tile_id")?,
                theme: row.try_get("theme")?,
                item_type,
                renderer,
                fields,
                conditions,
            })),
        })
    }
}

impl Tile {
    /// Lay the fields `words` of a translation over the tile's, and read its
    /// settings from them again.
    pub(super) fn overlay_words(
        &mut self,
        words: &Value,
        definitions: impl Fn(&str) -> Vec<trovato_sdk::types::FieldDefinition>,
    ) {
        let Some(placed) = self.placed.as_deref_mut() else {
            return;
        };
        let definitions = definitions(&placed.item_type);
        crate::content::translation::overlay_words(&mut placed.fields, words, &definitions);
        if let Some(renderer) = placed.renderer {
            self.config = tile_kind::stored_config_of(renderer, &placed.fields);
        }
        if self.fields.is_some() {
            self.fields = Some(placed.fields.clone());
        }
    }
}

// ---------------------------------------------------------------------------
// What a rule is stored as
// ---------------------------------------------------------------------------

/// What a tile's visibility is stored as.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Rules {
    pub(crate) conditions: TileConditions,
    /// The rules let the tile on no page, which is kept as a placement that is
    /// not shown: an empty list of conditions is no rule.
    pub(crate) hidden: bool,
    /// What was not carried over as it stood, each as "its ...".
    pub(crate) notes: Vec<String>,
}

/// The path rule `rule` as a placement's pattern: a final `*` matched
/// anything, `/` too, and every other character itself.
fn pattern_of(rule: &str) -> String {
    let (text, open) = match rule.strip_suffix('*') {
        Some(text) => (text, true),
        None => (rule, false),
    };
    // A pattern is matched against the path decoded.
    let decoded = String::from_utf8(urlencoding::decode_binary(text.as_bytes()).into_owned())
        .ok()
        .filter(|decoded| !decoded.contains('\0'))
        .unwrap_or_else(|| text.to_string());
    let mut pattern = String::with_capacity(decoded.len() + 2);
    for c in decoded.chars() {
        if matches!(c, '\\' | '*' | '?' | '{' | '}' | '[' | ']') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    if open {
        pattern.push_str("**");
    }
    pattern
}

/// Whether an address ever holds every character of `rule` as it is written.
fn is_met(rule: &str) -> bool {
    !rule.is_empty() && rule.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// Whether `rule` has a character encoded that an address may hold as it is:
/// `/a%2Fb` was not `/a/b`, and decoded it is.
fn matches_more(rule: &str) -> bool {
    rule.as_bytes().windows(3).any(|w| {
        w[0] == b'%'
            && std::str::from_utf8(&w[1..])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .is_some_and(|b| b.is_ascii_alphanumeric() || b"!$&'()*+,-./:;=@[]_~".contains(&b))
    })
}

/// The placement's `pattern` as a path rule of a tile. One that says more than
/// such a rule can is given as it is.
fn written_pattern(pattern: &str) -> String {
    let Some((text, open)) = tile_conditions::plain(pattern) else {
        return pattern.to_string();
    };
    let last = text.len().saturating_sub(1);
    let mut rule = String::with_capacity(pattern.len());
    let mut buffer = [0; 4];
    for (at, c) in text.char_indices() {
        let encoded_already = || {
            let rest = text.as_bytes().get(at + 1..at + 3);
            rest.is_some_and(|rest| rest.iter().all(u8::is_ascii_hexdigit))
        };
        if !matches!(c, '\u{21}'..='\u{7e}')
            || (c == '%' && encoded_already())
            || (c == '*' && !open && at == last)
        {
            for byte in c.encode_utf8(&mut buffer).bytes() {
                rule.push_str(&format!("%{byte:02X}"));
            }
        } else {
            rule.push(c);
        }
    }
    if open {
        rule.push('*');
    }
    rule
}

/// `conditions` as a tile's visibility. A condition on the page's language has
/// no such rule and is not shown.
pub(crate) fn written_rules(conditions: &TileConditions) -> Value {
    let mut rules = Map::new();
    match conditions.audience {
        Audience::Anyone => {}
        Audience::Anonymous => drop(rules.insert("audience".into(), json!("anonymous"))),
        Audience::Authenticated => drop(rules.insert("audience".into(), json!("authenticated"))),
    }
    for (name, list) in [
        ("roles", &conditions.roles),
        ("item_types", &conditions.item_types),
    ] {
        if !list.is_empty() {
            rules.insert(name.into(), json!(list));
        }
    }
    for (name, patterns) in [
        ("paths", &conditions.paths),
        ("paths_exclude", &conditions.paths_exclude),
    ] {
        if !patterns.is_empty() {
            let written: Vec<String> = patterns.iter().map(|p| written_pattern(p)).collect();
            rules.insert(name.into(), json!(written));
        }
    }
    Value::Object(rules)
}

/// What `visibility` is stored as. A rule that `stored` says as it is written
/// here keeps what is stored, which may say more.
///
/// # Errors
///
/// Why it cannot be read as rules, or is more than a placement holds.
pub(crate) fn rules_of(
    visibility: &Value,
    stored: Option<&TileConditions>,
) -> std::result::Result<Rules, String> {
    let given = visibility
        .as_object()
        .ok_or("its visibility is not an object")?;
    let shown = stored.map_or_else(|| json!({}), written_rules);
    let kept = |name: &str| {
        given
            .get(name)
            .and(stored)
            .filter(|_| given.get(name) == shown.get(name))
    };
    let mut rules = Rules::default();
    if let Some(stored) = stored {
        rules.conditions.languages.clone_from(&stored.languages);
    }
    // In the order the database reads the keys of an object in.
    let mut names: Vec<&String> = given.keys().collect();
    names.sort_by_key(|name| (name.len(), name.as_bytes()));
    for name in names {
        let value = &given[name];
        match name.as_str() {
            "audience" => match value.as_str().ok_or("its audience is not a text")? {
                "anonymous" => rules.conditions.audience = Audience::Anonymous,
                "authenticated" => rules.conditions.audience = Audience::Authenticated,
                "" | "anyone" => {}
                _ => rules
                    .notes
                    .push(format!("its audience {value} was no rule and is dropped")),
            },
            "roles" | "item_types" | "paths" | "paths_exclude" => {
                let list = value
                    .as_array()
                    .and_then(|list| list.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                    .ok_or_else(|| format!("its {name} are not a list of texts"))?;
                if let Some(stored) = kept(name) {
                    match name.as_str() {
                        "roles" => rules.conditions.roles.clone_from(&stored.roles),
                        "item_types" => rules.conditions.item_types.clone_from(&stored.item_types),
                        "paths" => rules.conditions.paths.clone_from(&stored.paths),
                        _ => rules
                            .conditions
                            .paths_exclude
                            .clone_from(&stored.paths_exclude),
                    }
                    continue;
                }
                let is_path = name.starts_with("paths");
                if name == "paths_exclude" && given.contains_key("paths") {
                    rules.notes.push(
                        "its paths_exclude was never read beside its paths and is dropped".into(),
                    );
                    continue;
                }
                for text in list.iter().filter(|text| is_path && is_met(text)) {
                    if matches_more(text) {
                        rules.notes.push(format!(
                            "its {name} rule {text} has a character encoded that an address may \
                             hold as it is, and now matches both"
                        ));
                    }
                }
                let mut texts: Vec<String> = Vec::new();
                let mut seen = HashSet::new();
                for text in list {
                    if is_path && !is_met(text) {
                        if !text.is_empty() {
                            rules.notes.push(format!(
                                "its {name} rule {text} matched no page, since an address has \
                                 such a character encoded, and is dropped"
                            ));
                        }
                        continue;
                    }
                    let text = if is_path {
                        pattern_of(text)
                    } else {
                        text.to_string()
                    };
                    if seen.insert(text.clone()) {
                        texts.push(text);
                    }
                }
                if is_path && texts.len() > MAX_PATTERNS {
                    return Err(format!(
                        "its {name} are {}, and a placement holds at most {MAX_PATTERNS}",
                        texts.len()
                    ));
                }
                if is_path && texts.iter().any(|text| text.len() > MAX_PATTERN_BYTES) {
                    return Err(format!(
                        "one of its {name} is longer than {MAX_PATTERN_BYTES} bytes"
                    ));
                }
                if texts.is_empty() && matches!(name.as_str(), "roles" | "paths") {
                    rules.hidden = true;
                    rules.notes.push(format!(
                        "its list of {name} let it on no page: it is kept and not shown"
                    ));
                }
                match name.as_str() {
                    "roles" => rules.conditions.roles = texts,
                    "item_types" => rules.conditions.item_types = texts,
                    "paths" => rules.conditions.paths = texts,
                    _ => rules.conditions.paths_exclude = texts,
                }
            }
            _ => rules.notes.push(format!(
                "its visibility has an unknown rule, {name}, which is dropped"
            )),
        }
    }
    Ok(rules)
}

// ---------------------------------------------------------------------------
// What a setting is stored as
// ---------------------------------------------------------------------------

/// What a tile's type and settings are stored as.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settings {
    pub(crate) item_type: String,
    pub(crate) fields: Value,
    /// No page drew such a tile: it is kept as one that is not shown.
    pub(crate) hidden: bool,
    /// What was not carried over as it stood, each as "its ...".
    pub(crate) notes: Vec<String>,
}

/// What a tile of `tile_type` with `config` is stored as. `known` is the tile
/// type its `tile_type` names when that is one of the site's own, or the type
/// the tile has already, with its renderer.
///
/// A value its renderer refuses becomes what the renderer draws for it: its
/// default, or, hidden, nothing.
fn settings_of(tile_type: &str, config: &Value, known: Option<(String, TileRenderer)>) -> Settings {
    let named = known.or_else(|| {
        Some((
            tile_kind::seeded_type_of(tile_type)?.to_string(),
            TileRenderer::of_tile_type(tile_type)?,
        ))
    });
    let mut notes = Vec::new();
    let mut hidden = false;
    let (item_type, renderer) = named.unwrap_or_else(|| {
        hidden = true;
        notes.push(format!(
            "nothing draws a tile of the type {tile_type}: it is kept as a text and not shown"
        ));
        ("basic".to_string(), TileRenderer::Text)
    });
    let Some(given) = config.as_object() else {
        notes.push("its settings are no object and are dropped".to_string());
        return Settings {
            item_type,
            fields: json!({}),
            hidden,
            notes,
        };
    };
    let wanted = tile_kind::config_keys(renderer);
    let mut names: Vec<&String> = given.keys().collect();
    names.sort_by_key(|name| (name.len(), name.as_bytes()));
    let mut kept = Map::new();
    for name in names {
        let value = &given[name];
        if value.is_null() {
            continue;
        }
        if !wanted.contains(&name.as_str()) {
            notes.push(format!("its setting {name} is unknown and is dropped"));
        } else if is_read(name, value) {
            kept.insert(name.clone(), value.clone());
        } else if matches!(
            name.as_str(),
            "items" | "offset" | "spread" | "row" | "max_level" | "min_sections"
        ) {
            hidden = true;
            notes.push(format!(
                "its setting {name} could not be read, so no page showed it: the setting is \
                 dropped and the tile is not shown"
            ));
        } else {
            notes.push(format!(
                "its setting {name} could not be read and is dropped, which draws it as it was \
                 drawn"
            ));
        }
    }
    Settings {
        item_type,
        fields: tile_kind::fields_of_config(renderer, &kept),
        hidden,
        notes,
    }
}

/// Whether the renderer that has the setting `name` reads `value` for it.
fn is_read(name: &str, value: &Value) -> bool {
    use super::tile;
    let alone = || json!({ name: value });
    match name {
        "title_heading" => tile::tile_title_heading(&alone()).is_ok(),
        "display" => value.as_str().is_some_and(|display| {
            display.is_empty()
                || crate::services::standard_menus::is_display(display)
                || crate::services::tile::DOCS_DISPLAYS.contains(&display)
        }),
        "route_args" | "hide_title_when_empty" => value.is_boolean(),
        "languages" => tile::switcher_languages(&alone()).is_ok(),
        "items" => tile::gather_tile_items(&alone()).is_ok(),
        "offset" | "spread" | "row" => tile::gather_tile_layout(&alone()).is_ok(),
        "max_level" | "min_sections" => tile::section_menu_settings(&alone()).is_ok(),
        _ => value.is_string(),
    }
}

/// The tile type of the site's own that `tile_type` names, with its renderer.
async fn own_type(
    conn: &mut PgConnection,
    tile_type: &str,
) -> Result<Option<(String, TileRenderer)>> {
    // A seeded type goes by its `tile_type` alone: no tile was ever a `basic`.
    if TileRenderer::of_tile_type(tile_type).is_some()
        || tile_kind::seeded_renderer(tile_type).is_some()
    {
        return Ok(None);
    }
    let settings: Option<Value> =
        sqlx::query_scalar("SELECT settings FROM item_type_of($1, $2) WHERE kind = $3")
            .bind(crate::tenant_scope::write_tenant())
            .bind(tile_type)
            .bind(crate::content::kind::TILE_KIND)
            .fetch_optional(conn)
            .await
            .context("failed to read a tile type")?;
    Ok(settings
        .as_ref()
        .and_then(TileRenderer::of_settings)
        .map(|renderer| (tile_type.to_string(), renderer)))
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

/// Why a tile was not stored.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    /// Its rules cannot be read or are more than a placement holds.
    #[error("the tile {name}: {why}")]
    Refused { name: String, why: String },
    /// A placement of its site has its name already.
    #[error("another tile here is named {name}")]
    Taken { name: String },
    /// The database failed.
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(error.into())
    }
}

/// All of a tile as it is stored.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TileRow {
    pub(crate) id: Uuid,
    pub(crate) tenant: Uuid,
    pub(crate) machine_name: String,
    pub(crate) label: String,
    pub(crate) region: String,
    pub(crate) weight: i32,
    pub(crate) shown: bool,
    pub(crate) item_type: String,
    pub(crate) fields: Value,
    /// `None` when what is stored cannot be read; a write leaves it then.
    pub(crate) conditions: Option<TileConditions>,
    pub(crate) created: i64,
    pub(crate) changed: i64,
}

impl TileRow {
    /// What `tile`, of the site `tenant`, is stored as, over `stored` when it is
    /// there already, with what is not carried over as it stands.
    pub(crate) async fn of(
        conn: &mut PgConnection,
        tile: &Tile,
        tenant: Uuid,
        stored: Option<&Tile>,
    ) -> std::result::Result<(Self, Vec<String>), StoreError> {
        let placed = stored.and_then(|stored| stored.placed.as_deref());
        let same_type = stored.is_some_and(|stored| stored.tile_type == tile.tile_type);
        let Settings {
            item_type,
            fields,
            hidden: undrawn,
            mut notes,
        } = match (stored, placed) {
            // As it is: a value the fields hold otherwise than a config would
            // stays so.
            (Some(stored), Some(placed)) if same_type && stored.config == tile.config => Settings {
                item_type: placed.item_type.clone(),
                fields: placed.fields.clone(),
                hidden: false,
                notes: Vec::new(),
            },
            _ => {
                let known = match placed.filter(|_| same_type) {
                    Some(Placed {
                        item_type,
                        renderer: Some(renderer),
                        ..
                    }) => Some((item_type.clone(), *renderer)),
                    _ => own_type(conn, &tile.tile_type).await?,
                };
                let mut settings = settings_of(&tile.tile_type, &tile.config, known);
                if let Some(placed) = placed.filter(|placed| placed.item_type == settings.item_type)
                {
                    tile_kind::keep_other_fields(
                        &mut settings.fields,
                        &placed.fields,
                        placed.renderer,
                    );
                }
                settings
            }
        };
        let before = placed.and_then(|placed| placed.conditions.as_ref());
        let rules = if stored.is_some_and(|stored| stored.visibility == tile.visibility) {
            Rules {
                conditions: before.cloned().unwrap_or_default(),
                ..Rules::default()
            }
        } else {
            rules_of(&tile.visibility, before).map_err(|why| StoreError::Refused {
                name: tile.machine_name.clone(),
                why,
            })?
        };
        notes.extend(rules.notes);
        let unread = placed.is_some_and(|placed| placed.conditions.is_none())
            && stored.is_some_and(|stored| stored.visibility == tile.visibility);
        let live = tile.stage_id == LIVE_STAGE_ID;
        if !live {
            notes.push(
                "it is on a stage, where no page shows it: it is kept and not shown".to_string(),
            );
        }
        Ok((
            Self {
                id: tile.id,
                tenant,
                machine_name: tile.machine_name.clone(),
                label: tile.label.clone(),
                region: tile.region.clone(),
                weight: tile.weight,
                shown: tile.status == 1 && live && !undrawn && !rules.hidden,
                item_type,
                fields,
                conditions: (!unread).then_some(rules.conditions),
                created: tile.created,
                changed: tile.changed,
            },
            notes,
        ))
    }

    /// The tile that is stored, as a row: what [`Self::of`] would make of it
    /// unchanged.
    pub(crate) fn stored(tile: &Tile, tenant: Uuid) -> Option<Self> {
        let placed = tile.placed.as_ref()?;
        Some(Self {
            id: tile.id,
            tenant,
            machine_name: tile.machine_name.clone(),
            label: tile.label.clone(),
            region: tile.region.clone(),
            weight: tile.weight,
            shown: tile.status == 1,
            item_type: placed.item_type.clone(),
            fields: placed.fields.clone(),
            conditions: placed.conditions.clone(),
            created: tile.created,
            changed: tile.changed,
        })
    }

    /// Store a new tile and its placement.
    ///
    /// # Errors
    ///
    /// [`StoreError::Taken`], with nothing stored, when a placement of its site
    /// has its name already.
    pub(crate) async fn insert(
        &self,
        conn: &mut PgConnection,
    ) -> std::result::Result<(), StoreError> {
        if name_is_taken(&mut *conn, self.tenant, &self.machine_name, None).await? {
            return Err(StoreError::Taken {
                name: self.machine_name.clone(),
            });
        }
        let held: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
            .bind(self.id)
            .fetch_one(&mut *conn)
            .await
            .context("failed to look for the tile's id")?;
        if held {
            return Err(anyhow::anyhow!(id_is_an_items(self.id)).into());
        }
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language, item_group_id, tenant_id) \
             VALUES ($1, $2, $3, $4, 1, $5, $6, $7, $8, \
                     COALESCE((SELECT id FROM language WHERE is_default), 'en'), $1, $9)",
        )
        .bind(self.id)
        .bind(&self.item_type)
        .bind(&self.label)
        .bind(Uuid::nil())
        .bind(self.created)
        .bind(self.changed)
        .bind(&self.fields)
        .bind(LIVE_STAGE_ID)
        .bind(self.tenant)
        .execute(&mut *conn)
        .await
        .context("failed to store a tile")?;
        self.revise(&mut *conn, self.id, Some("Initial revision"))
            .await?;
        self.apply_fields(&mut *conn, self.id, None).await?;
        sqlx::query(
            "INSERT INTO tile_placement \
             (id, tenant_id, machine_name, tile_id, region, weight, status, conditions) \
             VALUES ($1, $2, $3, $1, $4, $5, $6, $7)",
        )
        .bind(self.id)
        .bind(self.tenant)
        .bind(&self.machine_name)
        .bind(&self.region)
        .bind(self.weight)
        .bind(i16::from(self.shown))
        .bind(Json(self.conditions.clone().unwrap_or_default()))
        .execute(conn)
        .await
        .context("failed to place a tile")?;
        Ok(())
    }

    /// Store this over `before`, a tile held by [`lock`]. A tile whose words,
    /// type or settings change, or that is published by it, gets a revision.
    pub(crate) async fn store(&self, conn: &mut PgConnection, before: &Tile) -> Result<()> {
        let (Some(was), Some(placed)) = (Self::stored(before, self.tenant), &before.placed) else {
            anyhow::bail!("a tile that is not stored cannot be changed");
        };
        let tile = placed.tile_id;
        let revised = (&was.label, &was.item_type, &was.fields)
            != (&self.label, &self.item_type, &self.fields);
        // Shown means placed and published, and a tile that is to be shown is
        // both. One that stays as it was keeps which of the two it was not.
        let switched = was.shown != self.shown;
        let published: Option<bool> = sqlx::query_scalar(
            "UPDATE item i SET type = $3, title = $4, fields = $5, created = $6, changed = $7, \
                    status = CASE WHEN $8 THEN 1 ELSE i.status END \
             FROM item was WHERE i.id = $1 AND i.tenant_id = $2 AND was.id = i.id \
             RETURNING i.status <> was.status",
        )
        .bind(tile)
        .bind(self.tenant)
        .bind(&self.item_type)
        .bind(&self.label)
        .bind(&self.fields)
        .bind(self.created)
        .bind(self.changed)
        .bind(switched && self.shown)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to change a tile")?;
        if revised || published == Some(true) {
            self.revise(&mut *conn, tile, None).await?;
        }
        if revised {
            self.apply_fields(&mut *conn, tile, Some(&was)).await?;
        }
        sqlx::query(
            "UPDATE tile_placement SET machine_name = $3, region = $4, weight = $5, \
                    status = COALESCE($6, status), conditions = COALESCE($7, conditions) \
             WHERE id = $1 AND tenant_id = $2",
        )
        .bind(self.id)
        .bind(self.tenant)
        .bind(&self.machine_name)
        .bind(&self.region)
        .bind(self.weight)
        .bind(switched.then_some(i16::from(self.shown)))
        .bind(self.conditions.as_ref().map(Json))
        .execute(conn)
        .await
        .context("failed to change where a tile is placed")?;
        Ok(())
    }

    /// Give the item `tile` a revision of what it is now.
    async fn revise(&self, conn: &mut PgConnection, tile: Uuid, log: Option<&str>) -> Result<()> {
        sqlx::query(
            "WITH made AS (INSERT INTO item_revision \
                 (id, item_id, author_id, title, status, fields, created, log, tenant_id) \
                 SELECT $2, i.id, i.author_id, i.title, i.status, i.fields, i.changed, $3, \
                        i.tenant_id \
                 FROM item i WHERE i.id = $1 RETURNING id) \
             UPDATE item SET current_revision_id = made.id FROM made WHERE item.id = $1",
        )
        .bind(tile)
        .bind(Uuid::now_v7())
        .bind(log)
        .execute(conn)
        .await
        .context("failed to store a revision of a tile")?;
        Ok(())
    }

    /// What every write of an item's fields does beside: the files they use
    /// get a media item each ([`crate::content::media::adopt_files`]), and
    /// the references they hold are written. No statement more for a tile
    /// whose values name no file by address and hold no id.
    async fn apply_fields(
        &self,
        conn: &mut PgConnection,
        tile: Uuid,
        was: Option<&Self>,
    ) -> Result<()> {
        let named = crate::file::address::Named::in_value(&self.fields);
        let may_hold_ids = self.fields.as_object().is_some_and(|map| {
            map.values()
                .any(|v| !crate::content::file_refs::uuid_values(Some(v)).is_empty())
        });
        if !named.is_empty() || may_hold_ids {
            let refs = crate::content::file_refs::references_of(
                &mut *conn,
                tile,
                &self.item_type,
                &self.fields,
            )
            .await?;
            crate::content::media::adopt_files(
                &mut *conn,
                ItemRow {
                    id: tile,
                    item_type: &self.item_type,
                    fields: &self.fields,
                    menu: None,
                },
                &refs.ids,
                &refs.named,
                None,
                None,
            )
            .await?;
        }
        let row = |of: &'_ Self| -> (String, Value) { (of.item_type.clone(), of.fields.clone()) };
        let old = was.map(row);
        item_write::apply_row_effects(
            conn,
            old.as_ref().map(|(item_type, fields)| ItemRow {
                id: tile,
                item_type,
                fields,
                menu: None,
            }),
            Some(ItemRow {
                id: tile,
                item_type: &self.item_type,
                fields: &self.fields,
                menu: None,
            }),
            WriteStage::Row,
        )
        .await
    }

    /// Have the next page compile none of its patterns: called once its
    /// transaction has committed.
    pub(crate) fn keep_patterns(&self) {
        if let Some(conditions) = &self.conditions {
            conditions.keep_patterns();
        }
    }
}

fn id_is_an_items(id: Uuid) -> String {
    format!("the id {id} is already an item's")
}

/// Why each of `tiles`, those of a set of files, could not be stored, by its id:
/// its rules are refused, or its id is an item's. For an import that changes
/// something else before it stores them.
pub(crate) async fn refusals(db: &sqlx::PgPool, tiles: &[&Tile]) -> Result<Vec<(Uuid, String)>> {
    let ids: Vec<Uuid> = tiles.iter().map(|tile| tile.id).collect();
    let stored: Vec<Tile> = sqlx::query_as(tiles_sql!("SELECT *", "WHERE id = ANY($1)"))
        .bind(&ids)
        .fetch_all(db)
        .await
        .context("failed to read the stored tiles")?;
    let stored: HashMap<Uuid, Tile> = stored.into_iter().map(|tile| (tile.id, tile)).collect();
    let items: HashSet<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = ANY($1)")
        .bind(&ids)
        .fetch_all(db)
        .await
        .context("failed to look for the tiles' ids")?
        .into_iter()
        .collect();
    Ok(tiles
        .iter()
        .filter_map(|tile| {
            let stored = stored.get(&tile.id);
            if stored.is_none() && items.contains(&tile.id) {
                return Some((tile.id, id_is_an_items(tile.id)));
            }
            if stored.is_some_and(|stored| stored.visibility == tile.visibility) {
                return None;
            }
            let before = stored
                .and_then(|stored| stored.placed.as_deref())
                .and_then(|placed| placed.conditions.as_ref());
            let why = rules_of(&tile.visibility, before).err()?;
            Some((tile.id, why))
        })
        .collect())
}

/// Whether storing `said`, a config file's tile, over `stored`, the same one,
/// would change nothing. The name and the date it was made stay as they are.
pub(crate) async fn stored_as_said(
    conn: &mut PgConnection,
    said: &Tile,
    stored: &Tile,
) -> Result<bool> {
    let said = Tile {
        machine_name: stored.machine_name.clone(),
        created: stored.created,
        ..said.clone()
    };
    let (row, _) = TileRow::of(conn, &said, Uuid::nil(), Some(stored)).await?;
    Ok(TileRow::stored(stored, Uuid::nil()).as_ref() == Some(&row))
}

/// Whether a placement of the site `tenant` but `except` has this name.
pub(crate) async fn name_is_taken(
    db: impl sqlx::PgExecutor<'_>,
    tenant: Uuid,
    machine_name: &str,
    except: Option<Uuid>,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tile_placement \
         WHERE tenant_id = $1 AND machine_name = $2 AND id IS DISTINCT FROM $3)",
    )
    .bind(tenant)
    .bind(machine_name)
    .bind(except)
    .fetch_one(db)
    .await
    .context("failed to look up the machine name")
}

/// The characters a placement's machine name holds.
const MACHINE_NAME_CHARS: usize = 128;

/// `machine_name` in the site `tenant`, or the first of `machine_name_2`,
/// `machine_name_3` and on no placement of the site has.
pub(crate) async fn free_name(
    conn: &mut PgConnection,
    tenant: Uuid,
    machine_name: &str,
) -> Result<String> {
    let mut name = machine_name.to_string();
    for next in 2.. {
        if !name_is_taken(&mut *conn, tenant, &name, None).await? {
            break;
        }
        let suffix = format!("_{next}");
        let room = MACHINE_NAME_CHARS - suffix.len();
        name = machine_name
            .chars()
            .take(room)
            .chain(suffix.chars())
            .collect();
    }
    Ok(name)
}

/// The tile `id`, of the site `tenant` or of any, with its site, held until the
/// transaction ends: the item, then the placement.
pub(crate) async fn lock(
    conn: &mut PgConnection,
    id: Uuid,
    tenant: Option<Uuid>,
) -> Result<Option<(Tile, Uuid)>> {
    loop {
        let item: Option<Uuid> = sqlx::query_scalar(
            "SELECT i.id FROM tile_placement p JOIN item i ON i.id = p.tile_id \
             WHERE p.id = $1 AND ($2::uuid IS NULL OR p.tenant_id = $2) FOR UPDATE OF i",
        )
        .bind(id)
        .bind(tenant)
        .fetch_optional(&mut *conn)
        .await
        .context("failed to hold a tile")?;
        let Some(item) = item else {
            return Ok(None);
        };
        let of: Option<Uuid> =
            sqlx::query_scalar("SELECT tile_id FROM tile_placement WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await
                .context("failed to hold where a tile is placed")?;
        match of {
            None => return Ok(None),
            // The placement was given another tile meanwhile.
            Some(of) if of != item => continue,
            Some(_) => {}
        }
        let row = sqlx::query(tiles_sql!("SELECT *", "WHERE id = $1"))
            .bind(id)
            .fetch_optional(conn)
            .await
            .context("failed to read a tile")?;
        return row
            .map(|row| {
                Ok((
                    sqlx::FromRow::from_row(&row)?,
                    row.try_get::<Uuid, _>("tenant_id")?,
                ))
            })
            .transpose();
    }
}

/// Delete the placements `ids` of the site `tenant`, or of any, and each tile
/// nothing places any more. Answers the site of each placement there was.
pub(crate) async fn delete(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ids: &[Uuid],
    tenant: Option<Uuid>,
) -> Result<Vec<Uuid>> {
    // In one order, so that two deletes of the same tiles never wait for each
    // other.
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut gone = Vec::new();
    for id in ids {
        let Some((tile, tenant)) = lock(&mut *tx, id, tenant).await? else {
            continue;
        };
        sqlx::query("DELETE FROM tile_placement WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(tenant)
            .execute(&mut **tx)
            .await
            .context("failed to delete a tile's placement")?;
        gone.push(tenant);
        let Some(item) = tile.placed.map(|placed| placed.tile_id) else {
            continue;
        };
        let placed: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tile_placement WHERE tile_id = $1)")
                .bind(item)
                .fetch_one(&mut **tx)
                .await
                .context("failed to read where a tile is placed")?;
        if !placed {
            let of = crate::tenant_scope::Scope {
                tenant,
                network_host: false,
            };
            // Boxed: an item's deletion is a deep future.
            crate::tenant_scope::scope(
                of,
                Box::pin(crate::models::Item::delete_in(&mut *tx, item)),
            )
            .await?;
        }
    }
    Ok(gone)
}

/// What a write of a tile of `tenant` clears, once it has committed: any server
/// may hold the item it was.
pub(crate) fn written(tenant: Uuid) {
    crate::cache::generation::bump_tenant(crate::cache::generation::CacheKind::Items, tenant);
}
