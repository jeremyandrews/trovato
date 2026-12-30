//! Spreads: how a gather's results are laid out (`docs/design/display.md`,
//! section 4).
//!
//! A spread is declared in `<name>.spread.toml`: a label and description,
//! the rows it accepts (`items`, `records` or `both`), how its rows are
//! drawn (`lens`, `fields` or `both`), its settings schema in the shared
//! kinds ([`crate::settings_schema`]), its template under `spreads/`, its
//! stylesheets, at most one same origin ES module, the classes it may add,
//! and `cell_width`, one cell's part of the content region, in the closed
//! grammar of [`super::cell_width`] (for image `sizes`).
//!
//! The kernel's declarations are compiled in from `crates/kernel/spreads/`,
//! the way the standard page builder components are, and read with
//! `deny_unknown_fields`. [`load`] takes any number of sources: the kernel's
//! and each enabled plugin's `spreads/` directory ([`PLUGIN_SPREADS_DIR`]),
//! read at startup by [`super::plugin_defs`] and installed with
//! [`install`]. A kernel declaration that does not parse, or a kernel name
//! declared twice by the kernel, stops the server at start
//! ([`check_kernel`]); a plugin declaration that does not load is disabled
//! with a logged error naming the file, and the site keeps working.
//!
//! A gather's display names its spread (`display.spread`); a display
//! without one is read from its `format` ([`effective`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::gather::types::{
    DisplayFormat, GatherQuery, QueryDisplay, RowChoice, RowField, SpreadChoice,
};
use crate::settings_schema::constraint::Constraint;
use crate::settings_schema::kind::RawField;
use crate::settings_schema::{RawSettingsSchema, SettingsSchema, ValidationContext};
use crate::theme::tokens::ThemeTokens;

use super::cell_width::CellWidth;

/// The `list` spread.
pub const LIST: &str = "list";
/// The `grid` spread.
pub const GRID: &str = "grid";
/// The `table` spread.
pub const TABLE: &str = "table";
/// The `carousel` spread.
pub const CAROUSEL: &str = "carousel";
/// The `gallery` spread.
pub const GALLERY: &str = "gallery";
/// The `accordion` spread.
pub const ACCORDION: &str = "accordion";
/// The `tabs` spread.
pub const TABS: &str = "tabs";
/// The `map` spread.
pub const MAP: &str = "map";
/// The spread a `custom` format is read as: the named template, drawn as
/// before spreads.
pub const LEGACY_TEMPLATE: &str = "legacy_template";

/// The directory a plugin declares spreads in, `<plugin>/spreads/`.
pub const PLUGIN_SPREADS_DIR: &str = "spreads";

/// Which rows a spread accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowsAccepted {
    /// Items only.
    Items,
    /// Records (and aggregate rows) only.
    Records,
    /// Either.
    Both,
}

/// How a spread's rows may be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowModes {
    /// Each row an item through a lens.
    Lens,
    /// Each row its values through looks.
    Fields,
    /// Either.
    Both,
}

impl RowModes {
    /// Whether rows through a lens are allowed.
    pub fn lens(self) -> bool {
        matches!(self, RowModes::Lens | RowModes::Both)
    }

    /// Whether rows of fields are allowed.
    pub fn fields(self) -> bool {
        matches!(self, RowModes::Fields | RowModes::Both)
    }
}

/// A spread declaration as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSpread {
    label: String,
    #[serde(default)]
    description: String,
    rows: RowsAccepted,
    row_mode: RowModes,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    stylesheets: Vec<String>,
    #[serde(default)]
    module: Option<String>,
    #[serde(default)]
    classes: Vec<String>,
    cell_width: Value,
    #[serde(default = "yes")]
    offered: bool,
    #[serde(default)]
    settings: Vec<RawField>,
    #[serde(default)]
    constraints: Vec<Constraint>,
}

fn yes() -> bool {
    true
}

/// One spread: its name, what it draws and its settings.
#[derive(Debug, Clone)]
pub struct Spread {
    name: String,
    label: String,
    description: String,
    rows: RowsAccepted,
    row_mode: RowModes,
    template: String,
    stylesheets: Vec<String>,
    module: Option<String>,
    classes: Vec<String>,
    cell_width: CellWidth,
    offered: bool,
    schema: SettingsSchema,
    source: String,
    plugin: Option<String>,
}

impl Spread {
    /// Its name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its label, for the admin.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// What it is, for the admin.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The rows it accepts.
    pub fn rows(&self) -> RowsAccepted {
        self.rows
    }

    /// How its rows may be drawn.
    pub fn row_mode(&self) -> RowModes {
        self.row_mode
    }

    /// Its template, `spreads/<name>.html` unless it names another.
    pub fn template(&self) -> &str {
        &self.template
    }

