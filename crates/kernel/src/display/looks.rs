//! Looks: how one field value is drawn (`docs/design/display.md`, section 2).
//!
//! A look is declared in `<name>.look.toml`: a label, the field types it
//! accepts, its settings schema (the B478b settings kinds and constraints),
//! and how it draws. The kernel's own declarations are compiled in from
//! `crates/kernel/looks/` and read at startup with `deny_unknown_fields`;
//! [`load`] takes any number of sources, so each enabled plugin's `looks/`
//! directory is a second source, not a second loader ([`install`], called
//! at startup by [`super::plugin_defs`]). A declaration that does not parse
//! or validate is disabled with an error naming its file. A plugin may not
//! redefine a kernel look: its declaration is disabled and the kernel's
//! kept. Two plugins declaring one name are both disabled, naming both.
//!
//! Most looks draw through a template, `looks/<name>.html`, once per value
//! (or once for all values, `values = "all"`), and the kernel wraps what
//! they draw with the generic per field settings (label, multiple values,
//! hide when empty, class): no look implements those. The looks the item
//! page drew before the display plan (`draw = "kernel"`) are Rust functions
//! here, which keeps `full` byte identical; they escape every value they
//! print, or print text that has been through its own text format, and are
//! not sanitised again: that would rewrite their markup (ammonia
//! reserialises it) and the item page's bytes with it.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;
use trovato_sdk::types::FieldType;

use super::behaviour::Behaviour;
use super::lens::{LabelPosition, field_type_name};
use super::tree::{FieldNode, LinkValue, Prepared, TelephoneValue};
use crate::settings_schema::constraint::Constraint;
use crate::settings_schema::kind::RawField;
use crate::settings_schema::{RawSettingsSchema, SettingsSchema};

/// How a look draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Draw {
    /// Through its template, `looks/<name>.html`.
    #[default]
    Template,
    /// Through a kernel function: the looks the item page drew before the
    /// display plan, kept byte for byte.
    Kernel,
}

/// What one call of a look's template draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValuesMode {
    /// One value per call; the kernel joins them.
    #[default]
    Each,
    /// Every value in one call (a table, a carousel, a gallery).
    All,
}

/// The type names a look may accept: the field types as the settings
/// schema names them, and the pseudo fields' own types.
pub const TYPE_NAMES: &[&str] = &[
    "text",
    "text_long",
    "integer",
    "float",
    "boolean",
    "record_reference",
    "category_reference",
    "file",
    "media",
    "date",
    "datetime",
    "email",
    "compound",
    "blocks",
    "page_builder",
    "link",
    "list",
    "telephone",
    "plugin",
    "title",
    "type",
    "author",
    "read_more",
    "excerpt",
];

/// A look declaration as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLook {
    label: String,
    accepts: Vec<String>,
    #[serde(default)]
    draw: Draw,
    #[serde(default)]
    values: ValuesMode,
    #[serde(default)]
    behaviour: Option<Behaviour>,
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    stylesheets: Vec<String>,
    #[serde(default)]
    settings: Vec<RawField>,
    #[serde(default)]
    constraints: Vec<Constraint>,
}

/// One look: its name, the field types it draws, its settings and how it
/// draws.
#[derive(Debug, Clone)]
pub struct Look {
    name: String,
    label: String,
    accepts: Vec<String>,
    draw: Draw,
    values: ValuesMode,
    behaviour: Option<Behaviour>,
    classes: Vec<String>,
    template: String,
    stylesheets: Vec<String>,
    /// The addresses of `stylesheets`, resolved once when it is read.
    stylesheet_urls: Vec<String>,
    schema: SettingsSchema,
    source: String,
    plugin: Option<String>,
}

impl Look {
    /// The look's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its label, for the admin.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whether it draws a field of `field_type`.
    pub fn accepts(&self, field_type: &FieldType) -> bool {
        self.accepts_name(field_type_name(field_type))
    }

    /// Whether it draws a field or pseudo field of the type named `name`.
    pub fn accepts_name(&self, name: &str) -> bool {
        self.accepts.iter().any(|a| a == name)
    }

    /// The type names it accepts.
    pub fn accepted(&self) -> &[String] {
        &self.accepts
    }

    /// How it draws.
    pub fn draw(&self) -> Draw {
        self.draw
    }

    /// Whether its template draws one value per call or all at once.
    pub fn values(&self) -> ValuesMode {
        self.values
    }

    /// The kernel behaviour it needs, if any.
    pub fn behaviour(&self) -> Option<Behaviour> {
        self.behaviour
    }

    /// The classes a lens may add to it.
    pub fn classes(&self) -> &[String] {
        &self.classes
    }

    /// Its template, `looks/<name>.html` unless it names another.
    pub fn template(&self) -> &str {
        &self.template
    }

    /// Its settings schema.
    pub fn schema(&self) -> &SettingsSchema {
        &self.schema
    }

    /// The file it was declared in, with its source.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The plugin that declares it; `None` for a kernel look.
    pub fn plugin(&self) -> Option<&str> {
        self.plugin.as_deref()
    }

