//! Which theme each site renders with (themes part (b),
//! `docs/design/themes.md`, "Theme choice").
//!
//! Every theme key lives in `site_config` under `(tenant_id, key)`:
//!
//! | Key | Scope | Who writes |
//! |---|---|---|
//! | `theme_default` | per site | site owner (allowlist) |
//! | `theme_settings.<machine name>` | per site | site owner (allowlist) |
//! | `theme_css.<machine name>` | per site | the kernel only (part (c)) |
//! | `themes_extra` | per site | network administrator only |
//! | `themes_offered` | network only | network administrator |
//! | `theme_network_default` | network only | network administrator |
//! | `theme_admin` | network only | network administrator |
//!
//! The engine keeps a [`ThemeMap`], built from those rows at start and
//! rebuilt whole on every `Themes` generation bump, so a request never
//! queries for its theme. A write here bumps that one whole kind
//! generation; there is no per site generation (see `docs/design/
//! hosted-tenancy.md`, "Cache invalidation per site"). Theme writes are rare
//! owner and operator actions, so a whole rebuild on each is acceptable.
//!
//! A site's own keys are read only as that site's own rows, never the
//! default tenant's; the network only keys only from the default tenant's
//! rows.
//!
//! A settings save also stores, in the same transaction, the hash of the
//! stylesheet those settings compile to (`theme_css.<machine name>`, themes
//! part (c)), and the map carries it, so a page links its site's sheet
//! without reading a row.
//!
//! A write to a site's look (`theme_default`, `theme_settings.*`) also
//! records, in that transaction, a revision of the site's own theme
//! ([`super::site_theme`]), and the map takes each site's look from its live
//! revision; the rows stay in step for servers on the previous release.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;
use uuid::Uuid;

use super::compile::{COMPILER, SheetPalette, compile, is_sheet_hash, sheet_hash};
use super::derive;
use super::registry::{ADMIN_THEME_KEY, DEFAULT_THEME_KEY, STOCK, ThemeInfo};
use super::settings::{CustomPalette, FontId, ThemeSchema, ThemeSettings};
use super::sheet::SheetRef;
use super::uploads::{self, SaveError, ThemeImages};
use crate::models::tenant::DEFAULT_TENANT_ID;

/// `site_config` key, network only: the themes offered to every site.
/// Missing means every theme found except the `extra_only` ones.
pub const THEMES_OFFERED_KEY: &str = "themes_offered";

/// `site_config` key, network only: the theme a site with no valid choice of
/// its own renders with. Missing means stock.
pub const NETWORK_DEFAULT_KEY: &str = "theme_network_default";

/// `site_config` key, per site, network administrator only: themes offered
/// to that site alone, `extra_only` ones included.
pub const THEMES_EXTRA_KEY: &str = "themes_extra";

/// `site_config` key prefix, per site: the site's settings for one theme.
pub const SETTINGS_PREFIX: &str = "theme_settings.";

/// `site_config` key prefix, per site, written by the kernel only (part (c)).
pub const CSS_PREFIX: &str = "theme_css.";

/// One site's theme, its settings for that theme, and the stylesheet they
/// compile to.
#[derive(Debug, Clone)]
pub struct SiteTheme {
    pub theme: String,
    pub settings: Arc<ThemeSettings>,
    /// The owner's own palette, or else the theme's palette the settings
    /// chose, with their accent adjusted to it
    /// ([`SheetPalette::new`]); `None` for neither, whose sheet has no
    /// colour.
    pub palette: Option<Arc<SheetPalette>>,
    /// The theme's web monospace (`font_code`), which its sheet loads only
    /// within the two family cap.
    pub code: Option<FontId>,
    /// The per site sheet its pages link (`/_theme/{sha256}.css`).
    pub sheet: SheetRef,
    /// The `<body>` classes of its structural options
    /// ([`ThemeSettings::body_classes`]), space separated.
    pub body_class: String,
    /// How many promoted items its default front page lists
    /// ([`ThemeSchema::front_page_listing`]).
    pub front_page_listing: i64,
    /// Whether its default front page lifts the lead item out for a photo
    /// ([`ThemeSchema::lifts_lead_photo`]).
    pub lead_photo: bool,
    /// Its uploaded logo, header image and favicon that pass their checks
    /// ([`super::uploads`]); none until they are looked up.
    pub images: Arc<ThemeImages>,
}

impl SiteTheme {
    /// `theme` with `settings` and their palette in `schema`, linking the
    /// sheet this binary compiles from them, with no stored row behind it.
    pub fn compiled(theme: String, settings: Arc<ThemeSettings>, schema: &ThemeSchema) -> Self {
        let mut site = Self::unlinked(theme, settings, schema);
        site.sheet = SheetRef::compiled(&site.settings, site.palette.as_deref(), site.code);
        site
    }

    /// As [`Self::compiled`] but with no sheet hash, for a render that links
    /// a sheet of its own (the theme preview's).
    pub fn unlinked(theme: String, settings: Arc<ThemeSettings>, schema: &ThemeSchema) -> Self {
        let palette = SheetPalette::new(schema, &settings).map(Arc::new);
        Self {
            sheet: SheetRef {
                sha256: String::new(),
                settings_rev: 0,
                needs_store: false,
            },
            body_class: settings.body_classes(&schema.options).join(" "),
            front_page_listing: schema.front_page_listing(&settings),
            lead_photo: schema.lifts_lead_photo(&settings),
            theme,
            settings,
            palette,
            code: schema.font_code,
            images: Arc::default(),
        }
    }
}

impl Default for SiteTheme {
    fn default() -> Self {
        let schema = ThemeSchema::default();
        Self::compiled(
            STOCK.to_string(),
            Arc::new(schema.defaults.clone()),
            &schema,
        )
    }
}

/// Every site's theme, built from `site_config`.
#[derive(Debug, Clone, Default)]
pub struct ThemeMap {
    /// The `/admin` theme, the network's.
    pub admin: String,
    /// A site with no theme row of its own: the network default with its
    /// defaults.
    pub fallback: SiteTheme,
    /// Every site with a theme row of its own.
    pub sites: HashMap<Uuid, SiteTheme>,
    /// The media items those sites' settings name, usable or not: a change to
    /// one of them changes a page's header, so it rebuilds the map.
    pub image_items: HashSet<Uuid>,
}

impl ThemeMap {
    /// The theme `tenant` renders with.
    pub fn site(&self, tenant: Uuid) -> &SiteTheme {
        self.sites.get(&tenant).unwrap_or(&self.fallback)
    }
}

/// One `site_config` row the map is built from.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ThemeRow {
    pub tenant_id: Uuid,
    pub key: String,
    pub value: Value,
}

/// A list of machine names stored as a JSON array of strings.
fn names(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect()
}

