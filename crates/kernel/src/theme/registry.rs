//! The theme registry (B108): the stock theme plus every theme a deployment
//! provides.
//!
//! The stock theme is the template search path the kernel has always loaded
//! (`TEMPLATES_DIR`, after the enabled plugins' `templates/` directories). A
//! further theme is a directory under one of the `THEMES_DIR` search path
//! entries (default `./themes`), found the same way the template search path
//! is: entries in order, a later entry's theme replacing an earlier one of the
//! same name. A theme directory holds
//!
//! - `theme.toml`: `name`, `description`, and optionally `screenshot` and
//!   `screenshot_dark`, files in the theme directory;
//! - `templates/`: templates laid over the stock theme's, so a template the
//!   theme does not provide falls back to the stock one;
//! - `static/`: files served at `/static/themes/<machine name>/…`.
//!
//! The directory's name is the theme's machine name. A directory without a
//! readable manifest, or whose name is not `[a-z0-9_-]+`, is skipped with a
//! warning, so one broken theme cannot stop the server.
//!
//! Since themes part (b) `theme.toml` may also name a `base` theme it
//! extends (templates and static files fall back along the chain to stock,
//! at most [`MAX_DEPTH`] deep, resolved through the discovered list only),
//! `extra_only`, a font budget, and the settings it offers (`[options]`,
//! `[defaults]`, `[[palettes]]`, checked against `theme::settings`, each
//! palette's OKLCH token sets since part (d) by `theme::palette`), and
//! since B478b the display tokens (`[breakpoints]`, `[gap_scale]`,
//! `color_tokens`, checked by `theme::tokens`). Every key is optional, so a
//! theme written before still loads unchanged, except that since part (d) a
//! palette must carry its token sets.
//!
//! Which theme each site uses is stored in `site_config` (`theme_default`
//! per site, `theme_admin` for the network; see `theme::choice`), read at
//! start and kept in the engine; the appearance screen changes the default
//! tenant's there and on every other server through the `Themes` cache
//! generation, without a restart.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The stock theme's machine name.
pub const STOCK: &str = "stock";

/// `site_config` key: the theme for every page outside `/admin`.
pub const DEFAULT_THEME_KEY: &str = "theme_default";

/// `site_config` key: the theme for `/admin` pages. Absent or empty means the
/// stock theme, which is what the administration pages were built for.
pub const ADMIN_THEME_KEY: &str = "theme_admin";

/// One theme as the appearance screen lists it.
#[derive(Debug, Clone, Serialize)]
pub struct ThemeInfo {
    /// The directory name; `stock` for the stock theme.
    pub machine_name: String,
    pub name: String,
    pub description: String,
    /// The screenshot's file name within the theme directory, if it has one.
    pub screenshot: Option<String>,
    /// The dark mode screenshot's file name, the same way (`screenshot_dark`).
    pub screenshot_dark: Option<String>,
    /// The theme directory; `None` for the stock theme.
    #[serde(skip)]
    pub dir: Option<PathBuf>,
    /// The gallery's one line (`for` in `theme.toml`).
    pub for_line: String,
    /// The theme this one extends: `stock`, or another theme's machine name.
    pub base: String,
    /// Offered to a site only through that site's `themes_extra`.
    pub extra_only: bool,
    /// Why the theme declares a font budget over the default.
    pub font_budget_reason: String,
    /// What its settings are checked against, its base's combined in.
    pub schema: super::settings::ThemeSchema,
    /// The regions tiles can be placed in: its base's, then its own
    /// (`[[regions]]`); the standard set for the stock theme.
    pub regions: Vec<super::regions::Region>,
    /// The tiles it places on a site that first uses it (`[[tiles]]`): its
    /// own, and the standard menus' (`services::standard_menus`), which every
    /// theme places as its base does unless it declares a tile of the name.
    pub tiles: Vec<super::default_tiles::DefaultTile>,
    /// How wide its page is and where its sidebars stand beside the content
    /// (`[page_layout]`): its own, not its base's.
    pub page_layout: super::page_layout::PageLayout,
    /// The theme directories its templates and static files are looked up
    /// in, the furthest base first and this theme last; empty for stock.
    #[serde(skip)]
    pub chain: Vec<PathBuf>,
}

impl Default for ThemeInfo {
    fn default() -> Self {
        Self::stock()
    }
}

