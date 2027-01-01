//! What a plugin adds to the display layer as data: spreads, looks, lens
//! presets and lens layouts (`docs/design/display.md`, section 8).
//!
//! An enabled plugin may ship, by directory convention, read once at
//! startup ([`load`]):
//!
//! - `spreads/<name>.spread.toml`, templates under `templates/spreads/`,
//!   stylesheets and at most one ES module under `static/`;
//! - `looks/<name>.look.toml`, templates under `templates/looks/`;
//! - `lenses/<item_type>.<lens>.toml`, the default configuration of a lens
//!   for an item type the plugin declares, used until a site builder saves
//!   one ([`preset`]);
//! - `lens_layouts/<name>.toml`, a lens layout with its regions, drawn
//!   through `templates/lens/layouts/<name>.html` ([`layout`]).
//!
//! A plugin display template is named for a definition the same plugin
//! declares, and no plugin ships a lens template ([`template_name_problem`]):
//! no plugin template draws in place of the kernel's or another plugin's.
//!
//! Spreads and looks go into the same registries the kernel's own do
//! ([`super::spread::install`], [`super::looks::install`]), read by the
//! same reader with `deny_unknown_fields` and the shared settings schema.
//! Every refusal disables only the definition it names, with a logged error
//! naming the file; the site and every other definition keep working, and
//! whatever names a disabled definition draws with the kernel's default.
//! A plugin may not redefine a kernel name; two plugins declaring one name
//! both lose it.
//!
//! A plugin's display templates are read under the plugin rules of the
//! template lint ([`super::lint::check_plugin`]): by the theme engine for
//! every file under a plugin's `templates/spreads/`, `templates/looks/` and
//! `templates/lens/layouts/` ([`plugin_template_root`]), and here for each
//! definition's template and what it includes, so a definition whose
//! template is refused is disabled with it. Nothing here runs at render
//! time, and nothing calls a plugin: the definitions are data.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::Deserialize;
use trovato_sdk::types::FieldDefinition;

use super::lens::{KERNEL_LAYOUTS, LensConfig};
use super::looks::{self, Look, LookSource};
use super::spread::{self, Spread, SpreadSource};
use crate::settings_schema::FieldKind;

/// The directory a plugin declares looks in.
pub const PLUGIN_LOOKS_DIR: &str = "looks";
/// The directory a plugin declares lens presets in.
pub const PLUGIN_LENSES_DIR: &str = "lenses";
/// The directory a plugin declares lens layouts in.
pub const PLUGIN_LAYOUTS_DIR: &str = "lens_layouts";
/// Where a plugin lens layout's template is, under the plugin's
/// `templates/`.
pub const LAYOUT_TEMPLATES: &str = "lens/layouts/";

/// The most regions one plugin layout declares.
const MAX_REGIONS: usize = 8;

/// How deep one template's includes are followed when it is checked.
const MAX_INCLUDE_DEPTH: usize = 8;

/// One enabled plugin's directory.
#[derive(Debug, Clone)]
pub struct PluginDir {
    /// The plugin's machine name.
    pub name: String,
    /// Its directory.
    pub dir: PathBuf,
}

/// A lens layout a plugin declares.
#[derive(Debug)]
pub struct PluginLayout {
    name: String,
    label: String,
    regions: &'static [&'static str],
    stylesheets: Vec<String>,
    template: String,
    plugin: String,
    source: String,
}

impl PluginLayout {
    /// Its name, as a lens configuration names it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its label, for the admin.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Its regions, in drawing order.
    pub fn regions(&self) -> &'static [&'static str] {
        self.regions
    }

    /// The addresses of its stylesheets, under its plugin's
    /// `/static/plugins/<name>/`.
    pub fn stylesheet_urls(&self) -> &[String] {
        &self.stylesheets
    }

    /// Its template, `lens/layouts/<name>.html`.
    pub fn template(&self) -> &str {
        &self.template
    }

    /// The plugin that declares it.
    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    /// The file it was declared in.
    pub fn source(&self) -> &str {
        &self.source
    }
}

/// A lens preset: the default configuration of one lens for one of the
/// declaring plugin's item types.
#[derive(Debug)]
struct Preset {
    config: LensConfig,
}