fn loaded<'a>(themes: &'a [ThemeInfo], name: &str) -> Option<&'a ThemeInfo> {
    themes.iter().find(|t| t.machine_name == name)
}

/// The themes offered to every site: `offered` as stored, each loaded and
/// not `extra_only`, or with no `themes_offered` stored, every loaded theme
/// that is not `extra_only`. `themes` is the loaded themes, stock included.
pub fn offered_names(themes: &[ThemeInfo], offered: Option<&[String]>) -> Vec<String> {
    match offered {
        Some(list) => list
            .iter()
            .filter(|name| loaded(themes, name).is_some_and(|t| !t.extra_only))
            .cloned()
            .collect(),
        None => themes
            .iter()
            .filter(|t| !t.extra_only)
            .map(|t| t.machine_name.clone())
            .collect(),
    }
}

/// The themes a site may choose: the offered ones and its own extras that
/// are loaded.
pub fn available_to_site(
    themes: &[ThemeInfo],
    offered: Option<&[String]>,
    extra: &[String],
) -> Vec<String> {
    let mut names = offered_names(themes, offered);
    for name in extra {
        if loaded(themes, name).is_some() && !names.contains(name) {
            names.push(name.clone());
        }
    }
    names
}

/// Whether a site may choose `name`; the refusal names the themes it may.
pub fn check_site_choice(
    themes: &[ThemeInfo],
    offered: Option<&[String]>,
    extra: &[String],
    name: &str,
) -> Result<(), String> {
    let available = available_to_site(themes, offered, extra);
    if available.iter().any(|n| n == name) {
        return Ok(());
    }
    let why = if loaded(themes, name).is_none() {
        format!("The theme {name} is not installed.")
    } else {
        format!("The theme {name} is not offered to this site.")
    };
    Err(format!(
        "{why} The themes offered are: {}.",
        available.join(", ")
    ))
}

/// The theme a site with no valid choice renders with: the network default
/// when it is loaded, not `extra_only`, and offered (when `themes_offered`
/// is stored); otherwise stock.
pub fn resolve_network_default(
    themes: &[ThemeInfo],
    offered: Option<&[String]>,
    network_default: Option<&str>,
) -> String {
    match network_default {
        Some(name) if offered_names(themes, offered).iter().any(|n| n == name) => name.to_string(),
        _ => STOCK.to_string(),
    }
}

/// The settings a site has stored for `theme`, read leniently, each issue
/// logged once at `warn`; the theme's defaults with nothing stored.
fn read_settings(tenant: Uuid, theme: &ThemeInfo, stored: Option<&Value>) -> Arc<ThemeSettings> {
    let Some(stored) = stored else {
        return Arc::new(theme.schema.defaults.clone());
    };
    let (settings, issues) = ThemeSettings::read(&theme.schema, stored);
    for issue in issues {
        let line = format!(
            "{tenant} {} {}: {}",
            theme.machine_name, issue.field, issue.message
        );
        if super::settings::first_time(&line) {
            tracing::warn!(
                tenant = %tenant,
                theme = %theme.machine_name,
                field = %issue.field,
                "{}",
                issue.message
            );
        }
    }
    Arc::new(settings)
}

/// Build the map from the theme rows. `themes` is the loaded themes, stock
/// included. The resolved theme of a site is
///
/// 1. its own `theme_default`, if offered to it (`themes_offered`, or every
///    theme but the `extra_only` ones without that key, or its own
///    `themes_extra`) and loaded;
/// 2. otherwise `theme_network_default`, when loaded, not `extra_only`, and
///    offered;
/// 3. otherwise stock.
///
/// The network only keys are read from the default tenant's rows only; a
/// site row for one is ignored.
pub fn build_map(themes: &[ThemeInfo], rows: &[ThemeRow]) -> ThemeMap {
    build_map_reusing(themes, rows, None)
}

/// [`build_map`], adjusting each accent and deriving each owner's palette
/// once: a site whose palette, accent and own colours are those it had in
/// `previous` keeps them, and sites with the same theme, palette, accent and
/// own colours share one. The adjustment is
/// most of a palette site's cost in a rebuild, so a save, which rebuilds
/// the whole map while holding `ThemeEngine::lock_applying`, adjusts only
/// what changed.
pub fn build_map_reusing(
    themes: &[ThemeInfo],
    rows: &[ThemeRow],
    previous: Option<&ThemeMap>,
) -> ThemeMap {
    let network = |key: &str| {
        rows.iter()
            .find(|r| r.tenant_id == DEFAULT_TENANT_ID && r.key == key)
            .map(|r| &r.value)
    };
    let offered: Option<Vec<String>> = network(THEMES_OFFERED_KEY).and_then(names);
    let offered = offered.as_deref();
    let fallback_name = resolve_network_default(
        themes,
        offered,
        network(NETWORK_DEFAULT_KEY).and_then(Value::as_str),
    );
    let stock = ThemeInfo::stock();
    let info = |name: &str| loaded(themes, name).unwrap_or(&stock);
    let fallback_schema = &info(&fallback_name).schema;
    let fallback = SiteTheme::compiled(
        fallback_name.clone(),
        Arc::new(fallback_schema.defaults.clone()),
        fallback_schema,
    );
    let admin = network(ADMIN_THEME_KEY)
        .and_then(Value::as_str)
        .filter(|name| loaded(themes, name).is_some())
        .unwrap_or(STOCK)
        .to_string();

    // Each site's own rows.
    #[derive(Default)]
    struct Own<'a> {
        default: Option<&'a str>,
        extra: Vec<String>,
        settings: HashMap<&'a str, &'a Value>,
        css: HashMap<&'a str, &'a Value>,
    }
    let mut own: HashMap<Uuid, Own<'_>> = HashMap::new();
    for row in rows {
        if row.key == DEFAULT_THEME_KEY {
            own.entry(row.tenant_id).or_default().default = row.value.as_str();
        } else if row.key == THEMES_EXTRA_KEY {
            own.entry(row.tenant_id).or_default().extra = names(&row.value).unwrap_or_default();
        } else if let Some(theme) = row.key.strip_prefix(SETTINGS_PREFIX) {
            own.entry(row.tenant_id)
                .or_default()
                .settings
                .insert(theme, &row.value);
        } else if let Some(theme) = row.key.strip_prefix(CSS_PREFIX) {
            own.entry(row.tenant_id)
                .or_default()
                .css
                .insert(theme, &row.value);
        }
    }

    // What `check_site_choice` allows, with the offered list worked out once
    // for every site rather than once per site.
    let offered_to_all = offered_names(themes, offered);
    let may_choose = |extra: &[String], name: &str| {
        offered_to_all.iter().any(|n| n == name)
            || (extra.iter().any(|n| n == name) && loaded(themes, name).is_some())
    };
    type PaletteKey = (
        String,
        Option<String>,
        Option<String>,
        Option<CustomPalette>,
    );
    let mut shared: HashMap<PaletteKey, Option<Arc<SheetPalette>>> = HashMap::new();
    let mut sites = HashMap::with_capacity(own.len());
    for (tenant, own) in own {
        let theme = match own.default {
            Some(name) if may_choose(&own.extra, name) => name.to_string(),
            _ => fallback_name.clone(),
        };
        let saved = own.settings.get(theme.as_str()).copied();
        let settings = read_settings(tenant, info(&theme), saved);
        let schema = &info(&theme).schema;
        let key = (
            theme.clone(),
            settings.palette.clone(),
            settings.accent.clone(),
            settings.custom_palette.clone(),
        );
        let palette = shared
            .entry(key)
            .or_insert_with(|| {
                // Own colours derive the same palette from the same input;
                // a theme palette may have changed with its theme.
                previous
                    .and_then(|map| map.sites.get(&tenant))
                    .filter(|before| {
                        before.theme == theme
                            && before.settings.accent == settings.accent
                            && before.settings.custom_palette == settings.custom_palette
                    })
                    .and_then(|before| before.palette.clone())
                    .filter(|before| {
                        (settings.custom_palette.is_some() && before.palette.id == derive::ID)
                            || schema.palette(&settings) == Some(&before.palette)
                    })
                    .or_else(|| SheetPalette::new(schema, &settings).map(Arc::new))
            })
            .clone();
        let sheet = site_sheet(
            &settings,
            palette.as_deref(),
            schema.font_code,
            saved.is_some(),
            own.css.get(theme.as_str()).copied(),
        );
        sites.insert(
            tenant,
            SiteTheme {
                body_class: settings.body_classes(&schema.options).join(" "),
                front_page_listing: schema.front_page_listing(&settings),
                lead_photo: schema.lifts_lead_photo(&settings),
                theme,
                settings,
                palette,
                code: schema.font_code,
                sheet,
                images: Arc::default(),
            },
        );
    }
    ThemeMap {
        admin,
        fallback,
        sites,
        image_items: HashSet::new(),
    }
}