    /// Its stylesheets, relative paths under its declarer's `static/`.
    pub fn stylesheets(&self) -> &[String] {
        &self.stylesheets
    }

    /// The addresses of its stylesheets, same origin: `/static/<path>` for
    /// the kernel, `/static/plugins/<plugin>/<path>` for a plugin. A page
    /// links them once, only when the look draws a value on it.
    pub fn stylesheet_urls(&self) -> &[String] {
        &self.stylesheet_urls
    }
}

/// Where look declarations come from: the kernel's compiled in set, or a
/// plugin's `looks/` directory.
#[derive(Debug, Clone)]
pub struct LookSource {
    /// Who declares them (`kernel`, `plugin <name>`), for error messages.
    pub origin: String,
    /// The plugin that declares them; `None` for the kernel's.
    pub plugin: Option<String>,
    /// `(file name, contents)` of each `<name>.look.toml`.
    pub files: Vec<(String, String)>,
}

/// The kernel's look declarations, compiled in.
macro_rules! kernel_looks {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../looks/", $name, ".look.toml")))),*]
    };
}

/// Every `crates/kernel/looks/<name>.look.toml`, by name.
pub const KERNEL_LOOK_FILES: &[(&str, &str)] = kernel_looks![
    "author",
    "blocks",
    "boolean_icon",
    "boolean_if_true",
    "boolean_label",
    "category_chip",
    "category_label",
    "category_link",
    "category_trail",
    "compound",
    "contact_link",
    "contact_plain",
    "currency",
    "date",
    "date_badge",
    "date_custom",
    "date_iso",
    "date_range",
    "date_relative",
    "datetime",
    "excerpt",
    "file_link",
    "file_table",
    "image",
    "image_background",
    "image_carousel",
    "image_gallery",
    "image_url",
    "link",
    "link_button",
    "link_url",
    "list_chips",
    "list_key",
    "list_label",
    "map",
    "media",
    "media_figure",
    "media_player",
    "number",
    "number_compact",
    "open_in_maps",
    "page_builder",
    "percent",
    "plugin_kind",
    "read_more",
    "record_reference_template",
    "reference_chips",
    "reference_id",
    "reference_label",
    "reference_lens",
    "text_formatted",
    "text_linked",
    "text_plain",
    "text_summary_or_trimmed",
    "text_trimmed",
    "text_trimmed_formatted",
    "title"
];

/// The kernel's source.
pub fn kernel_source() -> LookSource {
    LookSource {
        origin: crate::plugin::names::KERNEL.to_string(),
        plugin: None,
        files: KERNEL_LOOK_FILES
            .iter()
            .map(|(name, text)| (format!("{name}.look.toml"), (*text).to_string()))
            .collect(),
    }
}

/// Read one declaration.
fn parse(source: &LookSource, file: &str, text: &str) -> Result<Look, String> {
    let origin = source.origin.as_str();
    let name = file
        .strip_suffix(".look.toml")
        .ok_or_else(|| "a look file is named <name>.look.toml".to_string())?;
    if !crate::settings_schema::kind::is_machine_name(name) {
        return Err(format!("'{name}' is not a machine name"));
    }
    let raw: RawLook = toml::from_str(text).map_err(|e| e.to_string())?;
    if source.plugin.is_some() && raw.draw != Draw::Template {
        return Err(
            "a plugin look draws through its template (`draw = \"kernel\"` is the kernel's own)"
                .into(),
        );
    }
    if raw.accepts.is_empty() {
        return Err("accepts names no field type".into());
    }
    if let Some(unknown) = raw
        .accepts
        .iter()
        .find(|a| !TYPE_NAMES.contains(&a.as_str()))
    {
        return Err(format!("accepts an unknown field type '{unknown}'"));
    }
    if let Some(bad) = raw.classes.iter().find(|c| {
        !c.chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
    }) {
        return Err(format!("class '{bad}' is not a plain class name"));
    }
    if let Some(bad) = raw
        .stylesheets
        .iter()
        .find(|s| !super::spread::is_asset_path(s, ".css"))
    {
        return Err(format!("stylesheet '{bad}' is not a relative .css path"));
    }
    let schema = SettingsSchema::from_raw_with_classes(
        RawSettingsSchema {
            settings: raw.settings,
            constraints: raw.constraints,
        },
        &raw.classes,
    )
    .map_err(|e| e.to_string())?;
    let template = match raw.template {
        Some(t) if t.starts_with("looks/") && t.ends_with(".html") => t,
        Some(t) => return Err(format!("template '{t}' is not under looks/")),
        None => format!("looks/{name}.html"),
    };
    Ok(Look {
        name: name.to_string(),
        label: raw.label,
        accepts: raw.accepts,
        draw: raw.draw,
        values: raw.values,
        behaviour: raw.behaviour,
        classes: raw.classes,
        template,
        stylesheet_urls: raw
            .stylesheets
            .iter()
            .map(|s| match &source.plugin {
                Some(plugin) => format!("/static/plugins/{plugin}/{s}"),
                None => format!("/static/{s}"),
            })
            .collect(),
        stylesheets: raw.stylesheets,
        schema,
        source: format!("{origin}: {file}"),
        plugin: source.plugin.clone(),
    })
}