impl ThemeInfo {
    /// The stock theme.
    pub fn stock() -> Self {
        Self {
            machine_name: STOCK.to_string(),
            name: "Trovato".to_string(),
            description: "The stock theme the kernel ships, and the one every other theme falls \
                          back to for a template it does not provide."
                .to_string(),
            screenshot: None,
            screenshot_dark: None,
            dir: None,
            for_line: String::new(),
            base: STOCK.to_string(),
            extra_only: false,
            font_budget_reason: String::new(),
            schema: super::settings::ThemeSchema::default(),
            regions: super::regions::standard(),
            tiles: crate::services::standard_menus::placements(),
            page_layout: super::page_layout::PageLayout::stock(),
            chain: Vec::new(),
        }
    }

    /// Its `templates/` directory, for a theme that is not the stock one.
    pub fn templates_dir(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("templates"))
    }

    /// Its `static/` directory, for a theme that is not the stock one.
    pub fn static_dir(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join("static"))
    }

    /// The theme directories along its `base` chain, the furthest base first
    /// and this theme last. A theme built by hand (a test) with no chain is
    /// its own directory alone.
    pub fn chain_dirs(&self) -> Vec<PathBuf> {
        if !self.chain.is_empty() {
            return self.chain.clone();
        }
        self.dir.iter().cloned().collect()
    }

    /// The `templates/` directories along the chain, lowest precedence first.
    pub fn chain_templates_dirs(&self) -> Vec<PathBuf> {
        self.chain_dirs()
            .into_iter()
            .map(|d| d.join("templates"))
            .collect()
    }

    /// The `static/` directories along the chain, lowest precedence first.
    pub fn chain_static_dirs(&self) -> Vec<PathBuf> {
        self.chain_dirs()
            .into_iter()
            .map(|d| d.join("static"))
            .collect()
    }

    /// The screenshot's path on disk, if it has one that stays inside the
    /// theme directory.
    pub fn screenshot_path(&self) -> Option<PathBuf> {
        self.theme_file(self.screenshot.as_deref())
    }

    /// The dark mode screenshot's path, as [`Self::screenshot_path`].
    pub fn screenshot_dark_path(&self) -> Option<PathBuf> {
        self.theme_file(self.screenshot_dark.as_deref())
    }

    fn theme_file(&self, file: Option<&str>) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        let file = file.filter(|f| is_safe_relative(f))?;
        Some(dir.join(file))
    }
}

/// `theme.toml`. Every key but `name` is optional, so a theme written
/// before part (b) loads unchanged. Unknown top level keys are ignored, as
/// they always were; `[options]` and `[defaults]` refuse unknown keys,
/// since a theme cannot invent an option.
#[derive(Debug, Deserialize)]
struct Manifest {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    screenshot: Option<String>,
    #[serde(default)]
    screenshot_dark: Option<String>,
    #[serde(default, rename = "for")]
    for_line: String,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    extra_only: bool,
    #[serde(default)]
    font_budget_kb: Option<u32>,
    #[serde(default)]
    font_budget_reason: String,
    #[serde(default)]
    font_code: Option<super::settings::FontId>,
    #[serde(default)]
    titles_per_page: Option<u32>,
    /// `lead_photo = true`: the theme's front page draws the lead item's
    /// photo itself (`front_hero`), so the list leaves that item out.
    #[serde(default)]
    lead_photo: Option<bool>,
    #[serde(default)]
    signature: Option<super::settings::Signature>,
    #[serde(default)]
    options: super::settings::ManifestOptions,
    #[serde(default)]
    defaults: super::settings::SettingsInput,
    #[serde(default)]
    palettes: Vec<super::palette::ManifestPalette>,
    /// `[[regions]]`: regions this theme adds to its base's.
    #[serde(default)]
    regions: Vec<super::regions::ManifestRegion>,
    /// `[[tiles]]`: tiles placed on a site the first time it uses the theme.
    #[serde(default)]
    tiles: Vec<super::default_tiles::DefaultTile>,
    /// `[page_layout]`: the widths its stylesheet lays the page out in.
    #[serde(default)]
    page_layout: super::page_layout::PageLayout,
    /// `[breakpoints]`, `[gap_scale]` and `color_tokens` (B478b).
    #[serde(flatten)]
    tokens: super::tokens::ManifestTokens,
}