/// What the plugins declared beyond spreads and looks, and every refusal.
#[derive(Debug)]
struct Registry {
    layouts: &'static HashMap<String, PluginLayout>,
    presets: HashMap<(String, String), Preset>,
    refusals: Vec<String>,
    /// Each enabled plugin's `templates/` directory, with the plugin's name.
    template_roots: Vec<(PathBuf, String)>,
}

static NO_LAYOUTS: LazyLock<HashMap<String, PluginLayout>> = LazyLock::new(HashMap::new);

static EMPTY: LazyLock<Registry> = LazyLock::new(|| Registry {
    layouts: &NO_LAYOUTS,
    presets: HashMap::new(),
    refusals: Vec::new(),
    template_roots: Vec::new(),
});

static CURRENT: LazyLock<parking_lot::RwLock<&'static Registry>> =
    LazyLock::new(|| parking_lot::RwLock::new(&EMPTY));

fn current() -> &'static Registry {
    *CURRENT.read()
}

/// The plugin lens layout named `name`.
pub fn layout(name: &str) -> Option<&'static PluginLayout> {
    current().layouts.get(name)
}

/// Every plugin lens layout, by name.
pub fn layouts() -> Vec<&'static PluginLayout> {
    let mut all: Vec<&'static PluginLayout> = current().layouts.values().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// The preset configuration of `lens` for `item_type`, when the plugin that
/// declares the type ships one.
pub fn preset(item_type: &str, lens: &str) -> Option<&'static LensConfig> {
    current()
        .presets
        .get(&(item_type.to_string(), lens.to_string()))
        .map(|p| &p.config)
}

/// Every refusal of the last [`load`], as it was logged.
pub fn refusals() -> &'static [String] {
    &current().refusals
}

/// The enabled plugin whose `templates/` directory holds `path`, with that
/// directory: a template the theme engine reads under the plugin rules of
/// the lint.
pub fn plugin_template_root(path: &Path) -> Option<(&'static Path, &'static str)> {
    current()
        .template_roots
        .iter()
        .find(|(root, _)| path.starts_with(root))
        .map(|(root, name)| (root.as_path(), name.as_str()))
}

/// Whether `name` is one of the display templates under `root`, a plugin's
/// `templates/`: what that plugin's templates may include.
pub fn own_template(root: &Path, name: &str) -> bool {
    super::lint::applies_to(name)
        && name.ends_with(".html")
        && !name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        && root.join(name).is_file()
}

/// What a plugin display template draws, by the directory it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drawn {
    Spread,
    Look,
    Layout,
}

/// The definition a display template's name belongs to: `spreads/<name>`,
/// `spreads/<name>--<gather>`, `spreads/<name>/<part>` and the same under
/// `looks/` and `lens/layouts/`. `Err` for a name under `lens/` outside
/// `lens/layouts/`: a plugin presets lenses as data and ships no lens
/// template, so no plugin markup reaches an item page undrawn by the plan.
fn template_owner(name: &str) -> Result<Option<(Drawn, &str)>, String> {
    let (drawn, rest) = if let Some(rest) = name.strip_prefix("spreads/") {
        (Drawn::Spread, rest)
    } else if let Some(rest) = name.strip_prefix("looks/") {
        (Drawn::Look, rest)
    } else if let Some(rest) = name.strip_prefix(LAYOUT_TEMPLATES) {
        (Drawn::Layout, rest)
    } else if name.starts_with("lens/") {
        return Err(format!(
            "templates/{name}: a plugin ships no lens template (a lens preset is data, and a layout's template is under {LAYOUT_TEMPLATES})"
        ));
    } else {
        return Ok(None);
    };
    let stem = rest.split(['/', '.']).next().unwrap_or_default();
    let stem = stem.split("--").next().unwrap_or_default();
    Ok(Some((drawn, stem)))
}

/// Why the plugin `plugin` may not ship the display template `name`, or
/// `None` when it may: its name must belong to a spread, look or layout the
/// same plugin declares and the kernel loaded, so no plugin's template draws
/// in place of the kernel's or another plugin's (a `spreads/grid--front.html`
/// would otherwise draw a kernel grid). Read by the theme engine as it loads
/// each plugin display template, after [`load`].
pub fn template_name_problem(plugin: &str, name: &str) -> Option<String> {
    let owns = |drawn: Drawn, stem: &str| match drawn {
        Drawn::Spread => spread::find(stem).and_then(Spread::plugin) == Some(plugin),
        Drawn::Look => looks::find(stem).and_then(Look::plugin) == Some(plugin),
        Drawn::Layout => layout(stem).is_some_and(|l| l.plugin == plugin),
    };
    template_name_check(name, &owns)
}