/// Load every declaration of `sources`. A file that does not parse or
/// validate is left out; each refusal is returned (and logged by the
/// caller), naming the file. A kernel look may only be declared by the
/// kernel: a plugin's declaration of one is disabled and the kernel's kept.
/// Any other name declared twice is disabled in every source.
pub fn load(sources: &[LookSource]) -> (Vec<Look>, Vec<String>) {
    let mut errors = Vec::new();
    let mut by_name: BTreeMap<String, Vec<Look>> = BTreeMap::new();
    for source in sources {
        for (file, text) in &source.files {
            match parse(source, file, text) {
                Ok(look) => by_name.entry(look.name.clone()).or_default().push(look),
                Err(e) => errors.push(format!("{}: {file}: {e}; disabled", source.origin)),
            }
        }
    }
    let mut looks = Vec::new();
    for (name, mut found) in by_name {
        if found.len() == 1 {
            looks.extend(found.pop());
            continue;
        }
        let all: Vec<&str> = found.iter().map(|l| l.source.as_str()).collect();
        let all = all.join(", ");
        let kernel: Vec<usize> = (0..found.len())
            .filter(|i| found[*i].plugin.is_none())
            .collect();
        if let [only] = kernel.as_slice() {
            errors.push(format!(
                "look '{name}' is declared more than once ({all}); it is a kernel look, so the kernel's declaration is kept and every plugin's is disabled"
            ));
            looks.push(found.swap_remove(*only));
        } else {
            errors.push(format!(
                "look '{name}' is declared more than once ({all}); every declaration is disabled"
            ));
        }
    }
    (looks, errors)
}

/// The loaded looks, with an index by name.
struct Registry {
    looks: Vec<Look>,
    by_name: HashMap<String, usize>,
}

impl Registry {
    fn new(looks: Vec<Look>) -> Self {
        let by_name = looks
            .iter()
            .enumerate()
            .map(|(i, l)| (l.name.clone(), i))
            .collect();
        Self { looks, by_name }
    }
}

/// The kernel's own looks.
static KERNEL: LazyLock<Registry> = LazyLock::new(|| {
    let (looks, errors) = load(&[kernel_source()]);
    for error in errors {
        tracing::error!(error = %error, "look declaration refused");
    }
    Registry::new(looks)
});

/// The registry renders read: the kernel's until [`install`] puts the
/// kernel's and the enabled plugins' in its place at startup.
static CURRENT: LazyLock<parking_lot::RwLock<&'static Registry>> =
    LazyLock::new(|| parking_lot::RwLock::new(&KERNEL));

fn current() -> &'static Registry {
    *CURRENT.read()
}

/// Load the kernel's looks and every source in `plugins` and make them the
/// registry every render reads; the refusals are returned for the caller to
/// log. Called once per server start (`AppState::new`); the registry it
/// replaces stays alive, since a render may still hold it, so each start
/// leaks one small registry: a start step, never a request step.
///
/// `check` is asked about each plugin look that loaded (its template and
/// its lint); one it refuses is disabled with its reason.
pub fn install(plugins: &[LookSource], check: &dyn Fn(&Look) -> Result<(), String>) -> Vec<String> {
    let mut sources = vec![kernel_source()];
    sources.extend(plugins.iter().cloned());
    let (mut looks, mut errors) = load(&sources);
    looks.retain(|look| {
        if look.plugin.is_none() {
            return true;
        }
        match check(look) {
            Ok(()) => true,
            Err(e) => {
                errors.push(format!("{}: {e}; disabled", look.source));
                false
            }
        }
    });
    let registry: &'static Registry = Box::leak(Box::new(Registry::new(looks)));
    *CURRENT.write() = registry;
    errors
}

/// Every look.
pub fn all() -> &'static [Look] {
    &current().looks
}

/// The look named `name`.
pub fn find(name: &str) -> Option<&'static Look> {
    let registry = current();
    registry.by_name.get(name).map(|i| &registry.looks[*i])
}

/// Whether `name` is a kernel look.
pub fn is_kernel(name: &str) -> bool {
    KERNEL.by_name.contains_key(name)
}

/// Every look with the field types it draws, for the settings schema's
/// `look` kind.
pub fn accepted_types() -> BTreeMap<String, Vec<String>> {
    all()
        .iter()
        .map(|l| (l.name.clone(), l.accepts.clone()))
        .collect()
}