    /// The templates a gather drawn through it tries, in order: one for
    /// that gather alone (`spreads/<name>--<gather id>.html`), then its
    /// declared template.
    pub fn template_suggestions(&self, query_id: &str) -> [String; 2] {
        [
            format!("spreads/{}--{query_id}.html", self.name),
            self.template.clone(),
        ]
    }

    /// Its stylesheets, each a path under `/static/`.
    pub fn stylesheets(&self) -> &[String] {
        &self.stylesheets
    }

    /// Its ES module, a path under `/static/`, if it ships one.
    pub fn module(&self) -> Option<&str> {
        self.module.as_deref()
    }

    /// The classes its templates and settings may add.
    pub fn classes(&self) -> &[String] {
        &self.classes
    }

    /// One cell's width.
    pub fn cell_width(&self) -> &CellWidth {
        &self.cell_width
    }

    /// Whether the gather builder offers it.
    pub fn offered(&self) -> bool {
        self.offered
    }

    /// Its settings schema.
    pub fn schema(&self) -> &SettingsSchema {
        &self.schema
    }

    /// The file it was declared in, with its source.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The plugin that declares it; `None` for a kernel spread.
    pub fn plugin(&self) -> Option<&str> {
        self.plugin.as_deref()
    }

    /// The address of a static file of its declarer: `/static/<path>` for
    /// the kernel, `/static/plugins/<plugin>/<path>` for a plugin, the one
    /// place a plugin's files are served from.
    fn asset_url(&self, path: &str) -> String {
        match &self.plugin {
            Some(plugin) => format!("/static/plugins/{plugin}/{path}"),
            None => format!("/static/{path}"),
        }
    }

    /// The addresses of its stylesheets, same origin.
    pub fn stylesheet_urls(&self) -> Vec<String> {
        self.stylesheets.iter().map(|s| self.asset_url(s)).collect()
    }

    /// The address of its ES module, same origin, if it ships one.
    pub fn module_url(&self) -> Option<String> {
        self.module.as_deref().map(|m| self.asset_url(m))
    }
}

/// Where spread declarations come from: the kernel's compiled in set, or
/// a plugin's `spreads/` directory.
#[derive(Debug, Clone)]
pub struct SpreadSource {
    /// Who declares them (`kernel`, `plugin <name>`), for error messages.
    pub origin: String,
    /// The plugin that declares them; `None` for the kernel's.
    pub plugin: Option<String>,
    /// `(file name, contents)` of each `<name>.spread.toml`.
    pub files: Vec<(String, String)>,
}

/// The kernel's spread declarations, compiled in.
macro_rules! kernel_spreads {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../spreads/", $name, ".spread.toml")))),*]
    };
}

/// Every `crates/kernel/spreads/<name>.spread.toml`, by name, in the order
/// the gather builder offers them.
pub const KERNEL_SPREAD_FILES: &[(&str, &str)] = kernel_spreads![
    "list",
    "grid",
    "table",
    "carousel",
    "gallery",
    "accordion",
    "tabs",
    "map",
    "legacy_template"
];

/// The kernel's source.
pub fn kernel_source() -> SpreadSource {
    SpreadSource {
        origin: crate::plugin::names::KERNEL.to_string(),
        plugin: None,
        files: KERNEL_SPREAD_FILES
            .iter()
            .map(|(name, text)| (format!("{name}.spread.toml"), (*text).to_string()))
            .collect(),
    }
}

/// Whether `path` is a relative path of plain segments ending in `ext`.
pub(crate) fn is_asset_path(path: &str, ext: &str) -> bool {
    path.ends_with(ext)
        && !path.starts_with('/')
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}

/// Read one declaration.
fn parse(source: &SpreadSource, file: &str, text: &str) -> Result<Spread, String> {
    let origin = source.origin.as_str();
    let name = file
        .strip_suffix(".spread.toml")
        .ok_or_else(|| "a spread file is named <name>.spread.toml".to_string())?;
    if !crate::settings_schema::kind::is_machine_name(name) {
        return Err(format!("'{name}' is not a machine name"));
    }
    let raw: RawSpread = toml::from_str(text).map_err(|e| e.to_string())?;
    if let Some(bad) = raw.classes.iter().find(|c| {
        c.is_empty()
            || !c
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
    }) {
        return Err(format!("class '{bad}' is not a plain class name"));
    }
    if let Some(bad) = raw.stylesheets.iter().find(|s| !is_asset_path(s, ".css")) {
        return Err(format!("stylesheet '{bad}' is not a relative .css path"));
    }
    if let Some(bad) = raw.module.as_ref().filter(|m| !is_asset_path(m, ".js")) {
        return Err(format!("module '{bad}' is not a relative .js path"));
    }
    let schema = SettingsSchema::from_raw_with_classes(
        RawSettingsSchema {
            settings: raw.settings,
            constraints: raw.constraints,
        },
        &raw.classes,
    )
    .map_err(|e| e.to_string())?;
    let cell_width = CellWidth::parse(&raw.cell_width, &schema)?;
    let template = match raw.template {
        Some(t) if t.starts_with("spreads/") && t.ends_with(".html") => t,
        Some(t) => return Err(format!("template '{t}' is not under spreads/")),
        None => format!("spreads/{name}.html"),
    };
    Ok(Spread {
        name: name.to_string(),
        label: raw.label,
        description: raw.description,
        rows: raw.rows,
        row_mode: raw.row_mode,
        template,
        stylesheets: raw.stylesheets,
        module: raw.module,
        classes: raw.classes,
        cell_width,
        offered: raw.offered,
        schema,
        source: format!("{origin}: {file}"),
        plugin: source.plugin.clone(),
    })
}