impl Manifest {
    /// The settings, each palette's token sets parsed and checked.
    fn settings(&self) -> Result<super::settings::ManifestSettings, String> {
        Ok(super::settings::ManifestSettings {
            options: self.options.clone(),
            defaults: self.defaults.clone(),
            palettes: self
                .palettes
                .iter()
                .cloned()
                .map(super::palette::ManifestPalette::check)
                .collect::<Result<_, _>>()?,
            font_budget_kb: self.font_budget_kb,
            font_budget_reason: self.font_budget_reason.clone(),
            font_code: self.font_code,
            titles_per_page: self.titles_per_page,
            signature: self.signature,
            lead_photo: self.lead_photo,
            tokens: self.tokens.clone(),
        })
    }
}

/// The longest `base` chain, counting the theme and stock: child, base,
/// stock.
pub const MAX_DEPTH: usize = 3;

/// Whether `name` may be a theme's machine name.
pub fn is_machine_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != STOCK
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// A relative path with no `..`, no root and no NUL.
pub fn is_safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Every theme: the stock theme first, then each theme found under
/// `themes_dirs`, sorted by name. A later search path entry's theme replaces
/// an earlier one with the same machine name. A theme refused at discovery
/// is left out (see [`discover_with_refusals`]).
pub fn discover(themes_dirs: &[PathBuf]) -> Vec<ThemeInfo> {
    discover_with_refusals(themes_dirs).0
}

/// [`discover`], with the themes refused at discovery and why: a manifest
/// whose options or defaults the kernel schema refuses, or whose `base`
/// is unknown, refused, part of a cycle or more than [`MAX_DEPTH`] deep.
/// Each is logged once at `warn`. A directory whose `theme.toml` does not
/// parse at all is skipped with a warning, as it always was.
pub fn discover_with_refusals(
    themes_dirs: &[PathBuf],
) -> (Vec<ThemeInfo>, Vec<(ThemeInfo, String)>) {
    let mut found: Vec<(ThemeInfo, Manifest)> = Vec::new();
    for root in themes_dirs {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(machine_name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string)
            else {
                continue;
            };
            if !is_machine_name(&machine_name) {
                tracing::warn!(dir = %dir.display(), "skipping a theme whose directory name is not a machine name");
                continue;
            }
            let manifest = match std::fs::read_to_string(dir.join("theme.toml"))
                .map_err(anyhow::Error::from)
                .and_then(|text| toml::from_str::<Manifest>(&text).map_err(anyhow::Error::from))
            {
                Ok(manifest) => manifest,
                Err(e) => {
                    tracing::warn!(dir = %dir.display(), error = %e, "skipping a theme without a readable theme.toml");
                    continue;
                }
            };
            let info = ThemeInfo {
                machine_name: machine_name.clone(),
                name: if manifest.name.trim().is_empty() {
                    machine_name.clone()
                } else {
                    manifest.name.clone()
                },
                description: manifest.description.clone(),
                screenshot: manifest.screenshot.clone().filter(|s| is_safe_relative(s)),
                screenshot_dark: manifest
                    .screenshot_dark
                    .clone()
                    .filter(|s| is_safe_relative(s)),
                dir: Some(dir),
                for_line: manifest.for_line.clone(),
                base: manifest.base.clone().unwrap_or_else(|| STOCK.to_string()),
                extra_only: manifest.extra_only,
                font_budget_reason: manifest.font_budget_reason.clone(),
                schema: super::settings::ThemeSchema::default(),
                regions: super::regions::standard(),
                tiles: Vec::new(),
                page_layout: manifest.page_layout.clone(),
                chain: Vec::new(),
            };
            found.retain(|(t, _)| t.machine_name != machine_name);
            found.push((info, manifest));
        }
    }

    let (mut themes, mut refused) = resolve_bases(found);
    for (info, reason) in &refused {
        tracing::warn!(theme = %info.machine_name, reason = %reason, "a theme is refused");
    }
    themes.sort_by(|a, b| a.name.cmp(&b.name));
    refused.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    let mut all = vec![ThemeInfo::stock()];
    all.extend(themes);
    (all, refused)
}