/// [`template_name_problem`] with the registries as `owns`.
fn template_name_check(name: &str, owns: &dyn Fn(Drawn, &str) -> bool) -> Option<String> {
    match template_owner(name) {
        Err(problem) => Some(problem),
        Ok(None) => None,
        Ok(Some((drawn, stem))) if owns(drawn, stem) => None,
        Ok(Some((drawn, stem))) => Some(format!(
            "templates/{name}: '{stem}' is no {} this plugin declares: a plugin's display template is named for one of its own definitions",
            match drawn {
                Drawn::Spread => "spread",
                Drawn::Look => "look",
                Drawn::Layout => "lens layout",
            }
        )),
    }
}

/// Refuse a definition whose template is not named for it.
fn check_template_name(name: &str, template: &str) -> Result<(), String> {
    match template_owner(template) {
        Ok(Some((_, stem))) if stem == name => Ok(()),
        _ => Err(format!(
            "its template {template} is not named for it: a plugin's template is <dir>/{name}.html, <dir>/{name}--<suffix>.html or under <dir>/{name}/"
        )),
    }
}

/// Warnings already given by [`warn_once`].
static WARNED: LazyLock<parking_lot::Mutex<HashSet<String>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashSet::new()));

/// The most distinct warnings [`warn_once`] remembers.
const MAX_WARNED: usize = 10_000;

/// Log `message` once per server for `key`: a gather or lens that names a
/// disabled or missing spread, look or layout is drawn with the kernel's
/// default on every request, and says so once.
pub fn warn_once(key: &str, message: &str) {
    let mut warned = WARNED.lock();
    if warned.len() >= MAX_WARNED || !warned.insert(key.to_string()) {
        return;
    }
    tracing::warn!(key = %key, "{message}");
}

/// The `(file name, contents)` of every `*<suffix>` file in `dir`, by name.
/// A directory that is not there holds none; a file that cannot be read is
/// a refusal.
fn read_dir(
    dir: &Path,
    suffix: &str,
    refusals: &mut Vec<String>,
    origin: &str,
) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.ends_with(suffix) {
            continue;
        }
        match std::fs::read_to_string(entry.path()) {
            Ok(text) => files.push((name, text)),
            Err(e) => refusals.push(format!("{origin}: {name}: cannot be read: {e}; disabled")),
        }
    }
    files.sort();
    files
}

/// The kinds a plugin setting may have before 1.0: those that choose a
/// value from a closed set or a number (a token, a declared class through a
/// `select`, a flag), never free text that could reach a class list or an
/// attribute as written.
fn plugin_kind_allowed(kind: &FieldKind) -> Result<(), &'static str> {
    match kind {
        FieldKind::Boolean
        | FieldKind::Number { .. }
        | FieldKind::Integer { .. }
        | FieldKind::Duration { .. }
        | FieldKind::Select { .. }
        | FieldKind::HeadingLevel
        | FieldKind::Spacing
        | FieldKind::AspectRatio
        | FieldKind::Color
        | FieldKind::Field { .. }
        | FieldKind::Lens
        | FieldKind::Look
        | FieldKind::ImageSet => Ok(()),
        FieldKind::Responsive { of } => plugin_kind_allowed(of),
        FieldKind::Text { .. } => Err("text"),
        FieldKind::RichText { .. } => Err("rich_text"),
        FieldKind::Url => Err("url"),
        FieldKind::Image { .. } => Err("image"),
        FieldKind::Link { .. } => Err("link"),
        FieldKind::List { .. } => Err("list"),
        FieldKind::Reference { .. } => Err("reference"),
        FieldKind::Email => Err("email"),
        FieldKind::Secret { .. } => Err("secret"),
    }
}

/// Refuse a plugin schema with a setting of a kind that holds free text.
fn check_settings(schema: &crate::settings_schema::SettingsSchema) -> Result<(), String> {
    for setting in schema.settings() {
        if let Err(kind) = plugin_kind_allowed(&setting.kind) {
            return Err(format!(
                "setting '{}' is of kind '{kind}': a plugin's settings choose tokens, numbers, flags and declared options (boolean, integer, number, duration, select, heading_level, spacing, aspect_ratio, color, field, lens, look, image_set), never free text",
                setting.name
            ));
        }
    }
    Ok(())
}