/// Load every declaration of `sources`. A file that does not parse or
/// validate is left out; each refusal is returned, naming the file. A name
/// declared more than once keeps the kernel's declaration when the kernel
/// declares it (a plugin may not redefine a kernel spread) and otherwise
/// keeps none (two plugins declaring one name both lose it); each refusal
/// names every file that declared it.
pub fn load(sources: &[SpreadSource]) -> (Vec<Spread>, Vec<String>) {
    let mut errors = Vec::new();
    let mut by_name: BTreeMap<String, Vec<Spread>> = BTreeMap::new();
    let mut order = Vec::new();
    for source in sources {
        for (file, text) in &source.files {
            match parse(source, file, text) {
                Ok(spread) => {
                    if !by_name.contains_key(&spread.name) {
                        order.push(spread.name.clone());
                    }
                    by_name.entry(spread.name.clone()).or_default().push(spread);
                }
                Err(e) => errors.push(format!("{}: {file}: {e}; disabled", source.origin)),
            }
        }
    }
    let mut spreads = Vec::new();
    for name in order {
        let Some(mut found) = by_name.remove(&name) else {
            continue;
        };
        if found.len() == 1 {
            spreads.extend(found.pop());
            continue;
        }
        let all: Vec<&str> = found.iter().map(|s| s.source.as_str()).collect();
        let all = all.join(", ");
        let kernel: Vec<usize> = (0..found.len())
            .filter(|i| found[*i].plugin.is_none())
            .collect();
        if let [only] = kernel.as_slice() {
            errors.push(format!(
                "spread '{name}' is declared more than once ({all}); it is a kernel spread, so the kernel's declaration is kept and every plugin's is disabled"
            ));
            spreads.push(found.swap_remove(*only));
        } else {
            errors.push(format!(
                "spread '{name}' is declared more than once ({all}); every declaration is disabled"
            ));
        }
    }
    (spreads, errors)
}

/// The loaded spreads, with an index by name.
struct Registry {
    spreads: Vec<Spread>,
    by_name: HashMap<String, usize>,
}

impl Registry {
    fn new(spreads: Vec<Spread>) -> Self {
        let by_name = spreads
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name.clone(), i))
            .collect();
        Self { spreads, by_name }
    }
}

/// The kernel's own spreads and the refusals among them.
static KERNEL: LazyLock<(Registry, Vec<String>)> = LazyLock::new(|| {
    let (spreads, errors) = load(&[kernel_source()]);
    (Registry::new(spreads), errors)
});

/// The registry renders read: the kernel's until [`install`] puts the
/// kernel's and the enabled plugins' in its place at startup.
static CURRENT: LazyLock<parking_lot::RwLock<&'static Registry>> =
    LazyLock::new(|| parking_lot::RwLock::new(&KERNEL.0));

fn current() -> &'static Registry {
    *CURRENT.read()
}

/// Load the kernel's spreads and every source in `plugins` and make them
/// the registry every render reads; the refusals are returned for the
/// caller to log. Called once per server start (`AppState::new`). The
/// registry it replaces stays alive, since a render may still hold it, so
/// each start leaks one small registry: a start step, never a request step.
///
/// `check` is asked about each plugin spread that loaded (its template, its
/// lint, its files); one it refuses is disabled with its reason.
pub fn install(
    plugins: &[SpreadSource],
    check: &dyn Fn(&Spread) -> Result<(), String>,
) -> Vec<String> {
    let mut sources = vec![kernel_source()];
    sources.extend(plugins.iter().cloned());
    let (mut spreads, mut errors) = load(&sources);
    spreads.retain(|spread| {
        if spread.plugin.is_none() {
            return true;
        }
        match check(spread) {
            Ok(()) => true,
            Err(e) => {
                errors.push(format!("{}: {e}; disabled", spread.source));
                false
            }
        }
    });
    let registry: &'static Registry = Box::leak(Box::new(Registry::new(spreads)));
    *CURRENT.write() = registry;
    errors
}