/// Resolve every theme's `base` through the discovered list only (never a
/// path), combining each schema with its base's. Returns the themes that
/// resolve and the ones refused, with the reason.
fn resolve_bases(found: Vec<(ThemeInfo, Manifest)>) -> (Vec<ThemeInfo>, Vec<(ThemeInfo, String)>) {
    use std::collections::HashMap;
    let by_name: HashMap<String, usize> = found
        .iter()
        .enumerate()
        .map(|(i, (t, _))| (t.machine_name.clone(), i))
        .collect();
    let mut done: HashMap<String, Result<ThemeInfo, String>> = HashMap::new();

    /// Walk `index`'s base names, without resolving any of them, at most
    /// one step past the deepest chain allowed: a cycle or a chain too deep
    /// is refused here, so the resolution below never recurses more than
    /// [`MAX_DEPTH`] themes deep, however the manifests are written. A base
    /// that is not a machine name or not installed ends the walk; resolving
    /// says why.
    fn check_chain(
        index: usize,
        found: &[(ThemeInfo, Manifest)],
        by_name: &HashMap<String, usize>,
    ) -> Result<(), String> {
        let mut names = vec![found[index].0.machine_name.as_str()];
        let mut base = found[index].0.base.as_str();
        while base != STOCK {
            if names.contains(&base) {
                names.push(base);
                return Err(format!("its base chain is a cycle: {}", names.join(" -> ")));
            }
            let Some(&next) = by_name.get(base) else {
                return Ok(());
            };
            // The themes so far, this base and stock.
            if names.len() + 2 > MAX_DEPTH {
                return Err(format!(
                    "its base chain is deeper than {MAX_DEPTH} (theme, base, stock)"
                ));
            }
            names.push(base);
            base = found[next].0.base.as_str();
        }
        Ok(())
    }

    fn resolve(
        index: usize,
        found: &[(ThemeInfo, Manifest)],
        by_name: &HashMap<String, usize>,
        done: &mut HashMap<String, Result<ThemeInfo, String>>,
    ) -> Result<ThemeInfo, String> {
        let (info, manifest) = &found[index];
        if let Some(result) = done.get(&info.machine_name) {
            return result.clone();
        }
        let result = (|| {
            check_chain(index, found, by_name)?;
            let base = info.base.as_str();
            let (base_schema, base_chain, base_is_stock, base_regions, base_tiles) =
                if base == STOCK {
                    (
                        super::settings::ThemeSchema::default(),
                        Vec::new(),
                        true,
                        super::regions::standard(),
                        crate::services::standard_menus::placements(),
                    )
                } else {
                    if !is_machine_name(base) {
                        return Err(format!("its base {base:?} is not a theme machine name"));
                    }
                    let Some(&base_index) = by_name.get(base) else {
                        return Err(format!("its base {base} is not installed"));
                    };
                    let parent = resolve(base_index, found, by_name, done)
                        .map_err(|_| format!("its base {base} is refused"))?;
                    (
                        parent.schema.clone(),
                        parent.chain_dirs(),
                        false,
                        parent.regions.clone(),
                        parent.tiles.clone(),
                    )
                };
            let schema = manifest.settings()?.apply(&base_schema, base_is_stock)?;
            let regions = super::regions::combine(&base_regions, &manifest.regions)?;
            super::default_tiles::check(&manifest.tiles, &regions)?;
            let mut tiles = manifest.tiles.clone();
            tiles.extend(base_tiles.into_iter().filter(|tile| {
                crate::services::standard_menus::of_tile(&tile.machine_name).is_some()
                    && !manifest
                        .tiles
                        .iter()
                        .any(|own| own.machine_name == tile.machine_name)
            }));
            manifest.page_layout.check(&regions)?;
            let mut chain = base_chain;
            chain.extend(info.dir.clone());
            Ok(ThemeInfo {
                schema,
                regions,
                tiles,
                chain,
                ..info.clone()
            })
        })();
        done.insert(info.machine_name.clone(), result.clone());
        result
    }

    let mut themes = Vec::new();
    let mut refused = Vec::new();
    for index in 0..found.len() {
        match resolve(index, &found, &by_name, &mut done) {
            Ok(info) => themes.push(info),
            Err(reason) => refused.push((found[index].0.clone(), reason)),
        }
    }
    (themes, refused)
}

/// Read every site's stored theme choice and settings and apply them to
/// `engine` (`theme::choice::build_map`). A missing or unreadable choice, or
/// a theme that is no longer installed or offered, resolves as
/// `theme::choice` says, down to the stock theme. `false` when the rows
/// could not be read: the themes in use are kept.
pub async fn load_active(pool: &sqlx::PgPool, engine: &super::ThemeEngine) -> bool {
    let _applying = engine.lock_applying().await;
    // One read of every theme row: a save on another server commits its
    // keys in one transaction and bumps `Themes` after it commits, so a
    // rebuild that read across that commit is replaced on this server's
    // next poll.
    super::choice::rebuild_locked(pool, engine).await
}