/// Every lint problem of the template `name` under `root` and of every
/// template it pulls in, each prefixed with the file it is in.
fn lint_tree(
    root: &Path,
    name: &str,
    seen: &mut HashSet<String>,
    open: &mut Vec<String>,
    depth: usize,
) -> Vec<String> {
    // A template that pulls itself in again, through any chain of
    // `extends`, `import` and `include`: Tera refuses the first two, and an
    // include cycle recurses without end when drawn.
    if let Some(at) = open.iter().position(|n| n == name) {
        let mut chain: Vec<&str> = open[at..].iter().map(String::as_str).collect();
        chain.push(name);
        return vec![format!(
            "templates/{name} pulls itself in again ({})",
            chain.join(" pulls in ")
        )];
    }
    if !seen.insert(name.to_string()) {
        return Vec::new();
    }
    if depth > MAX_INCLUDE_DEPTH {
        return vec![format!(
            "templates/{name}: includes nest more than {MAX_INCLUDE_DEPTH} deep"
        )];
    }
    let path = root.join(name);
    let Ok(source) = std::fs::read_to_string(&path) else {
        return vec![format!("templates/{name} is missing")];
    };
    if let Err(e) = tera::Template::new(name, None, &source) {
        return vec![format!(
            "templates/{name} does not parse: {}",
            crate::theme::tera_error_text(&e)
        )];
    }
    let own = |n: &str| own_template(root, n);
    let mut problems: Vec<String> = super::lint::check_plugin(&source, &own)
        .into_iter()
        .map(|p| format!("templates/{name}: {p}"))
        .collect();
    open.push(name.to_string());
    for pulled in super::lint::pulled_in(&source) {
        if own(&pulled) {
            problems.extend(lint_tree(root, &pulled, seen, open, depth + 1));
        }
    }
    open.pop();
    problems
}

/// The checks every plugin template of a definition passes: it is in the
/// plugin's own `templates/`, and it and what it includes pass the plugin
/// lint. Another plugin's file of the same name never draws in its place:
/// the theme engine refuses a display template named for a definition its
/// plugin does not declare ([`template_name_problem`]), and two plugins
/// declaring one name both lose it.
fn check_template(plugin: &PluginDir, template: &str) -> Result<(), String> {
    let root = plugin.dir.join("templates");
    if !root.join(template).is_file() {
        return Err(format!("its template templates/{template} is missing"));
    }
    let problems = lint_tree(&root, template, &mut HashSet::new(), &mut Vec::new(), 0);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "refused by the template lint: {}",
            problems.join("; ")
        ))
    }
}

/// An `import` (static, side effect only, or dynamic, with or without
/// spaces: `import"x"` is a static import) or an `export ... from`: a
/// spread ships one same origin ES module, which imports nothing, so no
/// file it pulls in loads from another origin unchecked. `import.meta`
/// imports nothing and passes.
static MODULE_IMPORT: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r#"\bimport\b\s*(?:\(|["'`{*]|[A-Za-z_$])|\bfrom\s*["'`]"#).ok()
});

/// A plugin spread's own checks, beyond its declaration: its template, its
/// settings, and its stylesheets and module as files under the plugin's
/// `static/`, the module importing nothing.
fn check_spread(spread: &Spread, plugins: &[PluginDir]) -> Result<(), String> {
    let Some(plugin) = plugins
        .iter()
        .find(|p| Some(p.name.as_str()) == spread.plugin())
    else {
        return Err("its plugin is not enabled".to_string());
    };
    check_settings(spread.schema())?;
    check_template_name(spread.name(), spread.template())?;
    check_template(plugin, spread.template())?;
    check_stylesheets(plugin, spread.stylesheets())?;
    let static_dir = plugin.dir.join("static");
    if let Some(module) = spread.module() {
        let source = std::fs::read_to_string(static_dir.join(module))
            .map_err(|_| format!("its module static/{module} is missing"))?;
        let Some(imports) = MODULE_IMPORT.as_ref() else {
            return Err("the module check could not be built".to_string());
        };
        if let Some(found) = imports.find(&source) {
            return Err(format!(
                "its module static/{module} imports another module (`{}`): a spread's module is one same origin ES module, which imports nothing",
                found.as_str().trim()
            ));
        }
    }
    Ok(())
}