/// The catalogue's default look for a field of `field_type`: the first of
/// its row in `docs/design/display.md`, section 2. What every lens but
/// `full` draws a field with when its configuration names no look.
// `File` is deprecated for new fields; its values are drawn for all of 1.x.
#[allow(deprecated)]
pub fn default_look_for_type(field_type: &FieldType) -> &'static str {
    match field_type {
        FieldType::Text { .. } => "text_plain",
        FieldType::TextLong => "text_formatted",
        FieldType::Integer | FieldType::Float => "number",
        FieldType::Boolean => "boolean_label",
        FieldType::Date => "date",
        FieldType::DateTime => "datetime",
        FieldType::Email | FieldType::Telephone => "contact_link",
        FieldType::Link => "link",
        FieldType::List => "list_label",
        FieldType::File => "file_link",
        FieldType::Media => "media",
        FieldType::RecordReference(_) => "reference_label",
        FieldType::CategoryReference(_) => "category_label",
        FieldType::Plugin { .. } => "plugin_kind",
        FieldType::Blocks => "blocks",
        FieldType::PageBuilder => "page_builder",
        FieldType::Compound { .. } => "compound",
        _ => "text_plain",
    }
}

/// The look `full` draws a field of `field_type` with when its
/// configuration names none: the look the item page drew it with before the
/// display plan, so `full` stays byte identical. For the types the item
/// page drew by value shape, [`look_for_value`] decides.
// `File` is deprecated for new fields; its values are drawn for all of 1.x.
#[allow(deprecated)]
pub fn full_look_for_type(field_type: &FieldType) -> &'static str {
    match field_type {
        FieldType::DateTime => "datetime",
        FieldType::Link => "link",
        FieldType::List => "list_label",
        FieldType::File => "file_link",
        FieldType::Media => "media",
        FieldType::RecordReference(_) => "record_reference_template",
        FieldType::Telephone => "contact_link",
        FieldType::Plugin { .. } => "plugin_kind",
        FieldType::Blocks => "blocks",
        FieldType::PageBuilder => "page_builder",
        FieldType::Compound { .. } => "compound",
        FieldType::TextLong => "text_formatted",
        _ => "text_plain",
    }
}

/// The look `lens` draws a field of `field_type` with when its
/// configuration names none.
pub fn default_look(lens: &str, field_type: &FieldType) -> &'static str {
    if lens == super::lens::FULL {
        full_look_for_type(field_type)
    } else {
        default_look_for_type(field_type)
    }
}

/// The look a value is drawn with when its lens names none: the item page's
/// own rule, by field type and then by the value's shape. `None` draws
/// nothing (a value of no shape the page draws, or a Blocks field whose
/// value is not a list).
// `File` is deprecated for new fields; its values are drawn for all of 1.x.
#[allow(deprecated)]
pub fn look_for_value(field_type: Option<&FieldType>, value: &Value) -> Option<&'static str> {
    match field_type {
        Some(FieldType::DateTime) => return Some("datetime"),
        Some(FieldType::Link) => return Some("link"),
        Some(FieldType::List) => return Some("list_label"),
        Some(FieldType::File) => return Some("file_link"),
        Some(FieldType::Media) => return Some("media"),
        Some(FieldType::RecordReference(_)) => return Some("record_reference_template"),
        Some(FieldType::Telephone) => return Some("contact_link"),
        Some(FieldType::Plugin { .. }) => return Some("plugin_kind"),
        Some(FieldType::Blocks) => return value.is_array().then_some("blocks"),
        Some(FieldType::PageBuilder) => return Some("page_builder"),
        _ => {}
    }
    if value.get("root").is_some() && value.get("content").is_some() {
        Some("page_builder")
    } else if value.get("sections").and_then(Value::as_array).is_some() {
        Some("compound")
    } else if value.get("value").and_then(Value::as_str).is_some() {
        Some("text_formatted")
    } else if !value.is_object() && !value.is_array() && !value.is_null() {
        Some("text_plain")
    } else {
        None
    }
}

/// The look a comment's value is drawn with when its lens names none
/// ([`super::plan::Context::every_value`]): [`look_for_value`], and for a list it
/// draws nothing of, the look of one value of it. A tag is drawn by its label.
pub(super) fn look_for_every_value(
    field_type: Option<&FieldType>,
    value: &Value,
) -> Option<&'static str> {
    if is_blank(value) {
        return None;
    }
    if matches!(field_type, Some(FieldType::CategoryReference(_))) {
        return Some("category_label");
    }
    look_for_value(field_type, value).or_else(|| {
        let values = value.as_array()?;
        match field_type {
            Some(FieldType::TextLong) => Some("text_formatted"),
            Some(FieldType::Blocks) => None,
            _ => values
                .iter()
                .any(|v| look_for_value(field_type, v).is_some())
                .then_some("text_plain"),
        }
    })
}

/// Whether there is nothing in `value` to show: no value, a text of spaces, or a
/// list of those.
pub(super) fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(values) => values.iter().all(is_blank),
        Value::Object(parts) => {
            parts.is_empty()
                || parts
                    .get("value")
                    .is_some_and(|text| !text.is_object() && is_blank(text))
        }
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// HTML-escape `s` as the item page always has (`&`, `<`, `>`, `"`, `'`).
pub(crate) fn escape(s: &str) -> String {
    crate::routes::helpers::html_escape(s)
}