/// Store the theme choice, apply it here, and tell every other server.
pub async fn save_active(
    pool: &sqlx::PgPool,
    engine: &super::ThemeEngine,
    active: &super::ActiveThemes,
) -> anyhow::Result<()> {
    {
        // A reload that read the previous choice must not apply it after this
        // save has applied the new one (see `ThemeEngine::lock_applying`).
        let _applying = engine.lock_applying().await;
        // One transaction for the pair: two separate writes could leave half
        // a choice stored when the second failed, and showed it to any other
        // server reading between them.
        let tenant = crate::models::tenant::DEFAULT_TENANT_ID;
        let mut tx = pool.begin().await?;
        // Rows written without a revision go into history before this save.
        super::site_theme::record(&mut tx, tenant, None).await?;
        crate::models::SiteConfig::set_in(
            &mut *tx,
            DEFAULT_THEME_KEY,
            serde_json::json!(active.default),
            tenant,
        )
        .await?;
        crate::models::SiteConfig::set_in(
            &mut *tx,
            ADMIN_THEME_KEY,
            serde_json::json!(active.admin),
            tenant,
        )
        .await?;
        let note = format!("Chose {}", active.default);
        super::site_theme::record(&mut tx, tenant, Some(&note)).await?;
        tx.commit().await?;
        // Rebuild from what is stored, so the default tenant keeps the
        // settings it saved for the theme it now uses. If the read fails,
        // apply the choice with that theme's defaults; the `Themes` bump below
        // has the generation watcher rebuild once the store answers again.
        if !super::choice::rebuild_locked(pool, engine).await {
            engine.set_active(active.clone());
        }
    }
    // What `SiteConfig::set` tells the other servers, once for the pair.
    crate::cache::generation::bump(crate::cache::generation::CacheKind::SiteConfig);
    crate::cache::generation::bump(crate::cache::generation::CacheKind::Themes);
    crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn theme(root: &Path, name: &str, manifest: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(dir.join("templates")).unwrap();
        std::fs::write(dir.join("theme.toml"), manifest).unwrap();
    }

    #[test]
    fn discovery_finds_themes_with_manifests_and_later_roots_win() {
        let base =
            std::env::temp_dir().join(format!("b108_themes_{}", uuid::Uuid::now_v7().simple()));
        let (a, b) = (base.join("a"), base.join("b"));
        theme(
            &a,
            "lake",
            "name = \"Lake\"\ndescription = \"Blue\"\nscreenshot = \"shot.png\"\n",
        );
        theme(&a, "forest", "name = \"Forest\"\n");
        theme(&b, "lake", "name = \"Lake two\"\n");
        theme(&a, "Bad Name", "name = \"x\"\n");
        theme(&a, "nomanifest", "");
        std::fs::remove_file(a.join("nomanifest/theme.toml")).unwrap();
        theme(
            &a,
            "escape",
            "name = \"Escape\"\nscreenshot = \"../../etc/passwd\"\n",
        );

        let themes = discover(&[a.clone(), b.clone(), base.join("missing")]);
        let names: Vec<&str> = themes.iter().map(|t| t.machine_name.as_str()).collect();
        assert_eq!(names, vec!["stock", "escape", "forest", "lake"]);
        let lake = themes.iter().find(|t| t.machine_name == "lake").unwrap();
        assert_eq!(lake.name, "Lake two", "the later root wins");
        let escape = themes.iter().find(|t| t.machine_name == "escape").unwrap();
        assert!(
            escape.screenshot.is_none(),
            "a screenshot outside the theme is dropped"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    fn scratch(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("{label}_{}", uuid::Uuid::now_v7().simple()))
    }

    /// Themes part (b): `[options]`, `[defaults]`, `[[palettes]]`, `base`,
    /// `extra_only` and the font budget parse, and a theme with none of them
    /// loads exactly as before.
    #[test]
    fn a_manifest_with_settings_parses_and_one_without_loads_unchanged() {
        use super::super::settings::*;
        let root = scratch("bg27b_parse");
        theme(
            &root,
            "bolina",
            &format!(
                r#"name = "Bolina"
description = "A logbook."
for = "Sailing logs"
base = "stock"
extra_only = true
font_budget_kb = 240
font_budget_reason = "Literata roman and italic"

[options]
sidebar = ["none", "right"]
fonts = ["literata"]
header_style = ["plain", "photo"]
post_list = ["log", "cards", "full"]
featured_images = ["on", "off"]

[defaults]
palette = "bonaccia"
font_body = "literata"
post_list = "cards"

{}"#,
                crate::theme::palette::tests::harbour_palettes_toml()
            ),
        );
        theme(&root, "plain", "name = \"Plain\"\ndescription = \"Old\"\n");
        let (themes, refused) = discover_with_refusals(std::slice::from_ref(&root));
        assert!(refused.is_empty(), "{refused:?}");
        let bolina = themes.iter().find(|t| t.machine_name == "bolina").unwrap();
        assert!(bolina.extra_only);
        assert_eq!(bolina.for_line, "Sailing logs");
        assert_eq!(bolina.schema.font_budget_kb, 240);
        assert_eq!(bolina.schema.options.post_list.len(), 3);
        assert_eq!(bolina.schema.defaults.post_list, Some(PostList::Cards));
        assert_eq!(
            bolina.schema.defaults.header_style,
            Some(HeaderStyle::Plain)
        );
        assert_eq!(bolina.schema.defaults.palette.as_deref(), Some("bonaccia"));
        assert!(
            bolina.schema.options.fonts.contains(&FontId::SystemSerif),
            "always offered"
        );

        let plain = themes.iter().find(|t| t.machine_name == "plain").unwrap();
        assert_eq!(plain.base, STOCK);
        assert!(!plain.extra_only);
        // Stock's schema without its palette: the kernel's defaults.
        let expected = ThemeSchema {
            palettes: Vec::new(),
            defaults: ThemeSettings::kernel_defaults(),
            ..ThemeSchema::default()
        };
        assert_eq!(plain.schema, expected);
        assert_eq!(plain.chain, vec![root.join("plain")]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// B478b: `[breakpoints]`, `[gap_scale]` and `color_tokens` parse, a
    /// child inherits what it does not declare, a theme declaring none has
    /// the stock tokens, and a bad declaration refuses the theme.
    #[test]
    fn a_manifest_declares_display_tokens_and_a_child_inherits_them() {
        use super::super::tokens::{Breakpoint, ThemeTokens};
        let root = scratch("b478b_tokens");
        theme(
            &root,
            "lake",
            "name = \"Lake\"\ncolor_tokens = [\"brand\"]\n[breakpoints]\nsm = 600\nlg = 1100\n\
             [gap_scale]\nxl = 3\n",
        );
        theme(
            &root,
            "pond",
            "name = \"Pond\"\nbase = \"lake\"\ncolor_tokens = [\"reed\"]\n",
        );
        theme(
            &root,
            "shrinking",
            "name = \"S\"\n[breakpoints]\nsm = 900\nmd = 700\n",
        );
        theme(&root, "plain", "name = \"Plain\"\n");
        let (themes, refused) = discover_with_refusals(std::slice::from_ref(&root));
        let get = |name: &str| themes.iter().find(|t| t.machine_name == name).unwrap();
        let lake = &get("lake").schema.tokens;
        assert_eq!(
            lake.breakpoints,
            vec![(Breakpoint::Sm, 600), (Breakpoint::Lg, 1100)]
        );
        assert_eq!(lake.gaps.last().unwrap(), &("xl".to_string(), 3.0));
        let pond = &get("pond").schema.tokens;
        assert_eq!(pond.breakpoints, lake.breakpoints, "inherited");
        assert!(pond.has_color("brand") && pond.has_color("reed"));
        assert_eq!(get("plain").schema.tokens, ThemeTokens::default());
        assert!(
            refused
                .iter()
                .any(|(t, r)| t.machine_name == "shrinking" && r.contains("wider")),
            "{refused:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// A value outside the kernel enum, more than three structural values or
    /// a default outside its own list refuses the theme with its reason.
    #[test]
    fn a_manifest_the_schema_refuses_is_refused_with_its_reason() {
        let root = scratch("bg27b_refuse");
        theme(
            &root,
            "carousel",
            "name = \"C\"\n[options]\npost_list = [\"carousel\"]\n",
        );
        theme(
            &root,
            "four",
            "name = \"F\"\n[options]\npost_list = [\"log\", \"cards\", \"full\", \"dense\"]\n",
        );
        theme(
            &root,
            "outside",
            "name = \"O\"\n[options]\npost_list = [\"log\"]\n[defaults]\npost_list = \"grid\"\n",
        );
        theme(
            &root,
            "invented",
            "name = \"I\"\n[options]\nlogo = [\"x\"]\n",
        );
        theme(
            &root,
            "pale",
            "name = \"P\"\n[[palettes]]\nid = \"bare\"\nname = \"Bare\"\n",
        );
        theme(&root, "fine", "name = \"Fine\"\n");
        let (themes, refused) = discover_with_refusals(std::slice::from_ref(&root));
        let names: Vec<&str> = themes.iter().map(|t| t.machine_name.as_str()).collect();
        assert_eq!(names, vec!["stock", "fine"]);
        let reason = |name: &str| {
            refused
                .iter()
                .find(|(t, _)| t.machine_name == name)
                .map(|(_, r)| r.clone())
        };
        // A value outside the enum, or an invented option, does not parse:
        // skipped with a warning, as a manifest that does not parse always
        // was.
        assert!(reason("carousel").is_none() && !names.contains(&"carousel"));
        assert!(reason("invented").is_none() && !names.contains(&"invented"));
        assert!(reason("four").unwrap().contains("at most 3"), "{refused:?}");
        assert!(
            reason("outside").unwrap().starts_with("[defaults]"),
            "{refused:?}"
        );
        assert_eq!(
            reason("pale").as_deref(),
            Some("palette bare has no light token set")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// `base`: templates and static files along the chain, a cycle, depth
    /// over 3, an unknown or malformed base each refused with the reason,
    /// and a child that adds an option refused.
    #[test]
    fn base_chains_resolve_through_the_discovered_list_only() {
        let root = scratch("bg27b_base");
        theme(
            &root,
            "parent",
            "name = \"Parent\"\n[options]\npost_list = [\"log\", \"cards\"]\n",
        );
        theme(
            &root,
            "child",
            "name = \"Child\"\nbase = \"parent\"\n[options]\npost_list = [\"cards\"]\n",
        );
        theme(&root, "grandchild", "name = \"Grand\"\nbase = \"child\"\n");
        theme(&root, "ping", "name = \"Ping\"\nbase = \"pong\"\n");
        theme(&root, "pong", "name = \"Pong\"\nbase = \"ping\"\n");
        theme(&root, "orphan", "name = \"Orphan\"\nbase = \"missing\"\n");
        theme(&root, "escape", "name = \"Escape\"\nbase = \"../parent\"\n");
        theme(
            &root,
            "adds",
            "name = \"Adds\"\nbase = \"parent\"\n[options]\nsidebar = [\"left\"]\n",
        );
        theme(
            &root,
            "under_orphan",
            "name = \"Under\"\nbase = \"orphan\"\n",
        );
        let (themes, refused) = discover_with_refusals(std::slice::from_ref(&root));
        let names: Vec<&str> = themes.iter().map(|t| t.machine_name.as_str()).collect();
        assert_eq!(names, vec!["stock", "child", "parent"]);
        let child = themes.iter().find(|t| t.machine_name == "child").unwrap();
        assert_eq!(child.chain, vec![root.join("parent"), root.join("child")]);
        assert_eq!(
            child.chain_templates_dirs(),
            vec![root.join("parent/templates"), root.join("child/templates")]
        );
        assert_eq!(
            child.schema.defaults.post_list,
            Some(super::super::settings::PostList::Cards)
        );
        let reason = |name: &str| {
            refused
                .iter()
                .find(|(t, _)| t.machine_name == name)
                .map(|(_, r)| r.clone())
                .unwrap_or_else(|| panic!("{name} refused: {refused:?}"))
        };
        assert!(
            reason("grandchild").contains("deeper than 3"),
            "{}",
            reason("grandchild")
        );
        assert!(reason("ping").contains("cycle"), "{}", reason("ping"));
        assert!(reason("pong").contains("cycle"), "{}", reason("pong"));
        assert_eq!(reason("orphan"), "its base missing is not installed");
        assert!(
            reason("escape").contains("not a theme machine name"),
            "{}",
            reason("escape")
        );
        assert!(
            reason("adds").contains("adds the option sidebar"),
            "{}",
            reason("adds")
        );
        assert_eq!(reason("under_orphan"), "its base orphan is refused");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A base chain far longer than allowed is refused by walking at most
    /// a few names of it per theme: resolving never recurses down it, so
    /// it cannot exhaust the stack, and every theme gets its reason.
    #[test]
    fn a_very_long_base_chain_is_refused_without_recursing_down_it() {
        const LENGTH: usize = 200_000;
        let found: Vec<(ThemeInfo, Manifest)> = (0..LENGTH)
            .map(|i| {
                let info = ThemeInfo {
                    machine_name: format!("t{i}"),
                    base: if i + 1 == LENGTH {
                        STOCK.to_string()
                    } else {
                        format!("t{}", i + 1)
                    },
                    dir: None,
                    ..ThemeInfo::default()
                };
                let manifest: Manifest = toml::from_str("name = \"T\"\n").unwrap();
                (info, manifest)
            })
            .collect();
        let (themes, refused) = resolve_bases(found);
        let loaded: Vec<&str> = themes.iter().map(|t| t.machine_name.as_str()).collect();
        let last = format!("t{}", LENGTH - 1);
        let second = format!("t{}", LENGTH - 2);
        assert_eq!(loaded, vec![second.as_str(), last.as_str()]);
        assert_eq!(refused.len(), LENGTH - 2);
        let (first, reason) = &refused[0];
        assert_eq!(first.machine_name, "t0");
        assert!(reason.contains("deeper than 3"), "{reason}");
    }

    #[test]
    fn machine_names_and_relative_paths() {
        assert!(is_machine_name("lake_2-dark"));
        assert!(!is_machine_name("stock"), "reserved");
        assert!(!is_machine_name("Lake"));
        assert!(is_safe_relative("css/theme.css"));
        assert!(!is_safe_relative("../x"));
        assert!(!is_safe_relative("/etc/passwd"));
        assert!(!is_safe_relative("a/../../b"));
    }

    /// Every theme under `themes/` loads (Rivista with its palettes, its lead
    /// signature and its faces): discovery refuses a palette that
    /// breaks a part (d) rule, so none refused means every palette passes.
    /// Each font it offers fits its budget as the body face, and each
    /// screenshot it names is there.
    #[test]
    fn the_shipped_themes_load_whole() {
        use crate::theme::settings::{FontId, Signature, font_kb};
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../themes");
        let (themes, refused) = discover_with_refusals(&[root]);
        assert!(refused.is_empty(), "{refused:?}");
        let foglio = themes
            .iter()
            .find(|t| t.machine_name == "foglio")
            .expect("themes/foglio");
        let palettes: Vec<&str> = foglio
            .schema
            .palettes
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(palettes, ["bianco", "seppia", "inchiostro"]);
        assert_eq!(foglio.schema.titles_per_page, Some(30));
        let d = &foglio.schema.defaults;
        assert_eq!(
            font_kb(d.font_heading, d.font_body, None),
            0,
            "Foglio loads no web font by default"
        );

        let rivista = themes
            .iter()
            .find(|t| t.machine_name == "rivista")
            .expect("themes/rivista");
        let palettes: Vec<&str> = rivista
            .schema
            .palettes
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(palettes, ["edicola", "notturno", "primavera"]);
        assert_eq!(rivista.schema.signature, Some(Signature::Lead));
        let d = &rivista.schema.defaults;
        assert_eq!(
            (d.font_heading, d.font_body),
            (FontId::Newsreader, FontId::PublicSans)
        );
        assert!(font_kb(d.font_heading, d.font_body, None) <= rivista.schema.font_budget_kb);

        let cronaca = themes
            .iter()
            .find(|t| t.machine_name == "cronaca")
            .expect("themes/cronaca");
        let schema = &cronaca.schema;
        let palettes: Vec<&str> = schema.palettes.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(palettes, ["terminale", "carta", "fosforo"]);
        assert_eq!(
            schema.signature.map(Signature::as_str),
            Some("most_discussed")
        );
        assert_eq!(schema.font_code, Some(FontId::JetbrainsMono));
        let d = &schema.defaults;
        assert_eq!(
            (d.font_heading, d.font_body),
            (FontId::PublicSans, FontId::PublicSans)
        );
        assert!(font_kb(d.font_heading, d.font_body, schema.font_code) <= schema.font_budget_kb);
        let css = crate::theme::compile::compile(d, None, schema.font_code);
        assert!(css.contains(&format!("--font-code: {};", FontId::JetbrainsMono.stack())));

        for theme in &themes[1..] {
            let schema = &theme.schema;
            for &font in &schema.options.fonts {
                let kb = font_kb(FontId::SystemSans, font, schema.font_code);
                assert!(
                    kb <= schema.font_budget_kb,
                    "{}: {} as the body face loads {kb} KB, over {}",
                    theme.machine_name,
                    font.as_str(),
                    schema.font_budget_kb
                );
            }
            for shot in [theme.screenshot_path(), theme.screenshot_dark_path()] {
                let shot =
                    shot.unwrap_or_else(|| panic!("{} names both screenshots", theme.machine_name));
                assert!(shot.is_file(), "{}", shot.display());
            }
        }
    }
}