/// A stored `theme_css.<machine name>` value: the hash, the compiler that
/// wrote it and the settings revision it was compiled from. `None` when it
/// is not that shape.
pub fn stored_sheet(value: &Value) -> Option<(String, u64, i64)> {
    let sha256 = value.get("sha256")?.as_str()?;
    let compiler = value.get("compiler")?.as_u64()?;
    let rev = value.get("settings_rev")?.as_i64()?;
    is_sheet_hash(sha256).then(|| (sha256.to_string(), compiler, rev))
}

/// The sheet a site's pages link: always the hash of this binary's own
/// compilation of `settings`, so a page never links a hash whose bytes this
/// binary does not serve as those very bytes (a row another compiler wrote,
/// or one a config import wrote back beside other settings). The stored row
/// supplies the settings revision, and is marked to be brought up to date
/// on first serve when it does not hold this hash from this compiler and the
/// site has saved settings. One compile per site per map rebuild, a few
/// microseconds each, with the accent adjustment [`build_map_reusing`]
/// works out only when a site's palette or accent changed.
fn site_sheet(
    settings: &ThemeSettings,
    palette: Option<&SheetPalette>,
    code: Option<FontId>,
    saved: bool,
    css: Option<&Value>,
) -> SheetRef {
    let compiled = SheetRef::compiled(settings, palette, code);
    let stored = css.and_then(stored_sheet);
    let current = stored.as_ref().is_some_and(|(sha256, compiler, _)| {
        *sha256 == compiled.sha256 && *compiler == u64::from(COMPILER)
    });
    SheetRef {
        settings_rev: stored.map_or(0, |(_, _, rev)| rev),
        needs_store: saved && !current,
        ..compiled
    }
}

/// Whether `key` is one the theme map is built from ([`read_rows`]), so a
/// write to it, through any path, must rebuild the map on every server.
pub fn is_theme_key(key: &str) -> bool {
    [
        THEMES_OFFERED_KEY,
        NETWORK_DEFAULT_KEY,
        ADMIN_THEME_KEY,
        DEFAULT_THEME_KEY,
        THEMES_EXTRA_KEY,
    ]
    .contains(&key)
        || key.starts_with(SETTINGS_PREFIX)
        || key.starts_with(CSS_PREFIX)
}

/// Every theme row: the network keys from the default tenant, each site's
/// own keys from every tenant. One query; at 10,000 sites it reads about
/// two rows per site that chose a theme and saved its settings, plus one per
/// further theme whose settings it kept (see `docs/design/themes.md`).
pub async fn read_rows(pool: &sqlx::PgPool) -> anyhow::Result<Vec<ThemeRow>> {
    let network: Vec<String> = [THEMES_OFFERED_KEY, NETWORK_DEFAULT_KEY, ADMIN_THEME_KEY]
        .map(String::from)
        .to_vec();
    let site: Vec<String> = [DEFAULT_THEME_KEY, THEMES_EXTRA_KEY]
        .map(String::from)
        .to_vec();
    let rows = sqlx::query_as::<_, ThemeRow>(
        "SELECT tenant_id, key, value FROM site_config \
         WHERE (tenant_id = $1 AND key = ANY($2)) \
            OR key = ANY($3) \
            OR starts_with(key, $4) \
            OR starts_with(key, $5)",
    )
    .bind(DEFAULT_TENANT_ID)
    .bind(&network)
    .bind(&site)
    .bind(SETTINGS_PREFIX)
    .bind(CSS_PREFIX)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// The stored settings of the theme `tenant` wears by the rows as they are now,
/// whatever map this server holds: the theme is resolved as [`build_map`]
/// resolves it. Null when it has none stored for it. One query.
pub(super) async fn worn_settings(
    pool: &sqlx::PgPool,
    themes: &[ThemeInfo],
    tenant: Uuid,
) -> anyhow::Result<Value> {
    let own = [DEFAULT_THEME_KEY, THEMES_EXTRA_KEY].map(String::from);
    let network = [THEMES_OFFERED_KEY, NETWORK_DEFAULT_KEY].map(String::from);
    let rows: Vec<ThemeRow> = sqlx::query_as(
        "SELECT tenant_id, key, value FROM site_config \
         WHERE (tenant_id = $1 AND (key = ANY($2) OR starts_with(key, $3))) \
            OR (tenant_id = $4 AND key = ANY($5))",
    )
    .bind(tenant)
    .bind(own.as_slice())
    .bind(SETTINGS_PREFIX)
    .bind(DEFAULT_TENANT_ID)
    .bind(network.as_slice())
    .fetch_all(pool)
    .await?;
    let row = |tenant: Uuid, key: &str| {
        rows.iter()
            .find(|r| r.tenant_id == tenant && r.key == key)
            .map(|r| &r.value)
    };
    let offered = row(DEFAULT_TENANT_ID, THEMES_OFFERED_KEY).and_then(names);
    let extra = row(tenant, THEMES_EXTRA_KEY)
        .and_then(names)
        .unwrap_or_default();
    let theme = match row(tenant, DEFAULT_THEME_KEY).and_then(Value::as_str) {
        Some(name) if check_site_choice(themes, offered.as_deref(), &extra, name).is_ok() => {
            name.to_string()
        }
        _ => resolve_network_default(
            themes,
            offered.as_deref(),
            row(DEFAULT_TENANT_ID, NETWORK_DEFAULT_KEY).and_then(Value::as_str),
        ),
    };
    Ok(row(tenant, &format!("{SETTINGS_PREFIX}{theme}"))
        .cloned()
        .unwrap_or(Value::Null))
}

/// Rebuild `engine`'s map from `site_config`. On a read failure the map in
/// use is kept and `false` returned, so a generation watcher retries. The
/// caller holds `engine.lock_applying()`.
pub(crate) async fn rebuild_locked(pool: &sqlx::PgPool, engine: &super::ThemeEngine) -> bool {
    let rows = match read_rows(pool).await {
        Ok(rows) => super::site_theme::live_rows(pool, rows).await,
        Err(e) => Err(e),
    };
    let map = match rows {
        Ok(rows) => {
            let mut map = build_map_reusing(&engine.themes(), &rows, Some(&engine.map()));
            uploads::resolve_map(pool, &mut map).await.map(|()| map)
        }
        Err(e) => Err(e),
    };
    match map {
        Ok(map) => {
            engine.set_map(map);
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the theme settings; keeping the themes in use");
            false
        }
    }
}

/// Who is writing a theme key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    /// A site role: only the keys on the per site allowlist
    /// (`SiteConfig::site_role_may_write`), and only its own site's.
    SiteRole,
    /// A network administrator: every theme key but the kernel's own.
    NetworkAdmin,
}