/// The label of a labelled look, placed as the field says: inline (`Label:`
/// before the value, the item page's markup), above, hidden, or for screen
/// readers only. `escaped` is the label already escaped. Inline and above
/// end with the separator the value follows.
pub(crate) fn label(node: &FieldNode, escaped: &str, separator: &str) -> String {
    match node.label_position {
        LabelPosition::Inline => {
            format!("<strong class=\"field__label\">{escaped}:</strong>{separator}")
        }
        LabelPosition::Above => format!("<div class=\"field__label\">{escaped}</div>"),
        LabelPosition::Hidden => String::new(),
        LabelPosition::VisuallyHidden => {
            format!("<strong class=\"field__label visually-hidden\">{escaped}:</strong>{separator}")
        }
    }
}

/// The opening of a field's wrapper: `<div class="field{kind} field-<name>">`,
/// with the lens's chosen class after.
pub(crate) fn open(node: &FieldNode, kind: &str) -> String {
    let class = node
        .class
        .as_deref()
        .map(|c| format!(" {}", escape(c)))
        .unwrap_or_default();
    format!(
        "<div class=\"field{kind} field-{}{class}\">",
        escape(&node.field)
    )
}

/// Several drawn values, joined as the field says: the look's own
/// separator `default`, the lens's separator, or a list.
pub(crate) fn join(node: &FieldNode, items: &[String], default: &str) -> String {
    match node.join {
        super::lens::Join::Separator => items.join(
            node.separator
                .as_deref()
                .map(escape)
                .as_deref()
                .unwrap_or(default),
        ),
        super::lens::Join::Ul | super::lens::Join::Ol => {
            let tag = if node.join == super::lens::Join::Ul {
                "ul"
            } else {
                "ol"
            };
            let lis: String = items
                .iter()
                .map(|i| format!("<li class=\"field__item\">{i}</li>"))
                .collect();
            format!("<{tag} class=\"field__items\">{lis}</{tag}>")
        }
    }
}

/// Values each in their own `field__item` block, or a list as the field
/// says.
pub(crate) fn join_blocks(node: &FieldNode, items: &[String]) -> String {
    match node.join {
        super::lens::Join::Separator if node.separator.is_none() => items
            .iter()
            .map(|i| format!("<div class=\"field__item\">{i}</div>"))
            .collect(),
        _ => join(node, items, ""),
    }
}

/// `text_formatted`: text through its own text format, unlabelled.
fn text_formatted(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Formatted { html } => format!("{}{html}</div>", open(node, "")),
        _ => String::new(),
    }
}

/// `text_plain`: a plain value, labelled.
fn text_plain(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Plain { text } => format!(
            "{}{}{}</div>",
            open(node, ""),
            label(node, &crate::i18n::data_html(&node.label), " "),
            crate::i18n::data_markup(text.clone())
        ),
        _ => String::new(),
    }
}

/// One Link value: an `<a>` when its address is allowed, else its text.
fn link_html(link: &LinkValue) -> String {
    let Some(href) = &link.href else {
        return escape(&link.title);
    };
    let attrs = if link.new_tab {
        " target=\"_blank\" rel=\"noopener noreferrer\""
    } else {
        ""
    };
    format!(
        "<a href=\"{}\"{attrs}>{}</a>",
        escape(href),
        escape(&link.title)
    )
}

/// One Link value under the `link` look's settings: its text trimmed, its
/// `rel` words, and new tab as stored, always or never. With the settings
/// at their defaults it is [`link_html`], the item page's markup; a link
/// the look opens in a new tab says so to a screen reader.
fn link_html_with(link: &LinkValue, node: &FieldNode) -> String {
    let setting = |k: &str| node.settings.get(k);
    let trim = setting("trim").and_then(Value::as_u64);
    let rel_words: Vec<&str> = ["nofollow", "sponsored", "ugc"]
        .into_iter()
        .filter(|w| setting(w).and_then(Value::as_bool) == Some(true))
        .collect();
    let new_tab = setting("new_tab")
        .and_then(Value::as_str)
        .unwrap_or("as_stored");
    if trim.is_none() && rel_words.is_empty() && new_tab == "as_stored" {
        return link_html(link);
    }
    let title = match trim {
        Some(n) => {
            super::format::trim_text(
                &link.title,
                usize::try_from(n).unwrap_or(usize::MAX),
                super::format::Unit::Characters,
                "…",
            )
            .0
        }
        None => link.title.clone(),
    };
    let Some(href) = &link.href else {
        return escape(&title);
    };
    let tab = match new_tab {
        "always" => true,
        "never" => false,
        _ => link.new_tab,
    };
    let mut rel = rel_words;
    if tab {
        rel.extend(["noopener", "noreferrer"]);
    }
    let rel = if rel.is_empty() {
        String::new()
    } else {
        format!(" rel=\"{}\"", rel.join(" "))
    };
    let target = if tab { " target=\"_blank\"" } else { "" };
    let hint = if tab {
        format!(
            "<span class=\"visually-hidden\"> ({})</span>",
            escape(&crate::i18n::text("opens in a new tab", &[]))
        )
    } else {
        String::new()
    };
    format!(
        "<a href=\"{}\"{target}{rel}>{}{hint}</a>",
        escape(href),
        escape(&title)
    )
}