/// A plugin look's own checks: its template and its settings.
fn check_look(look: &Look, plugins: &[PluginDir]) -> Result<(), String> {
    let Some(plugin) = plugins
        .iter()
        .find(|p| Some(p.name.as_str()) == look.plugin())
    else {
        return Err("its plugin is not enabled".to_string());
    };
    check_settings(look.schema())?;
    check_template_name(look.name(), look.template())?;
    check_template(plugin, look.template())?;
    check_stylesheets(plugin, look.stylesheets())
}

/// Each stylesheet is a file under the plugin's `static/`.
fn check_stylesheets(plugin: &PluginDir, sheets: &[String]) -> Result<(), String> {
    match sheets
        .iter()
        .find(|s| !plugin.dir.join("static").join(s).is_file())
    {
        Some(missing) => Err(format!("its stylesheet static/{missing} is missing")),
        None => Ok(()),
    }
}

/// A lens layout declaration as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLayout {
    label: String,
    regions: Vec<String>,
    #[serde(default)]
    stylesheets: Vec<String>,
}

/// Read one plugin's layout declaration.
fn parse_layout(plugin: &PluginDir, file: &str, text: &str) -> Result<PluginLayout, String> {
    let name = file
        .strip_suffix(".toml")
        .ok_or_else(|| "a lens layout file is named <name>.toml".to_string())?;
    if !crate::settings_schema::kind::is_machine_name(name) {
        return Err(format!("'{name}' is not a machine name"));
    }
    let raw: RawLayout = toml::from_str(text).map_err(|e| e.to_string())?;
    if raw.regions.is_empty() || raw.regions.len() > MAX_REGIONS {
        return Err(format!("a layout declares 1 to {MAX_REGIONS} regions"));
    }
    let mut seen = HashSet::new();
    for region in &raw.regions {
        if !crate::settings_schema::kind::is_machine_name(region) {
            return Err(format!("region '{region}' is not a machine name"));
        }
        if !seen.insert(region.as_str()) {
            return Err(format!("region '{region}' is declared twice"));
        }
    }
    if let Some(bad) = raw
        .stylesheets
        .iter()
        .find(|s| !super::spread::is_asset_path(s, ".css"))
    {
        return Err(format!("stylesheet '{bad}' is not a relative .css path"));
    }
    check_stylesheets(plugin, &raw.stylesheets)?;
    let template = format!("{LAYOUT_TEMPLATES}{name}.html");
    check_template(plugin, &template)?;
    // Region names live as long as the server: the registry is built once
    // per start.
    let regions: Vec<&'static str> = raw
        .regions
        .into_iter()
        .map(|r| &*Box::leak(r.into_boxed_str()))
        .collect();
    Ok(PluginLayout {
        name: name.to_string(),
        label: raw.label,
        regions: Box::leak(regions.into_boxed_slice()),
        stylesheets: raw
            .stylesheets
            .iter()
            .map(|s| format!("/static/plugins/{}/{s}", plugin.name))
            .collect(),
        template,
        plugin: plugin.name.clone(),
        source: format!("plugin {}: {PLUGIN_LAYOUTS_DIR}/{file}", plugin.name),
    })
}

/// What [`load`] needs to know about item types: which plugin declares each
/// (`item_type.plugin`) and its fields.
pub struct ItemTypes<'a> {
    /// The declaring plugin of each item type, by type.
    pub owners: &'a HashMap<String, String>,
    /// The fields of an item type.
    pub fields: &'a dyn Fn(&str) -> Option<Vec<FieldDefinition>>,
}

/// Read and check every enabled plugin's display definitions, put them in
/// the registries renders read, and log each refusal; the refusals are
/// returned as well. Called once per server start, from `AppState::new`,
/// before the theme engine loads templates.
pub fn load(plugins: &[PluginDir], types: &ItemTypes<'_>) -> Vec<String> {
    install(plugins, Some(types))
}

/// [`load`] for a command, which draws nothing: what a stored setting may name,
/// without the presets.
pub fn load_for_command(plugins: &[PluginDir]) -> Vec<String> {
    install(plugins, None)
}