/// Why a theme key write was refused.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The writer may not write this key.
    #[error("{0}")]
    NotAllowed(String),
    /// The value is not one this key may hold.
    #[error("{0}")]
    Refused(String),
    /// The store failed.
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

fn string(value: &Value, key: &str) -> Result<String, WriteError> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| WriteError::Refused(format!("{key} must be a theme's machine name.")))
}

fn list(value: &Value, key: &str) -> Result<Vec<String>, WriteError> {
    names(value)
        .ok_or_else(|| WriteError::Refused(format!("{key} must be a list of theme machine names.")))
}

async fn stored_offered(pool: &sqlx::PgPool) -> anyhow::Result<Option<Vec<String>>> {
    Ok(crate::models::SiteConfig::get(pool, THEMES_OFFERED_KEY)
        .await?
        .as_ref()
        .and_then(names))
}

async fn stored_extra(pool: &sqlx::PgPool, tenant: Uuid) -> anyhow::Result<Vec<String>> {
    Ok(
        crate::models::SiteConfig::get_own_for_tenant(pool, THEMES_EXTRA_KEY, tenant)
            .await?
            .as_ref()
            .and_then(names)
            .unwrap_or_default(),
    )
}

/// The themes `tenant` may choose, by the stored `themes_offered` and its
/// own `themes_extra` ([`available_to_site`]).
pub async fn available_stored(
    pool: &sqlx::PgPool,
    themes: &[ThemeInfo],
    tenant: Uuid,
) -> anyhow::Result<Vec<String>> {
    let offered = stored_offered(pool).await?;
    let extra = stored_extra(pool, tenant).await?;
    Ok(available_to_site(themes, offered.as_deref(), &extra))
}

/// Whether `tenant` may choose `name`, by the stored `themes_offered` and
/// its own `themes_extra` ([`check_site_choice`]). A store that cannot be
/// read is an error, never an unrestricted list.
pub async fn check_stored_choice(
    pool: &sqlx::PgPool,
    themes: &[ThemeInfo],
    tenant: Uuid,
    name: &str,
) -> Result<(), WriteError> {
    let offered = stored_offered(pool).await?;
    let extra = stored_extra(pool, tenant).await?;
    check_site_choice(themes, offered.as_deref(), &extra, name).map_err(WriteError::Refused)
}

/// `value` as the settings of the theme `name` for `tenant`, checked as a save
/// checks them: the theme offered to the site and installed, and the
/// settings what [`ThemeSettings::validate`] returns. The images they name are
/// checked by the write itself (`uploads::check_in`), or looked up again when
/// they are drawn ([`uploads::resolve`]).
pub async fn check_settings(
    pool: &sqlx::PgPool,
    themes: &[ThemeInfo],
    tenant: Uuid,
    name: &str,
    value: &Value,
) -> Result<(ThemeInfo, ThemeSettings), WriteError> {
    check_stored_choice(pool, themes, tenant, name).await?;
    let theme = loaded(themes, name)
        .cloned()
        .unwrap_or_else(ThemeInfo::stock);
    let settings = ThemeSettings::validate(&theme.schema, value)
        .map_err(|e| WriteError::Refused(e.message))?;
    Ok((theme, settings))
}

/// [`write_by`] for a caller with no person to name: a site role may then name
/// no uploaded image the settings do not already hold.
pub async fn write(
    pool: &sqlx::PgPool,
    engine: &super::ThemeEngine,
    tenant: Uuid,
    writer: Writer,
    key: &str,
    value: Value,
) -> Result<Value, WriteError> {
    write_by(pool, engine, tenant, writer, None, key, value).await
}