/// `link`: the field's links, labelled, comma separated.
fn link(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Links { links } if !links.is_empty() => {
            let items: Vec<String> = links.iter().map(|l| link_html_with(l, node)).collect();
            format!(
                "{}{}{}</div>",
                open(node, ""),
                label(node, &escape(&node.label), " "),
                join(node, &items, ", ")
            )
        }
        _ => String::new(),
    }
}

/// `plugin_kind`: the values of a field kind a plugin declares, labelled; each
/// value is the plugin's sanitised markup or the default display.
fn plugin_kind(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Formatted { html } if !html.is_empty() => format!(
            "{}{}{html}</div>",
            open(node, ""),
            label(node, &escape(&node.label), " "),
        ),
        _ => String::new(),
    }
}

/// `list_label`: the labels of a List field's keys, labelled.
fn list_label(node: &FieldNode) -> String {
    match &node.values {
        Prepared::ListLabels { text } if !text.is_empty() => format!(
            "{}{}{text}</div>",
            open(node, ""),
            label(node, &escape(&node.label), " "),
        ),
        _ => String::new(),
    }
}

/// One telephone value as a `tel:` link.
fn telephone_html(number: &TelephoneValue) -> String {
    format!(
        "<a href=\"tel:{}\">{}</a>",
        escape(&number.dial),
        escape(&number.entered)
    )
}

/// `contact_link`: telephone numbers as `tel:` links, labelled.
fn contact_link(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Telephones { numbers } if !numbers.is_empty() => {
            let items: Vec<String> = numbers.iter().map(telephone_html).collect();
            format!(
                "{}{}{}</div>",
                open(node, ""),
                label(node, &escape(&node.label), " "),
                join(node, &items, ", ")
            )
        }
        Prepared::Emails { addresses } if !addresses.is_empty() => {
            let items: Vec<String> = addresses
                .iter()
                .map(|a| format!("<a href=\"mailto:{}\">{}</a>", escape(a), escape(a)))
                .collect();
            format!(
                "{}{}{}</div>",
                open(node, ""),
                label(node, &escape(&node.label), " "),
                join(node, &items, ", ")
            )
        }
        _ => String::new(),
    }
}

/// A byte count as a reader says it: `512 B`, `4.2 KB`, `1.3 MB`, `2.0 GB`.
pub(crate) fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{} B", bytes.max(0));
    }
    // Precision lost past 2^53 bytes does not show at one decimal place.
    #[allow(clippy::cast_precision_loss)]
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// The HTML one resolved file (`{url, filename, mime, size, alt}`) draws
/// as: an `image/*` file as `<img loading="lazy">` with the file record's
/// alt text, or `fallback_alt` when it has none; anything else as a link
/// named by its filename, followed by its size. Every string is escaped,
/// and the ones a reader sees are marked as the site's data in marker mode,
/// as a template's print would be. `None` for an entry with no URL.
pub(crate) fn file_html(file: &Value, fallback_alt: &str) -> Option<String> {
    let url = file.get("url").and_then(|v| v.as_str())?;
    let filename = file.get("filename").and_then(|v| v.as_str()).unwrap_or(url);
    let mime = file.get("mime").and_then(|v| v.as_str()).unwrap_or("");
    if mime.starts_with("image/") {
        let alt = file
            .get("alt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or(fallback_alt);
        return Some(format!(
            "<img src=\"{}\" alt=\"{}\" loading=\"lazy\">",
            escape(url),
            crate::i18n::data_html(alt)
        ));
    }
    let size = file
        .get("size")
        .and_then(Value::as_i64)
        .map(|bytes| {
            format!(
                " <span class=\"field__file-size\">({})</span>",
                crate::i18n::data_html(&human_size(bytes))
            )
        })
        .unwrap_or_default();
    Some(format!(
        "<a href=\"{}\" type=\"{}\">{}</a>{size}",
        escape(url),
        escape(mime),
        crate::i18n::data_html(filename)
    ))
}

/// `file_link`: each file the viewer may be served, labelled; an image as
/// the image, anything else as a link with its size.
fn file_link(node: &FieldNode) -> String {
    let Prepared::Files {
        files,
        fallback_alt,
    } = &node.values
    else {
        return String::new();
    };
    let items: Vec<String> = files
        .iter()
        .filter_map(|file| file_html(file, fallback_alt))
        .collect();
    if items.is_empty() {
        return String::new();
    }
    format!(
        "{}{}{}</div>",
        open(node, " field--file"),
        label(node, &crate::i18n::data_html(&node.label), ""),
        join_blocks(node, &items)
    )
}

/// `media_figure`: an image as a `<figure>`, its `<figcaption>` holding the
/// caption and the credit (none when it has neither); any other file as a
/// link with its size. No label, and an image's alt text only in its `alt`.
fn media_figure(node: &FieldNode) -> String {
    let Prepared::MediaFigure {
        files,
        caption,
        credit,
    } = &node.values
    else {
        return String::new();
    };
    let figcaption = if caption.is_some() || credit.is_some() {
        format!(
            "<figcaption>{}{}</figcaption>",
            caption
                .as_ref()
                .map_or_else(String::new, |c| format!("{c} ")),
            credit.as_deref().map_or_else(String::new, |c| format!(
                "<span class=\"media__credit\">{}</span>",
                crate::i18n::data_html(c)
            ))
        )
    } else {
        String::new()
    };
    let items: Vec<String> = files
        .iter()
        .filter_map(|file| {
            let html = file_html(file, "")?;
            let is_image = file
                .get("mime")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("image/"));
            Some(if is_image {
                format!("<figure class=\"media\">{html}{figcaption}</figure>")
            } else {
                format!("<p>{html}</p>")
            })
        })
        .collect();
    if items.is_empty() {
        return String::new();
    }
    format!(
        "{}{}</div>",
        open(node, " field--media"),
        join_blocks(node, &items)
    )
}