fn install(plugins: &[PluginDir], types: Option<&ItemTypes<'_>>) -> Vec<String> {
    let mut refusals = Vec::new();
    let origin = |p: &PluginDir| format!("plugin {}", p.name);

    // Spreads and looks: the kernel's registries, the kernel's reader.
    let spread_sources: Vec<SpreadSource> = plugins
        .iter()
        .map(|p| SpreadSource {
            origin: origin(p),
            plugin: Some(p.name.clone()),
            files: read_dir(
                &p.dir.join(spread::PLUGIN_SPREADS_DIR),
                ".spread.toml",
                &mut refusals,
                &origin(p),
            ),
        })
        .filter(|s| !s.files.is_empty())
        .collect();
    refusals.extend(spread::install(&spread_sources, &|s| {
        check_spread(s, plugins)
    }));
    let look_sources: Vec<LookSource> = plugins
        .iter()
        .map(|p| LookSource {
            origin: origin(p),
            plugin: Some(p.name.clone()),
            files: read_dir(
                &p.dir.join(PLUGIN_LOOKS_DIR),
                ".look.toml",
                &mut refusals,
                &origin(p),
            ),
        })
        .filter(|s| !s.files.is_empty())
        .collect();
    refusals.extend(looks::install(&look_sources, &|l| check_look(l, plugins)));

    // Lens layouts: a kernel name is refused; two plugins declaring one
    // name both lose it.
    let mut layouts: BTreeMap<String, Vec<PluginLayout>> = BTreeMap::new();
    for plugin in plugins {
        let dir = plugin.dir.join(PLUGIN_LAYOUTS_DIR);
        for (file, text) in read_dir(&dir, ".toml", &mut refusals, &origin(plugin)) {
            let name = file.strip_suffix(".toml").unwrap_or(&file).to_string();
            if KERNEL_LAYOUTS.contains(&name.as_str()) {
                refusals.push(format!(
                    "{}: {PLUGIN_LAYOUTS_DIR}/{file}: '{name}' is a kernel lens layout (kernel: lens::Layout), which a plugin may not redefine; disabled",
                    origin(plugin)
                ));
                continue;
            }
            match parse_layout(plugin, &file, &text) {
                Ok(layout) => layouts.entry(layout.name.clone()).or_default().push(layout),
                Err(e) => refusals.push(format!(
                    "{}: {PLUGIN_LAYOUTS_DIR}/{file}: {e}; disabled",
                    origin(plugin)
                )),
            }
        }
    }
    let mut kept_layouts = HashMap::new();
    for (name, mut found) in layouts {
        if found.len() == 1 {
            if let Some(layout) = found.pop() {
                kept_layouts.insert(name, layout);
            }
        } else {
            let all: Vec<&str> = found.iter().map(|l| l.source.as_str()).collect();
            refusals.push(format!(
                "lens layout '{name}' is declared more than once ({}); every declaration is disabled",
                all.join(", ")
            ));
        }
    }
    // The layouts are in place before the presets are checked, which may
    // name one. Both registries below live as long as the server, as the
    // spread and look registries do: one of each per start.
    let layouts: &'static HashMap<String, PluginLayout> = Box::leak(Box::new(kept_layouts));
    let template_roots: Vec<(PathBuf, String)> = plugins
        .iter()
        .map(|p| (p.dir.join("templates"), p.name.clone()))
        .collect();
    let registry: &'static Registry = Box::leak(Box::new(Registry {
        layouts,
        presets: HashMap::new(),
        refusals: Vec::new(),
        template_roots: template_roots.clone(),
    }));
    *CURRENT.write() = registry;

    // Lens presets: only for the plugin's own item types, checked strictly
    // against the type's fields.
    let mut presets = HashMap::new();
    for (plugin, types) in types
        .into_iter()
        .flat_map(|types| plugins.iter().map(move |plugin| (plugin, types)))
    {
        let dir = plugin.dir.join(PLUGIN_LENSES_DIR);
        for (file, text) in read_dir(&dir, ".toml", &mut refusals, &origin(plugin)) {
            match parse_preset(plugin, types, &file, &text) {
                Ok((key, preset)) => {
                    presets.insert(key, preset);
                }
                Err(e) => refusals.push(format!(
                    "{}: {PLUGIN_LENSES_DIR}/{file}: {e}; disabled",
                    origin(plugin)
                )),
            }
        }
    }

    for refusal in &refusals {
        tracing::error!(refusal = %refusal, "plugin display definition refused");
    }
    let registry: &'static Registry = Box::leak(Box::new(Registry {
        layouts,
        presets,
        refusals: refusals.clone(),
        template_roots,
    }));
    *CURRENT.write() = registry;
    refusals
}