/// Refuse to start when a kernel spread declaration was refused: a broken
/// or duplicated kernel spread is a build error, not a site's state.
///
/// # Errors
///
/// Every refusal, joined.
pub fn check_kernel() -> anyhow::Result<()> {
    if KERNEL.1.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("kernel spreads refused: {}", KERNEL.1.join("; "))
    }
}

/// Every spread, in the order the builder offers them: the kernel's, then
/// the plugins'.
pub fn all() -> &'static [Spread] {
    &current().spreads
}

/// The spread named `name`.
pub fn find(name: &str) -> Option<&'static Spread> {
    let registry = current();
    registry.by_name.get(name).map(|i| &registry.spreads[*i])
}

/// Whether `name` is a kernel spread.
pub fn is_kernel(name: &str) -> bool {
    KERNEL.0.by_name.contains_key(name)
}

/// The `list` spread, which a display naming a spread that does not exist
/// falls back to.
///
/// # Panics
///
/// Never on a built kernel: `list` is compiled in, and [`check_kernel`]
/// stops the server at start when it does not load.
#[allow(clippy::expect_used)] // A compiled in declaration, checked at start and by a unit test.
pub fn list() -> &'static Spread {
    find(LIST).expect("the kernel's list spread is compiled in")
}

/// How each row of a gather is drawn, after reading `format` and the
/// stored `row`.
#[derive(Debug, Clone, PartialEq)]
pub enum RowPlan {
    /// Through a lens, the first `first.0` rows through `first.1`.
    Lens {
        /// The lens.
        lens: String,
        /// The lead rows' count and lens.
        first: Option<(u32, String)>,
        /// The theme's `post_list` decides the lens, the list image and the
        /// grouping: a `list` format over items, as before spreads.
        theme_shape: bool,
    },
    /// Each row's values through looks, in order.
    Fields(Vec<RowField>),
}

/// A gather's display as the spread mechanism reads it: the spread, its
/// stored settings, and how its rows are drawn.
#[derive(Debug, Clone)]
pub struct Effective {
    /// The spread.
    pub spread: &'static Spread,
    /// Its stored settings, read leniently by the plan.
    pub settings: Value,
    /// How each row is drawn.
    pub row: RowPlan,
    /// For a `custom` format, the gather template it names.
    pub legacy_template: Option<String>,
}

/// The gather as its spread fetches it for rows drawn as `row`. A lens
/// draws each row from the whole item, so its rows are fetched without the
/// gather's field list, which may leave out the `id` a lens needs or the
/// fields it shows; filters, sorts, the page and item access are the
/// gather's own. Rows drawn through looks read the gather's fields, so the
/// gather is fetched as it is.
pub fn fetched<'a>(query: &'a GatherQuery, row: &RowPlan) -> std::borrow::Cow<'a, GatherQuery> {
    if matches!(row, RowPlan::Lens { .. }) && !query.definition.fields.is_empty() {
        let mut whole = query.clone();
        whole.definition.fields.clear();
        std::borrow::Cow::Owned(whole)
    } else {
        std::borrow::Cow::Borrowed(query)
    }
}

/// Whether a gather's rows are items a lens can draw: an `item` gather with
/// no summary clause.
pub fn rows_are_items(query: &GatherQuery) -> bool {
    query.definition.base_table == "item" && !query.definition.aggregation.is_set()
}

/// The `fields` rows of a gather: each projected field by its result key
/// and label, the group keys and aggregates after them; an empty list when
/// the gather names no fields (its columns are then the rows' own keys).
pub fn gather_fields(query: &GatherQuery) -> Vec<RowField> {
    let field = |key: &str, label: Option<&str>| RowField {
        field: key.to_string(),
        look: None,
        settings: Map::new(),
        label: label.map(str::to_string),
    };
    let definition = &query.definition;
    let mut out: Vec<RowField> = definition
        .fields
        .iter()
        .map(|f| field(f.result_key(), Some(f.display_label())))
        .collect();
    for key in &definition.aggregation.group_by {
        if !out.iter().any(|f| f.field == *key) {
            out.push(field(key, None));
        }
    }
    for aggregate in &definition.aggregation.aggregates {
        out.push(field(&aggregate.label, None));
    }
    out
}