/// `blocks`: content blocks through the block renderer.
fn blocks(node: &FieldNode) -> String {
    match &node.values {
        Prepared::Blocks { blocks } => format!(
            "{}{}</div>",
            open(node, " field--blocks"),
            crate::content::render_blocks(blocks)
        ),
        _ => String::new(),
    }
}

/// `page_builder`: the page builder field as it was drawn while loading.
fn page_builder(node: &FieldNode) -> String {
    match &node.values {
        Prepared::PageBuilder { html } => {
            format!("{}{html}</div>", open(node, " field--page-builder"))
        }
        _ => String::new(),
    }
}

/// `reference_label` and the past-the-budget form of `reference_lens`:
/// each viewable target's title linked to its page, labelled.
fn reference_label(node: &FieldNode) -> String {
    let Prepared::Targets { targets } = &node.values else {
        return String::new();
    };
    if targets.is_empty() {
        return String::new();
    }
    let items: Vec<String> = targets.iter().map(target_label).collect();
    format!(
        "{}{}{}</div>",
        open(node, " field--reference"),
        label(node, &crate::i18n::data_html(&node.label), ""),
        join_blocks(node, &items)
    )
}

/// A target's linked label.
fn target_label(target: &super::tree::Target) -> String {
    match target {
        // A label the look draws unlinked has no address.
        super::tree::Target::Label { title, url, .. } if url.is_empty() => {
            crate::i18n::data_html(title)
        }
        super::tree::Target::Label { title, url, .. } => format!(
            "<a href=\"{}\">{}</a>",
            escape(url),
            crate::i18n::data_html(title)
        ),
        super::tree::Target::Lens { node } => format!(
            "<a href=\"{}\">{}</a>",
            escape(&node.url),
            crate::i18n::data_html(&node.title)
        ),
    }
}

/// `reference_lens`: each viewable target drawn through the look's lens,
/// or as its linked label where the traversal budget stopped it.
fn reference_lens(node: &FieldNode) -> String {
    let Prepared::Targets { targets } = &node.values else {
        return String::new();
    };
    if targets.is_empty() {
        return String::new();
    }
    let items: String = targets
        .iter()
        .map(|target| match target {
            super::tree::Target::Lens { node: inner } => format!(
                "<div class=\"field__item field__item--lens lens lens--{}\">{}</div>",
                escape(&inner.lens),
                inner.html()
            ),
            label @ super::tree::Target::Label { .. } => {
                format!("<div class=\"field__item\">{}</div>", target_label(label))
            }
        })
        .collect();
    format!(
        "{}{}{items}</div>",
        open(node, " field--reference"),
        label(node, &crate::i18n::data_html(&node.label), ""),
    )
}