/// Read one plugin's lens preset, `<item_type>.<lens>.toml`.
fn parse_preset(
    plugin: &PluginDir,
    types: &ItemTypes<'_>,
    file: &str,
    text: &str,
) -> Result<((String, String), Preset), String> {
    let stem = file
        .strip_suffix(".toml")
        .ok_or_else(|| "a lens preset file is named <item_type>.<lens>.toml".to_string())?;
    let (item_type, lens) = stem
        .split_once('.')
        .ok_or_else(|| "a lens preset file is named <item_type>.<lens>.toml".to_string())?;
    match types.owners.get(item_type) {
        Some(owner) if *owner == plugin.name => {}
        Some(owner) => {
            return Err(format!(
                "item type '{item_type}' is declared by {owner}, not by this plugin: a plugin presets lenses only for its own item types"
            ));
        }
        None => {
            return Err(format!("item type '{item_type}' does not exist"));
        }
    }
    let config: LensConfig = toml::from_str(text).map_err(|e| e.to_string())?;
    let fields = (types.fields)(item_type).unwrap_or_default();
    let errors = super::lens::validate(lens, &config, &fields);
    if !errors.is_empty() {
        let errors: Vec<String> = errors
            .iter()
            .map(|e| {
                if e.path.is_empty() {
                    e.message.clone()
                } else {
                    format!("{}: {}", e.path, e.message)
                }
            })
            .collect();
        return Err(errors.join("; "));
    }
    Ok(((item_type.to_string(), lens.to_string()), Preset { config }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_free_text_setting_is_refused_for_a_plugin() {
        assert!(plugin_kind_allowed(&FieldKind::Boolean).is_ok());
        assert!(plugin_kind_allowed(&FieldKind::Spacing).is_ok());
        assert_eq!(
            plugin_kind_allowed(&FieldKind::Url),
            Err("url"),
            "a url setting could reach an attribute as written"
        );
        assert!(
            plugin_kind_allowed(&FieldKind::Responsive {
                of: Box::new(FieldKind::Url)
            })
            .is_err()
        );
    }

    #[test]
    fn a_plugin_display_template_is_named_for_its_own_definition() {
        let owns = |drawn: Drawn, stem: &str| {
            matches!(
                (drawn, stem),
                (Drawn::Spread, "ribbon") | (Drawn::Look, "initials") | (Drawn::Layout, "badge")
            )
        };
        for ok in [
            "spreads/ribbon.html",
            "spreads/ribbon--people.html",
            "spreads/ribbon/item.html",
            "looks/initials.html",
            "lens/layouts/badge.html",
            "pb/promo-cards.html",
        ] {
            assert_eq!(template_name_check(ok, &owns), None, "{ok}");
        }
        for (bad, wanted) in [
            ("spreads/grid--front.html", "'grid' is no spread"),
            ("spreads/strip.html", "'strip' is no spread"),
            ("looks/title.html", "'title' is no look"),
            ("lens/layouts/stack.html", "'stack' is no lens layout"),
            ("lens/full--article.html", "ships no lens template"),
            ("lens/card.html", "ships no lens template"),
        ] {
            let problem = template_name_check(bad, &owns).unwrap_or_default();
            assert!(problem.contains(wanted), "{bad}: {problem}");
        }
        assert!(check_template_name("ribbon", "spreads/ribbon.html").is_ok());
        assert!(check_template_name("ribbon", "spreads/tiles.html").is_err());
    }

    #[test]
    fn any_import_is_found() {
        let re = MODULE_IMPORT.as_ref().unwrap();
        for bad in [
            "import x from \"https://cdn.example/x.js\";",
            "import 'https://cdn.example/x.js';",
            "import\"https://cdn.jsdelivr.net/example.js\";",
            "import{a}from\"https://cdn.jsdelivr.net/a.js\";",
            "import * as m from './m.js';",
            "const m = await import(\"//cdn.example/x.js\");",
            "const m = await import (name);",
            "export { a } from 'http://x.example/a.js';",
            "export*from\"./dep.js\";",
            "import x from \"data:text/javascript,alert(1)\";",
            "import { x } from \"./x.js\";",
        ] {
            assert!(re.is_match(bad), "{bad}");
        }
        for ok in [
            "const here = import.meta.url;",
            "// it imports nothing, and loads nothing from anywhere else",
            "const parts = Array.from(list);",
            "// see https://example.com for the pattern",
        ] {
            assert!(!re.is_match(ok), "{ok}");
        }
    }
}