/// How `query`'s display is drawn (`docs/design/display.md`, section 4,
/// "Gather display"): the stored `spread` and `row` when it has them, else
/// `format` read as a spread for this release:
///
/// - `table`: `table`, `fields` rows over the gather's fields;
/// - `list` over items: `list`, each row through the lens the theme's
///   `post_list` asks for (`summary` for a theme without the option);
/// - `list` over records or aggregates: `list`, `fields` rows over the
///   projected columns, so their values, grouping and row count stay;
/// - `grid`: `grid` with the `card` lens (fields rows when the rows are not
///   items);
/// - `custom`: `legacy_template`, the named template drawn as before.
///
/// A stored spread that does not exist is drawn as `list` with a logged
/// warning; a row mode the spread does not allow is replaced by one it does.
pub fn effective(query: &GatherQuery) -> Effective {
    let display: &QueryDisplay = &query.display;
    let items = rows_are_items(query);
    let fields_rows = || RowPlan::Fields(gather_fields(query));
    let (spread, settings, legacy_template, default_row) = match &display.layout.spread {
        Some(SpreadChoice { name, settings }) => match find(name) {
            Some(spread) => (spread, settings.clone(), None, None),
            None => {
                // A spread a disabled plugin declared, or one refused at
                // startup: the kernel default, said once per server.
                super::plugin_defs::warn_once(
                    &format!("spread:{}:{name}", query.query_id),
                    &format!(
                        "gather '{}' names the spread '{name}', which is missing or disabled; drawn as a list",
                        query.query_id
                    ),
                );
                (list(), Value::Null, None, None)
            }
        },
        None => match &display.format {
            DisplayFormat::Table => (find(TABLE).unwrap_or_else(list), Value::Null, None, None),
            DisplayFormat::List if items => (
                list(),
                Value::Null,
                None,
                Some(RowPlan::Lens {
                    lens: super::lens::SUMMARY.to_string(),
                    first: None,
                    theme_shape: true,
                }),
            ),
            DisplayFormat::List => (list(), Value::Null, None, Some(fields_rows())),
            DisplayFormat::Grid => (find(GRID).unwrap_or_else(list), Value::Null, None, None),
            DisplayFormat::Custom(template) => (
                find(LEGACY_TEMPLATE).unwrap_or_else(list),
                serde_json::json!({ "template": template }),
                Some(template.clone()),
                None,
            ),
        },
    };
    let stored_row = display.layout.row.as_ref().and_then(row_plan);
    let mut row = stored_row.or(default_row).unwrap_or_else(|| {
        if items && spread.row_mode().lens() {
            RowPlan::Lens {
                lens: if matches!(spread.name(), GRID | CAROUSEL | GALLERY | MAP) {
                    super::lens::CARD
                } else {
                    super::lens::SUMMARY
                }
                .to_string(),
                first: None,
                theme_shape: false,
            }
        } else {
            fields_rows()
        }
    });
    // A lens needs items; a spread may refuse a mode.
    let lens_allowed = items && spread.row_mode().lens();
    if matches!(row, RowPlan::Lens { .. }) && !lens_allowed {
        row = fields_rows();
    }
    if matches!(row, RowPlan::Fields(_)) && !spread.row_mode().fields() && items {
        row = RowPlan::Lens {
            lens: super::lens::CARD.to_string(),
            first: None,
            theme_shape: false,
        };
    }
    Effective {
        spread,
        settings,
        row,
        legacy_template,
    }
}

/// A stored `row` as a plan: its lens, or its fields; `None` when it names
/// neither.
fn row_plan(row: &RowChoice) -> Option<RowPlan> {
    if let Some(fields) = &row.fields {
        return Some(RowPlan::Fields(fields.clone()));
    }
    row.lens.as_ref().map(|lens| RowPlan::Lens {
        lens: lens.clone(),
        first: row
            .first
            .as_ref()
            .filter(|f| f.count > 0)
            .map(|f| (f.count, f.lens.clone())),
        theme_shape: false,
    })
}

/// The cell width a gather's rows are read with: its own `stored` one,
/// else the spread's. A stored value the grammar cannot read, and that is
/// not the free text the grammar replaced either, is the full content
/// width, with one warning naming the gather.
pub fn stored_cell_width(spread: &Spread, stored: Option<&Value>, gather: &str) -> CellWidth {
    let Some(stored) = stored else {
        return spread.cell_width().clone();
    };
    CellWidth::parse_stored(stored, spread.schema()).unwrap_or_else(|problem| {
        crate::settings_schema::log_once(
            &format!("gather_display:{gather}"),
            "cell_width",
            &format!("{problem}; the full content width is used"),
        );
        CellWidth::FULL
    })
}

/// The spread a stored `format` is read as when the display names none.
pub fn spread_for_format(format: &DisplayFormat) -> &'static str {
    match format {
        DisplayFormat::Table => TABLE,
        DisplayFormat::List => LIST,
        DisplayFormat::Grid => GRID,
        DisplayFormat::Custom(_) => LEGACY_TEMPLATE,
    }
}

/// The `format` written beside `spread` for this release, so the release
/// before it, which reads only `format`, draws the gather the nearest way
/// it can: a spread of the same name, `list` for anything else.
pub fn format_for(spread: &str) -> DisplayFormat {
    match spread {
        TABLE => DisplayFormat::Table,
        GRID => DisplayFormat::Grid,
        _ => DisplayFormat::List,
    }
}