/// Check, store and apply one theme key for `tenant`, then tell every other
/// server through the `Themes` generation. Returns the value stored (for
/// `theme_settings.*`, every option resolved).
///
/// Refused: a key outside the site role allowlist written by a site role; a
/// network only key for any tenant but the default one; `theme_css.*`
/// (the kernel's); a `theme_default` or `theme_settings.*` for a theme not
/// offered to the site or not installed; settings that do not validate; an
/// `extra_only` or uninstalled theme in `themes_offered` or as
/// `theme_network_default`, or a network default outside a stored
/// `themes_offered`; an uninstalled theme in `themes_extra`; an uploaded image
/// that is not a usable one of the site's, or for a site role, not one `user`
/// authored ([`uploads`]).
pub async fn write_by(
    pool: &sqlx::PgPool,
    engine: &super::ThemeEngine,
    tenant: Uuid,
    writer: Writer,
    user: Option<Uuid>,
    key: &str,
    value: Value,
) -> Result<Value, WriteError> {
    let network_only = [THEMES_OFFERED_KEY, NETWORK_DEFAULT_KEY, ADMIN_THEME_KEY].contains(&key);
    let per_site =
        key == DEFAULT_THEME_KEY || key == THEMES_EXTRA_KEY || key.starts_with(SETTINGS_PREFIX);
    if key.starts_with(CSS_PREFIX) {
        return Err(WriteError::NotAllowed(format!(
            "{key} is written by the kernel only."
        )));
    }
    if !network_only && !per_site {
        return Err(WriteError::NotAllowed(format!("{key} is not a theme key.")));
    }
    if writer == Writer::SiteRole && !crate::models::SiteConfig::site_role_may_write(key) {
        return Err(WriteError::NotAllowed(format!(
            "{key} is written by a network administrator only."
        )));
    }
    if network_only && tenant != DEFAULT_TENANT_ID {
        return Err(WriteError::NotAllowed(format!(
            "{key} is a network setting, not a site's."
        )));
    }

    let themes = engine.themes();
    // The theme the site is drawn with until this write.
    let before = engine.site_theme(tenant).theme;
    // For a settings write: the theme and its checked settings.
    let mut look: Option<(ThemeInfo, ThemeSettings)> = None;
    // For a write to the site's look: the note of the revision it records.
    let mut note = None;
    let stored = match key {
        DEFAULT_THEME_KEY => {
            let name = string(&value, key)?;
            check_stored_choice(pool, &themes, tenant, &name).await?;
            note = Some(format!("Chose {name}"));
            Value::String(name)
        }
        THEMES_EXTRA_KEY => {
            let names = list(&value, key)?;
            if let Some(missing) = names.iter().find(|n| loaded(&themes, n).is_none()) {
                return Err(WriteError::Refused(format!(
                    "The theme {missing} is not installed."
                )));
            }
            serde_json::json!(names)
        }
        THEMES_OFFERED_KEY => {
            let names = list(&value, key)?;
            for name in &names {
                match loaded(&themes, name) {
                    None => {
                        return Err(WriteError::Refused(format!(
                            "The theme {name} is not installed."
                        )));
                    }
                    Some(t) if t.extra_only => {
                        return Err(WriteError::Refused(format!(
                            "The theme {name} is offered only through a site's own extra themes."
                        )));
                    }
                    Some(_) => {}
                }
            }
            serde_json::json!(names)
        }
        NETWORK_DEFAULT_KEY => {
            let name = string(&value, key)?;
            match loaded(&themes, &name) {
                None => {
                    return Err(WriteError::Refused(format!(
                        "The theme {name} is not installed."
                    )));
                }
                Some(t) if t.extra_only => {
                    return Err(WriteError::Refused(format!(
                        "The theme {name} is offered only through a site's own extra themes, \
                         so it cannot be the network default."
                    )));
                }
                Some(_) => {}
            }
            let offered = stored_offered(pool).await?;
            if let Some(offered) = &offered
                && !offered.contains(&name)
            {
                return Err(WriteError::Refused(format!(
                    "The theme {name} is not offered; the themes offered are: {}.",
                    offered.join(", ")
                )));
            }
            Value::String(name)
        }
        ADMIN_THEME_KEY => {
            let name = string(&value, key)?;
            if loaded(&themes, &name).is_none() {
                return Err(WriteError::Refused(format!(
                    "The theme {name} is not installed."
                )));
            }
            Value::String(name)
        }
        _ => {
            // theme_settings.<machine name>
            let name = key.strip_prefix(SETTINGS_PREFIX).unwrap_or_default();
            let (theme, settings) = check_settings(pool, &themes, tenant, name, &value).await?;
            note = Some(format!("Saved the settings for {name}"));
            let stored = settings.to_stored();
            look = Some((theme, settings));
            stored
        }
    };

    {
        // Ordered with every reload on this server (see
        // `ThemeEngine::lock_applying`).
        let _applying = engine.lock_applying().await;
        // The row, the hash of its sheet and the site theme's revision, in
        // one transaction: no server ever reads one without the others.
        let mut tx = pool.begin().await.map_err(anyhow::Error::from)?;
        if note.is_some() {
            // Rows written without a revision go into history before this save.
            super::site_theme::record(&mut tx, tenant, None).await?;
        }
        match (&look, &note) {
            (Some((theme, settings)), Some(note)) => {
                // Read under the site's theme lock, which the record above took.
                let kept: Option<Value> = sqlx::query_scalar(
                    "SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2",
                )
                .bind(tenant)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await
                .map_err(anyhow::Error::from)?;
                uploads::check_in(&mut tx, tenant, writer, user, settings, kept.as_ref())
                    .await
                    .map_err(|e| match e {
                        SaveError::Slot(refusal) => refusal.into(),
                        SaveError::Write(e) => e,
                    })?;
                store_settings_in(&mut tx, tenant, theme, settings, note).await?;
            }
            (_, note) => {
                crate::models::SiteConfig::set_in(&mut *tx, key, stored.clone(), tenant).await?;
                if let Some(note) = note {
                    super::site_theme::record(&mut tx, tenant, Some(note)).await?;
                }
            }
        }
        tx.commit().await.map_err(anyhow::Error::from)?;
        rebuild_locked(pool, engine).await;
    }
    // A site using a theme gets the tiles it places out of the box, once. A
    // failure is reported after the bump and purge, since the theme is
    // already saved.
    let placed = match stored.as_str().and_then(|name| loaded(&themes, name)) {
        Some(theme) if key == DEFAULT_THEME_KEY => {
            let tiles = placements(engine, theme, before != theme.machine_name);
            super::default_tiles::place(pool, tenant, &tiles).await
        }
        _ => Ok(()),
    };
    announce();
    placed?;
    Ok(stored)
}

/// The tiles a site is given with `theme`: all of them when it is a new
/// `choice`. A site already drawn with it keeps the menus its page template
/// draws, `main`, `footer` and `account`, there, and so does one choosing a
/// theme whose own template always draws them.
fn placements(
    engine: &super::ThemeEngine,
    theme: &ThemeInfo,
    choice: bool,
) -> Vec<super::default_tiles::DefaultTile> {
    let from_template = choice && !engine.theme_draws_its_own_menus(&theme.machine_name);
    theme
        .tiles
        .iter()
        .filter(|tile| {
            from_template
                || !crate::services::standard_menus::of_tile(&tile.machine_name)
                    .is_some_and(|menu| menu.in_template)
        })
        .cloned()
        .collect()
}

/// Tell every server a theme key changed: one whole kind bump, on which each
/// rebuilds its map, and the pages an edge cache holds go.
pub(crate) fn announce() {
    crate::cache::generation::bump(crate::cache::generation::CacheKind::Themes);
    crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
}