/// Draw `node` with a kernel look that needs no template, `None` for every
/// other look (the template looks, and `compound` and
/// `record_reference_template`, which draw through a theme template).
pub fn draw_pure(node: &FieldNode) -> Option<String> {
    Some(match node.look.as_str() {
        "text_formatted" => text_formatted(node),
        "text_plain" => text_plain(node),
        "link" => link(node),
        "list_label" => list_label(node),
        "contact_link" => contact_link(node),
        "plugin_kind" => plugin_kind(node),
        "file_link" => file_link(node),
        "media_figure" => media_figure(node),
        "blocks" => blocks(node),
        "page_builder" => page_builder(node),
        "reference_label" => reference_label(node),
        "reference_lens" => reference_lens(node),
        _ => return None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x.
#[allow(deprecated)]
mod tests {
    use super::*;

    #[test]
    fn every_kernel_look_loads() {
        let (looks, errors) = load(&[kernel_source()]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(looks.len(), KERNEL_LOOK_FILES.len());
    }

    /// No file under `crates/kernel/looks/` is left out of the compiled in
    /// set, and no name in it lacks its file.
    #[test]
    fn the_compiled_in_set_is_the_directory() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("looks");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter_map(|n| n.strip_suffix(".look.toml").map(str::to_string))
            .collect();
        on_disk.sort();
        let mut compiled: Vec<String> = KERNEL_LOOK_FILES
            .iter()
            .map(|(n, _)| (*n).to_string())
            .collect();
        compiled.sort();
        assert_eq!(on_disk, compiled);
    }

    /// Every template look has its template, and every template passes the
    /// display template lint.
    #[test]
    fn every_template_look_has_a_template_the_lint_passes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        for look in all().iter().filter(|l| l.draw() == Draw::Template) {
            let path = root.join(look.template());
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let problems = super::super::lint::check(&source);
            assert!(problems.is_empty(), "{}: {problems:?}", look.name());
        }
    }

    #[test]
    fn a_declaration_is_read_strictly() {
        let source = |files: &[(&str, &str)]| LookSource {
            origin: "test".into(),
            plugin: Some("test".into()),
            files: files
                .iter()
                .map(|(a, b)| ((*a).into(), (*b).into()))
                .collect(),
        };
        let ok = "label = \"A\"\naccepts = [\"text\"]\n";
        let (looks, errors) = load(&[source(&[("a.look.toml", ok)])]);
        assert_eq!((looks.len(), errors.len()), (1, 0));
        for (file, text, wanted) in [
            (
                "b.look.toml",
                "label = \"B\"\naccepts = [\"text\"]\ncolour = 1\n",
                "unknown field",
            ),
            (
                "c.look.toml",
                "label = \"C\"\naccepts = [\"picture\"]\n",
                "unknown field type",
            ),
            (
                "d.look.toml",
                "label = \"D\"\naccepts = [\"text\"]\nbehaviour = \"confetti\"\n",
                "unknown variant",
            ),
            (
                "e.look.toml",
                "label = \"E\"\naccepts = [\"text\"]\n[[settings]]\nname = \"n\"\ntype = \"integer\"\nmin = 5\ndefault = 1\n",
                "n",
            ),
        ] {
            let (looks, errors) = load(&[source(&[(file, text)])]);
            assert!(looks.is_empty(), "{file}");
            assert!(errors[0].contains(wanted), "{file}: {errors:?}");
        }
        // One name twice: both disabled, both named.
        let (looks, errors) = load(&[
            source(&[("a.look.toml", ok)]),
            LookSource {
                origin: "other".into(),
                plugin: Some("other".into()),
                files: vec![("a.look.toml".into(), ok.into())],
            },
        ]);
        assert!(looks.is_empty());
        assert!(
            errors[0].contains("test: a.look.toml") && errors[0].contains("other: a.look.toml"),
            "{errors:?}"
        );
        // A plugin naming a kernel look: the kernel's is kept, the plugin's
        // disabled, both named.
        let (looks, errors) = load(&[kernel_source(), source(&[("title.look.toml", ok)])]);
        let titles: Vec<&Look> = looks.iter().filter(|l| l.name() == "title").collect();
        assert_eq!(titles.len(), 1);
        assert!(titles[0].plugin().is_none());
        assert!(
            errors[0].contains("kernel: title.look.toml")
                && errors[0].contains("test: title.look.toml"),
            "{errors:?}"
        );
        // A plugin look draws through its template.
        let (looks, errors) = load(&[source(&[(
            "k.look.toml",
            "label = \"K\"\naccepts = [\"text\"]\ndraw = \"kernel\"\n",
        )])]);
        assert!(looks.is_empty());
        assert!(
            errors[0].contains("draws through its template"),
            "{errors:?}"
        );
    }

    #[test]
    fn every_field_type_has_a_default_look_that_draws_it() {
        for field_type in [
            FieldType::Text { max_length: None },
            FieldType::TextLong,
            FieldType::Integer,
            FieldType::Float,
            FieldType::Boolean,
            FieldType::RecordReference("page".into()),
            FieldType::CategoryReference("tags".into()),
            FieldType::File,
            FieldType::Date,
            FieldType::Email,
            FieldType::Blocks,
            FieldType::PageBuilder,
            FieldType::Link,
            FieldType::List,
            FieldType::Telephone,
            FieldType::DateTime,
            FieldType::Plugin { kind: "p:k".into() },
        ] {
            let look = find(default_look_for_type(&field_type)).unwrap();
            assert!(look.accepts(&field_type), "{field_type:?}");
            let look = find(full_look_for_type(&field_type)).unwrap();
            assert!(look.accepts(&field_type), "{field_type:?}");
        }
    }

    #[test]
    fn sizes_read_as_a_person_says_them() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(4300), "4.2 KB");
        assert_eq!(human_size(1_363_149), "1.3 MB");
        assert_eq!(human_size(2_147_483_648), "2.0 GB");
    }

    #[test]
    fn an_image_file_is_an_img_with_its_alt_text_escaped() {
        let html = file_html(
            &serde_json::json!({ "url": "/files/a.png", "mime": "image/png", "alt": "A \"b\" <c>" }),
            "Title",
        )
        .unwrap();
        assert_eq!(
            html,
            "<img src=\"/files/a.png\" alt=\"A &quot;b&quot; &lt;c&gt;\" loading=\"lazy\">"
        );
    }

    #[test]
    fn an_image_with_no_alt_text_takes_the_fallback() {
        let html = file_html(
            &serde_json::json!({ "url": "/files/a.png", "mime": "image/png" }),
            "Harbor",
        )
        .unwrap();
        assert!(html.contains("alt=\"Harbor\""), "{html}");
    }
}