/// Strict on write: check a display's `spread` and `row` for a save, and
/// return the display to store, its settings normalised (defaults filled
/// in) and `format` written to match. Every problem at once, each naming
/// the setting or key.
pub fn validate_display(
    display: &mut QueryDisplay,
    query: &GatherQuery,
    tokens: &ThemeTokens,
) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(choice) = display.layout.spread.clone() else {
        if let Some(row) = &display.layout.row {
            errors.extend(check_row(row, None, query));
        }
        errors.extend(check_wrapper(display));
        errors.extend(check_choices(display, query));
        errors.extend(check_cell_width(display, effective(query).spread));
        return errors;
    };
    let Some(spread) = find(&choice.name).filter(|s| s.offered()) else {
        errors.push(format!("spread '{}' does not exist", choice.name));
        return errors;
    };
    match (spread.rows(), rows_are_items(query)) {
        (RowsAccepted::Items, false) => errors.push(format!(
            "spread '{}' draws items; this gather's rows are records or summaries",
            choice.name
        )),
        (RowsAccepted::Records, true) => errors.push(format!(
            "spread '{}' draws records; this gather's rows are items",
            choice.name
        )),
        _ => {}
    }
    let lenses = super::lens::lens_names();
    let mut ctx = ValidationContext::new(tokens);
    ctx.lenses = Some(&lenses);
    match spread.schema().validate(&choice.settings, &ctx) {
        Ok(settings) => {
            display.layout.spread = Some(SpreadChoice {
                name: choice.name.clone(),
                settings: Value::Object(settings),
            });
        }
        Err(problems) => errors.extend(
            problems
                .into_iter()
                .map(|e| format!("spread '{}' setting {e}", choice.name)),
        ),
    }
    if let Some(row) = &display.layout.row {
        errors.extend(check_row(row, Some(spread), query));
    }
    errors.extend(check_wrapper(display));
    errors.extend(check_choices(display, query));
    errors.extend(check_cell_width(display, spread));
    display.format = format_for(&choice.name);
    errors
}

/// The problems of what a display offers and says around its rows: the page
/// sizes a visitor may choose, and the translations of its empty texts.
fn check_choices(display: &mut QueryDisplay, query: &GatherQuery) -> Vec<String> {
    let exposed: Vec<&str> = query
        .definition
        .filters
        .iter()
        .filter(|f| f.exposed)
        .map(|f| f.field.as_str())
        .collect();
    let mut errors = crate::gather::page_size::check(display, &exposed);
    for (language, texts) in &display.layout.translations {
        if crate::models::language::validate_language_id(language).is_err() {
            errors.push(format!("translations: '{language}' is no language code"));
        }
        for key in texts.keys() {
            if !matches!(key.as_str(), "empty_text" | "no_matches_text") {
                errors.push(format!(
                    "translations.{language}: '{key}' is not empty_text or no_matches_text"
                ));
            }
        }
    }
    errors
}

/// A stored `cell_width`'s problem, if any; one that has none is rewritten
/// in the grammar, so the free text it replaced leaves the store on the
/// gather's next save.
fn check_cell_width(display: &mut QueryDisplay, spread: &Spread) -> Option<String> {
    let stored = display.layout.cell_width.as_ref()?;
    match CellWidth::parse_stored(stored, spread.schema()) {
        Ok(width) => {
            display.layout.cell_width = Some(width.into());
            None
        }
        Err(problem) => Some(problem),
    }
}

/// A stored `row`'s problems.
fn check_row(row: &RowChoice, spread: Option<&Spread>, query: &GatherQuery) -> Vec<String> {
    let mut errors = Vec::new();
    match (&row.lens, &row.fields) {
        (Some(_), Some(_)) => errors.push("row names both a lens and fields".to_string()),
        (None, None) => errors.push("row names neither a lens nor fields".to_string()),
        _ => {}
    }
    if row.card_link && row.lens.is_none() {
        errors.push("row card_link needs a lens: only a card can be one link".to_string());
    }
    for lens in row.lens.iter().chain(row.first.as_ref().map(|f| &f.lens)) {
        if !super::lens::is_lens_name(lens) {
            errors.push(format!("row lens '{lens}' is not a lens name"));
        }
    }
    if row.lens.is_some() && !rows_are_items(query) {
        errors.push("row lens needs a gather of items without a summary".to_string());
    }
    if let Some(spread) = spread {
        if row.lens.is_some() && !spread.row_mode().lens() {
            errors.push(format!("spread '{}' draws fields rows only", spread.name()));
        }
        if row.fields.is_some() && !spread.row_mode().fields() {
            errors.push(format!(
                "spread '{}' draws rows through a lens only",
                spread.name()
            ));
        }
    }
    for field in row.fields.iter().flatten() {
        if let Some(look) = &field.look {
            match super::looks::find(look) {
                Some(found) => {
                    if let Err(problems) = found.schema().validate(
                        &Value::Object(field.settings.clone()),
                        &ValidationContext::default(),
                    ) {
                        for e in problems {
                            errors.push(format!("row field '{}' look setting {e}", field.field));
                        }
                    }
                }
                None => errors.push(format!(
                    "row field '{}' names look '{look}', which does not exist",
                    field.field
                )),
            }
        }
    }
    errors
}