/// Store checked `settings` as `tenant`'s for `theme` in the caller's
/// transaction: the row, the hash of the sheet they compile to, and the
/// revision of the site's theme `note` describes.
pub(super) async fn store_settings_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: Uuid,
    theme: &ThemeInfo,
    settings: &ThemeSettings,
    note: &str,
) -> anyhow::Result<()> {
    let name = &theme.machine_name;
    let key = format!("{SETTINGS_PREFIX}{name}");
    let css = compile(
        settings,
        SheetPalette::new(&theme.schema, settings).as_ref(),
        theme.schema.font_code,
    );
    crate::models::SiteConfig::set_in(&mut **tx, &key, settings.to_stored(), tenant).await?;
    store_saved_sheet(&mut **tx, tenant, name, &sheet_hash(&css)).await?;
    super::site_theme::record(tx, tenant, Some(note)).await
}

/// `trovato theme offer`: `theme` is offered to the site named `site`, beside
/// the themes it was already offered, written by a network administrator
/// through [`write()`], so a theme that is not installed is refused as it is
/// there. Returns whether anything was written: a site already offered the
/// theme by name keeps its row as it is. Two offers to one site at once are
/// made one after the other, so neither drops the other's theme; nothing else
/// writes the key.
pub async fn offer_to_site(
    pool: &sqlx::PgPool,
    engine: &super::ThemeEngine,
    theme: &str,
    site: &str,
) -> Result<bool, WriteError> {
    let tenant = crate::models::tenant::Tenant::find_by_machine_name(pool, site)
        .await?
        .ok_or_else(|| WriteError::Refused(format!("There is no site named {site}.")))?
        .id;
    // Held until this returns. `write` stores on a connection of its own.
    let mut lock = pool.begin().await.map_err(anyhow::Error::from)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('themes_extra:' || $1::text))")
        .bind(tenant)
        .execute(&mut *lock)
        .await
        .map_err(anyhow::Error::from)?;
    let mut extra = stored_extra(pool, tenant).await?;
    if extra.iter().any(|name| name == theme) && loaded(&engine.themes(), theme).is_some() {
        return Ok(false);
    }
    // An earlier offer of a theme no longer installed is refused by name
    // below rather than withdrawn here without a word.
    if !extra.iter().any(|name| name == theme) {
        extra.push(theme.to_string());
    }
    let value = serde_json::json!(extra);
    write(
        pool,
        engine,
        tenant,
        Writer::NetworkAdmin,
        THEMES_EXTRA_KEY,
        value,
    )
    .await?;
    lock.commit().await.map_err(anyhow::Error::from)?;
    Ok(true)
}

/// `trovato theme set`: the site answering at `host` uses `theme`, with
/// `settings` when given, written by a network administrator through
/// [`write()`], so it is refused exactly as a save is. The settings go first,
/// so a refused setting leaves the site's theme as it was. A site already on
/// the theme, with no settings given, keeps its look and gets no new revision
/// of it. Returns the site.
pub async fn set_for_host(
    pool: &sqlx::PgPool,
    engine: &super::ThemeEngine,
    host: &str,
    theme: &str,
    settings: Option<Value>,
) -> Result<Uuid, WriteError> {
    let refused = || WriteError::Refused(format!("No site answers at {host}."));
    let hostname = crate::models::tenant::normalize_host(host).ok_or_else(refused)?;
    let tenant = crate::models::tenant::TenantDomain::find_by_hostname(pool, &hostname)
        .await?
        .ok_or_else(refused)?
        .tenant_id;
    if let Some(settings) = settings {
        let key = format!("{SETTINGS_PREFIX}{theme}");
        write(pool, engine, tenant, Writer::NetworkAdmin, &key, settings).await?;
    } else if let Some(info) = loaded(&engine.themes(), theme) {
        let own =
            crate::models::SiteConfig::get_own_for_tenant(pool, DEFAULT_THEME_KEY, tenant).await?;
        if own.as_ref().and_then(Value::as_str) == Some(theme) {
            check_stored_choice(pool, &engine.themes(), tenant, theme).await?;
            // A first choice may have stopped after the save and before its
            // tiles; one the site was given is never put back.
            let tiles = placements(engine, info, false);
            super::default_tiles::place(pool, tenant, &tiles).await?;
            return Ok(tenant);
        }
    }
    let name = Value::String(theme.to_string());
    write(
        pool,
        engine,
        tenant,
        Writer::NetworkAdmin,
        DEFAULT_THEME_KEY,
        name,
    )
    .await?;
    Ok(tenant)
}

/// `settings_rev` of a stored `theme_css` row, 0 when it has none: SQL
/// shared by the save and the recompile, so both read it the same way.
macro_rules! stored_rev {
    () => {
        "(CASE WHEN jsonb_typeof(site_config.value->'settings_rev') = 'number' \
         THEN (site_config.value->>'settings_rev')::numeric ELSE 0 END)"
    };
}

/// Store, with a settings save, the hash of the sheet the saved settings
/// compile to: `theme_css.<theme>` = `{ "sha256", "compiler", "settings_rev" }`,
/// the revision one more than the stored one (1 with none). `executor` is
/// the save's transaction.
async fn store_saved_sheet<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
    tenant: Uuid,
    theme: &str,
    sha256: &str,
) -> anyhow::Result<()> {
    let key = format!("{CSS_PREFIX}{theme}");
    sqlx::query(concat!(
        "INSERT INTO site_config (tenant_id, key, value, updated) \
         VALUES ($1, $2, jsonb_build_object('sha256', $3::text, 'compiler', $4::bigint, \
                 'settings_rev', 1), NOW()) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET \
             value = jsonb_build_object('sha256', $3::text, 'compiler', $4::bigint, \
                     'settings_rev', ",
        stored_rev!(),
        "::bigint + 1), \
             updated = NOW()"
    ))
    .bind(tenant)
    .bind(&key)
    .bind(sha256)
    .bind(i64::from(COMPILER))
    .execute(executor)
    .await?;
    Ok(())
}

/// Store a recompile's hash, compiled by compiler `compiler` from the
/// settings at `settings_rev`, only where the stored row still holds that
/// revision and no newer compiler wrote it: `WHERE settings_rev =
/// $compiled_rev AND compiler <= $compiler`. So a recompile never replaces
/// the hash of a save that landed after it read the settings, and an older
/// binary never replaces a newer one's. With no row stored (settings saved
/// before part (c)), inserts one at revision `settings_rev`. Returns whether
/// the row changed.
pub async fn store_recompiled(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    theme: &str,
    sha256: &str,
    settings_rev: i64,
    compiler: u32,
) -> anyhow::Result<bool> {
    if !is_sheet_hash(sha256) {
        anyhow::bail!("not a stylesheet hash");
    }
    let key = format!("{CSS_PREFIX}{theme}");
    let done = sqlx::query(concat!(
        "INSERT INTO site_config (tenant_id, key, value, updated) \
         VALUES ($1, $2, jsonb_build_object('sha256', $3::text, 'compiler', $4::bigint, \
                 'settings_rev', $5::bigint), NOW()) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value, updated = NOW() \
         WHERE ",
        stored_rev!(),
        " = $5 \
           AND (CASE WHEN jsonb_typeof(site_config.value->'compiler') = 'number' \
                THEN (site_config.value->>'compiler')::numeric ELSE 0 END) <= $4 \
           AND site_config.value IS DISTINCT FROM EXCLUDED.value"
    ))
    .bind(tenant)
    .bind(&key)
    .bind(sha256)
    .bind(i64::from(compiler))
    .bind(settings_rev)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn theme(name: &str, extra_only: bool) -> ThemeInfo {
        ThemeInfo {
            machine_name: name.to_string(),
            name: name.to_string(),
            extra_only,
            dir: Some(std::path::PathBuf::from(format!("/nowhere/{name}"))),
            ..ThemeInfo::stock()
        }
    }

    fn themes() -> Vec<ThemeInfo> {
        vec![
            ThemeInfo::stock(),
            theme("bolina", false),
            theme("cronaca", false),
            theme("kernelnews", true),
        ]
    }

    fn row(tenant: Uuid, key: &str, value: Value) -> ThemeRow {
        ThemeRow {
            tenant_id: tenant,
            key: key.to_string(),
            value,
        }
    }

    /// A rebuild adjusts an accent, or derives own colours, only for a site
    /// whose palette, accent or own colours changed, and sites with the same
    /// share one.
    #[test]
    fn a_rebuild_adjusts_only_the_accents_that_changed() {
        let palettes = crate::theme::palette::tests::fixtures();
        let mut harbour = theme("harbour", false);
        harbour.schema.defaults.palette = Some(palettes[0].id.clone());
        harbour.schema.palettes = palettes;
        let themes = vec![ThemeInfo::stock(), harbour];
        let (a, b, c, d) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        let own = json!({ "page": "#fff8e7", "text": "#2b2118", "accent": "#b5451b" });
        let saved = |values: Value| json!({ "v": 1, "values": values });
        let rows = |a_density: &str, b_accent: &str| {
            vec![
                row(a, DEFAULT_THEME_KEY, json!("harbour")),
                row(
                    a,
                    "theme_settings.harbour",
                    saved(json!({ "accent": "#0055aa", "density": a_density })),
                ),
                row(b, DEFAULT_THEME_KEY, json!("harbour")),
                row(
                    b,
                    "theme_settings.harbour",
                    saved(json!({ "accent": b_accent })),
                ),
                row(c, DEFAULT_THEME_KEY, json!("harbour")),
                row(
                    c,
                    "theme_settings.harbour",
                    saved(json!({ "accent": "#0055aa" })),
                ),
                row(d, DEFAULT_THEME_KEY, json!("harbour")),
                row(
                    d,
                    "theme_settings.harbour",
                    saved(json!({ "custom_palette": own.clone(), "density": a_density })),
                ),
            ]
        };
        let palette = |map: &ThemeMap, tenant| map.site(tenant).palette.clone().unwrap();
        let first = build_map(&themes, &rows("regular", "#0055aa"));
        assert_eq!(first.site(a).settings.accent.as_deref(), Some("#0055aa"));
        assert!(
            Arc::ptr_eq(&palette(&first, a), &palette(&first, c)),
            "one adjustment for one palette and accent"
        );

        let second = build_map_reusing(&themes, &rows("airy", "#aa3300"), Some(&first));
        assert!(Arc::ptr_eq(&palette(&first, a), &palette(&second, a)));
        assert!(Arc::ptr_eq(&palette(&first, c), &palette(&second, c)));
        assert_eq!(palette(&first, d).palette.id, crate::theme::derive::ID);
        assert!(
            Arc::ptr_eq(&palette(&first, d), &palette(&second, d)),
            "own colours unchanged: not derived again"
        );
        assert_ne!(
            first.site(a).sheet.sha256,
            second.site(a).sheet.sha256,
            "its other settings changed, so its sheet is compiled again"
        );
        assert!(!Arc::ptr_eq(&palette(&first, b), &palette(&second, b)));
        assert_eq!(
            *palette(&second, b),
            SheetPalette::new(&themes[1].schema, &second.site(b).settings).unwrap(),
            "a changed accent is adjusted again"
        );
    }

    #[test]
    fn a_missing_themes_offered_offers_every_theme_but_the_extra_only_ones() {
        let themes = themes();
        assert_eq!(
            offered_names(&themes, None),
            vec!["stock", "bolina", "cronaca"]
        );
        let offered = vec!["cronaca".to_string(), "kernelnews".into(), "gone".into()];
        assert_eq!(
            offered_names(&themes, Some(&offered)),
            vec!["cronaca"],
            "an extra_only or uninstalled name in a stored list is never offered"
        );
        assert_eq!(
            available_to_site(
                &themes,
                Some(&offered),
                &["kernelnews".into(), "gone".into()]
            ),
            vec!["cronaca", "kernelnews"]
        );
        let e = check_site_choice(&themes, Some(&offered), &[], "bolina").unwrap_err();
        assert_eq!(
            e,
            "The theme bolina is not offered to this site. The themes offered are: cronaca."
        );
        let e = check_site_choice(&themes, None, &[], "gone").unwrap_err();
        assert!(e.starts_with("The theme gone is not installed."), "{e}");
        assert!(e.contains("stock, bolina, cronaca"), "{e}");
        assert!(check_site_choice(&themes, None, &[], "kernelnews").is_err());
        assert!(check_site_choice(&themes, None, &["kernelnews".into()], "kernelnews").is_ok());
    }

    #[test]
    fn resolution_falls_back_to_the_network_default_then_stock() {
        let themes = themes();
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let c = Uuid::now_v7();
        let d = Uuid::now_v7();
        let rows = vec![
            // A site row for a network key changes nothing. Listed first, so
            // a read that ignored the tenant would find these.
            row(d, NETWORK_DEFAULT_KEY, json!("bolina")),
            row(d, THEMES_OFFERED_KEY, json!(["bolina"])),
            row(
                DEFAULT_TENANT_ID,
                THEMES_OFFERED_KEY,
                json!(["stock", "cronaca"]),
            ),
            row(DEFAULT_TENANT_ID, NETWORK_DEFAULT_KEY, json!("cronaca")),
            // Offered: its own.
            row(a, DEFAULT_THEME_KEY, json!("stock")),
            // Not offered: the network default.
            row(b, DEFAULT_THEME_KEY, json!("bolina")),
            // Its own extra.
            row(c, DEFAULT_THEME_KEY, json!("kernelnews")),
            row(c, THEMES_EXTRA_KEY, json!(["kernelnews"])),
            // Not installed: the network default.
            row(d, DEFAULT_THEME_KEY, json!("removed")),
        ];
        let map = build_map(&themes, &rows);
        assert_eq!(map.site(a).theme, "stock");
        assert_eq!(map.site(b).theme, "cronaca");
        assert_eq!(map.site(c).theme, "kernelnews");
        assert_eq!(map.site(d).theme, "cronaca");
        assert_eq!(map.site(Uuid::now_v7()).theme, "cronaca", "no row at all");

        // The network default withdrawn from themes_offered: stock for every
        // site relying on it.
        let mut withdrawn = rows.clone();
        withdrawn[2] = row(
            DEFAULT_TENANT_ID,
            THEMES_OFFERED_KEY,
            json!(["stock", "bolina"]),
        );
        let map = build_map(&themes, &withdrawn);
        assert_eq!(map.site(b).theme, "bolina", "now offered");
        assert_eq!(map.site(d).theme, "stock");
        assert_eq!(map.site(Uuid::now_v7()).theme, "stock");

        // An extra_only network default is never used.
        let map = build_map(
            &themes,
            &[row(
                DEFAULT_TENANT_ID,
                NETWORK_DEFAULT_KEY,
                json!("kernelnews"),
            )],
        );
        assert_eq!(map.fallback.theme, "stock");

        // Nothing stored at all: a single site install is stock, as before;
        // its own theme_default is used as before.
        let map = build_map(&themes, &[]);
        assert_eq!(map.site(DEFAULT_TENANT_ID).theme, "stock");
        let map = build_map(
            &themes,
            &[row(DEFAULT_TENANT_ID, DEFAULT_THEME_KEY, json!("bolina"))],
        );
        assert_eq!(map.site(DEFAULT_TENANT_ID).theme, "bolina");
        assert_eq!(
            map.site(a).theme,
            "stock",
            "another site never gets the default tenant's choice"
        );
    }

    /// The map links this binary's compilation of the settings it holds,
    /// whatever hash is stored; a stored row that is not that hash from this
    /// compiler is marked to be stored when the site has saved settings; a
    /// malformed row is ignored.
    #[test]
    fn the_map_links_only_the_hash_of_the_settings_it_holds() {
        use super::super::compile::{COMPILER, compile, sheet_hash};
        let themes = vec![ThemeInfo::stock()];
        let a = Uuid::now_v7();
        let stored = "c".repeat(64);
        let settings = json!({ "v": 1, "values": { "density": "airy" } });
        let compiled = {
            let (s, _) = ThemeSettings::read(&ThemeInfo::stock().schema, &settings);
            let palette = SheetPalette::new(&themes[0].schema, &s).unwrap();
            sheet_hash(&compile(&s, Some(&palette), None))
        };
        let with_css = |css: Value| {
            build_map(
                &themes,
                &[
                    row(a, "theme_settings.stock", settings.clone()),
                    row(a, "theme_css.stock", css),
                ],
            )
        };
        // The row this compiler wrote for these settings: linked, current.
        let map = with_css(json!({ "sha256": compiled, "compiler": COMPILER, "settings_rev": 4 }));
        let sheet = &map.site(a).sheet;
        assert_eq!(sheet.sha256, compiled);
        assert_eq!(sheet.settings_rev, 4);
        assert!(!sheet.needs_store);

        // A row at this compiler whose hash is not these settings' (a config
        // import wrote it back beside other settings): never linked.
        let map = with_css(json!({ "sha256": stored, "compiler": COMPILER, "settings_rev": 4 }));
        let sheet = &map.site(a).sheet;
        assert_eq!(
            sheet.sha256, compiled,
            "a hash of other settings is not linked"
        );
        assert_eq!(sheet.settings_rev, 4);
        assert!(sheet.needs_store);

        let map =
            with_css(json!({ "sha256": stored, "compiler": COMPILER + 1, "settings_rev": 4 }));
        let sheet = &map.site(a).sheet;
        assert_eq!(
            sheet.sha256, compiled,
            "another compiler's hash is not linked"
        );
        assert_eq!(sheet.settings_rev, 4);
        assert!(sheet.needs_store);

        for bad in [
            json!({ "sha256": "</style>", "compiler": COMPILER, "settings_rev": 1 }),
            json!({ "sha256": stored.to_uppercase(), "compiler": COMPILER, "settings_rev": 1 }),
            json!("x"),
        ] {
            let sheet = with_css(bad.clone()).site(a).sheet.clone();
            assert_eq!(sheet.sha256, compiled, "{bad}");
            assert_eq!(sheet.settings_rev, 0, "{bad}");
        }

        // Settings saved before part (c), no row: compiled, stored on serve.
        let map = build_map(&themes, &[row(a, "theme_settings.stock", settings.clone())]);
        assert_eq!(map.site(a).sheet.sha256, compiled);
        assert!(map.site(a).sheet.needs_store);
        // Nothing saved: the defaults' sheet, nothing to store.
        let schema = &themes[0].schema;
        let palette = SheetPalette::new(schema, &schema.defaults).unwrap();
        let defaults = sheet_hash(&compile(&schema.defaults, Some(&palette), None));
        let map = build_map(&themes, &[row(a, DEFAULT_THEME_KEY, json!("stock"))]);
        assert_eq!(map.site(a).sheet.sha256, defaults);
        assert!(!map.site(a).sheet.needs_store);
        assert_eq!(map.site(Uuid::now_v7()).sheet.sha256, defaults);
        assert!(is_theme_key("theme_css.stock"));
    }

    #[test]
    fn a_sites_settings_are_its_own_and_read_per_field() {
        let mut bolina = theme("bolina", false);
        bolina.schema.options.post_list = vec![
            super::super::settings::PostList::Log,
            super::super::settings::PostList::Cards,
        ];
        bolina.schema.defaults.post_list = Some(super::super::settings::PostList::Log);
        let themes = vec![ThemeInfo::stock(), bolina];
        let a = Uuid::now_v7();
        let rows = vec![
            row(DEFAULT_TENANT_ID, DEFAULT_THEME_KEY, json!("bolina")),
            row(
                DEFAULT_TENANT_ID,
                "theme_settings.bolina",
                json!({ "v": 1, "values": { "scheme": "dark", "post_list": "cards" } }),
            ),
            row(a, DEFAULT_THEME_KEY, json!("bolina")),
            row(
                a,
                "theme_settings.bolina",
                json!({ "v": 1, "values": { "post_list": "grid", "scheme": "light" } }),
            ),
        ];
        let map = build_map(&themes, &rows);
        let mine = &map.site(a).settings;
        assert_eq!(mine.scheme, super::super::settings::Scheme::Light);
        assert_eq!(
            mine.post_list,
            Some(super::super::settings::PostList::Log),
            "the bad field is the default, not the default tenant's cards"
        );
        let b = Uuid::now_v7();
        assert_eq!(
            map.site(b).settings.scheme,
            ThemeInfo::stock().schema.defaults.scheme,
            "a site with nothing stored has stock defaults, not the default tenant's"
        );
    }
}