/// The wrapper's problems: too many grouping levels, a heading level out
/// of range.
fn check_wrapper(display: &QueryDisplay) -> Vec<String> {
    let wrapper = &display.layout.wrapper;
    let mut errors = Vec::new();
    if wrapper.grouping.len() > crate::gather::types::MAX_GROUPING_LEVELS {
        errors.push(format!(
            "wrapper groups by {} levels; at most {}",
            wrapper.grouping.len(),
            crate::gather::types::MAX_GROUPING_LEVELS
        ));
    }
    for level in &wrapper.grouping {
        if !(2..=6).contains(&level.heading_level) {
            errors.push(format!(
                "grouping by '{}' has heading level {}; 2 to 6",
                level.field, level.heading_level
            ));
        }
    }
    errors
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_spreads_load_without_a_refusal() {
        check_kernel().unwrap();
        let names: Vec<&str> = all().iter().map(Spread::name).collect();
        assert_eq!(
            names,
            [
                LIST,
                GRID,
                TABLE,
                CAROUSEL,
                GALLERY,
                ACCORDION,
                TABS,
                MAP,
                LEGACY_TEMPLATE
            ]
        );
        // The interactive spreads draw items through a lens; a script of
        // their own they do not ship: the kernel behaviours enhance them.
        for name in [CAROUSEL, GALLERY, ACCORDION, TABS, MAP] {
            let spread = find(name).unwrap();
            assert_eq!(spread.rows(), RowsAccepted::Items, "{name}");
            assert!(spread.row_mode().lens() && !spread.row_mode().fields());
            assert!(spread.module().is_none(), "{name}");
            assert!(spread.offered());
        }
        assert!(find(TABLE).unwrap().row_mode().fields());
        assert!(!find(TABLE).unwrap().row_mode().lens());
        assert!(!find(LEGACY_TEMPLATE).unwrap().offered());
    }

    #[test]
    fn a_plugin_naming_a_kernel_spread_is_refused_naming_both_files() {
        let text = KERNEL_SPREAD_FILES[0].1.to_string();
        let (spreads, errors) = load(&[
            kernel_source(),
            SpreadSource {
                origin: "plugin_x".into(),
                plugin: Some("plugin_x".into()),
                files: vec![("list.spread.toml".into(), text)],
            },
        ]);
        // The kernel's `list` stays, and only it: the plugin's is disabled.
        let lists: Vec<&Spread> = spreads.iter().filter(|s| s.name() == LIST).collect();
        assert_eq!(lists.len(), 1);
        assert!(lists[0].plugin().is_none());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("kernel: list.spread.toml"), "{errors:?}");
        assert!(
            errors[0].contains("plugin_x: list.spread.toml"),
            "{errors:?}"
        );
    }

    #[test]
    fn two_plugins_declaring_one_name_both_lose_it() {
        let text = "label = \"X\"\nrows = \"items\"\nrow_mode = \"lens\"\ncell_width = \"1/1\"\n";
        let plugin = |name: &str| SpreadSource {
            origin: format!("plugin {name}"),
            plugin: Some(name.into()),
            files: vec![("strip.spread.toml".into(), text.into())],
        };
        let (spreads, errors) = load(&[kernel_source(), plugin("a"), plugin("b")]);
        assert!(!spreads.iter().any(|s| s.name() == "strip"));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("plugin a: strip.spread.toml"),
            "{errors:?}"
        );
        assert!(
            errors[0].contains("plugin b: strip.spread.toml"),
            "{errors:?}"
        );
        assert!(
            errors[0].contains("every declaration is disabled"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_plugin_spread_serves_its_assets_from_its_own_static_directory() {
        let text = "label = \"X\"\nrows = \"items\"\nrow_mode = \"lens\"\ncell_width = \"1/1\"\nstylesheets = [\"css/strip.css\"]\nmodule = \"js/strip.js\"\n";
        let (spreads, errors) = load(&[SpreadSource {
            origin: "plugin a".into(),
            plugin: Some("a".into()),
            files: vec![("strip.spread.toml".into(), text.into())],
        }]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            spreads[0].stylesheet_urls(),
            ["/static/plugins/a/css/strip.css"]
        );
        assert_eq!(
            spreads[0].module_url().as_deref(),
            Some("/static/plugins/a/js/strip.js")
        );
        assert_eq!(
            find(GRID).unwrap().stylesheet_urls(),
            ["/static/css/spreads/grid.css"]
        );
    }

    #[test]
    fn unknown_keys_and_bad_paths_are_refused() {
        let base = "label = \"X\"\nrows = \"items\"\nrow_mode = \"lens\"\ncell_width = \"1/1\"\n";
        let one = |extra: &str| {
            load(&[SpreadSource {
                origin: "t".into(),
                plugin: None,
                files: vec![("x.spread.toml".into(), format!("{base}{extra}"))],
            }])
        };
        assert!(one("").1.is_empty());
        assert!(!one("mystery = 1\n").1.is_empty());
        assert!(!one("stylesheets = [\"../x.css\"]\n").1.is_empty());
        assert!(!one("module = \"https://cdn.example/x.js\"\n").1.is_empty());
        assert!(!one("template = \"gather/x.html\"\n").1.is_empty());
        let (_, errors) = load(&[SpreadSource {
            origin: "t".into(),
            plugin: None,
            files: vec![("x.spread.toml".into(), base.replace("1/1", "1/nothing"))],
        }]);
        assert!(errors[0].contains("not an integer setting"), "{errors:?}");
    }

    #[test]
    fn a_spread_is_drawn_through_the_template_it_declares() {
        let base = "label = \"X\"\nrows = \"items\"\nrow_mode = \"lens\"\ncell_width = \"1/1\"\n";
        let (spreads, errors) = load(&[SpreadSource {
            origin: "t".into(),
            plugin: None,
            files: vec![(
                "mosaic.spread.toml".into(),
                format!("{base}template = \"spreads/tiles.html\"\n"),
            )],
        }]);
        assert!(errors.is_empty(), "{errors:?}");
        let mosaic = spreads.iter().find(|s| s.name() == "mosaic").unwrap();
        assert_eq!(
            mosaic.template_suggestions("news"),
            [
                "spreads/mosaic--news.html".to_string(),
                "spreads/tiles.html".to_string()
            ]
        );
        assert_eq!(
            find(GRID).unwrap().template_suggestions("news")[1],
            "spreads/grid.html"
        );
    }

    #[test]
    fn a_spread_is_refused_for_rows_it_does_not_accept() {
        let mut query = GatherQuery::default();
        query.definition.base_table = "redirect".to_string();
        let mut display = QueryDisplay::default();
        display.layout.spread = Some(SpreadChoice {
            name: GRID.to_string(),
            settings: serde_json::json!({}),
        });
        let errors = validate_display(&mut display, &query, &ThemeTokens::default());
        assert!(
            errors.iter().any(|e| e.contains("draws items")),
            "{errors:?}"
        );

        query.definition.base_table = "item".to_string();
        let mut display = QueryDisplay::default();
        display.layout.spread = Some(SpreadChoice {
            name: GRID.to_string(),
            settings: serde_json::json!({}),
        });
        let errors = validate_display(&mut display, &query, &ThemeTokens::default());
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn the_grid_cell_width_divides_by_its_columns() {
        let grid = find(GRID).unwrap();
        let settings = grid.schema().defaults();
        let widths = grid
            .cell_width()
            .resolve(&settings, &ThemeTokens::default());
        let as_text: Vec<(u32, String)> = widths
            .into_iter()
            .map(|(px, f)| (px, f.to_string()))
            .collect();
        assert_eq!(
            as_text,
            [
                (0, "1/1".to_string()),
                (768, "1/2".to_string()),
                (1024, "1/3".to_string()),
            ]
        );
    }

    #[test]
    fn a_stored_cell_width_is_read_leniently_and_saved_in_the_grammar() {
        let grid = find(GRID).unwrap();
        let read = |v: Value| stored_cell_width(grid, Some(&v), "news");
        assert_eq!(&stored_cell_width(grid, None, "news"), grid.cell_width());
        assert_eq!(read(serde_json::json!("100vw")), CellWidth::FULL);
        assert_eq!(
            read(serde_json::json!("100vw / columns")),
            CellWidth::PerSetting("columns".into())
        );
        // Neither the grammar nor what it replaced: the full content width.
        assert_eq!(read(serde_json::json!("calc(50% - 1em)")), CellWidth::FULL);

        let mut query = GatherQuery::default();
        query.definition.base_table = "item".to_string();
        let save = |width: Value| {
            let mut display = QueryDisplay::default();
            display.layout.spread = Some(SpreadChoice {
                name: GRID.to_string(),
                settings: serde_json::json!({}),
            });
            display.layout.cell_width = Some(width);
            let errors = validate_display(&mut display, &query, &ThemeTokens::default());
            (errors, display.layout.cell_width)
        };
        let (errors, stored) = save(serde_json::json!("100vw / columns"));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(stored, Some(serde_json::json!("1/columns")));
        let (errors, _) = save(serde_json::json!("33%"));
        assert!(errors[0].contains("cell_width '33%'"), "{errors:?}");
    }
}
