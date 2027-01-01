//! Lenses: the names, and the per item type configuration entity
//! `lens.<item_type>.<lens>` (`docs/design/display.md`, section 3).
//!
//! A lens is a name. For each item type it may have a stored configuration;
//! without one the kernel generates the default from the type's field list,
//! so every lens works for every type the moment the type exists. The eight
//! core lenses are the kernel's; a site builder adds a lens name by saving a
//! configuration under it, and a type with none for that name draws the
//! `summary` default.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use trovato_sdk::types::{FieldDefinition, FieldType};

use super::looks;
use crate::settings_schema::SettingsSchema;
use crate::settings_schema::validate::{ItemField, ValidationContext};

/// The lens the item page draws an item through.
pub const FULL: &str = "full";

/// The longest label a lens entry may give, in characters.
const MAX_LABEL: usize = 200;
/// The blog listing's and the front page's teaser.
pub const SUMMARY: &str = "summary";
/// A grid or carousel cell.
pub const CARD: &str = "card";
/// One line: the title, linked.
pub const COMPACT: &str = "compact";
/// The first row, or a page builder hero: the image behind the title.
pub const HERO: &str = "hero";
/// An item referenced inside another, in a bordered box.
pub const EMBED: &str = "embed";
/// An RSS or Atom entry.
pub const FEED: &str = "feed";
/// A search result.
pub const SEARCH_RESULT: &str = "search_result";

/// The kernel's lens names.
pub const KERNEL_LENSES: &[&str] = &[
    FULL,
    SUMMARY,
    CARD,
    COMPACT,
    HERO,
    EMBED,
    FEED,
    SEARCH_RESULT,
];

/// The lens names that exist, for the settings schema's `lens` kind: the
/// kernel's, and every name a site builder saved a configuration under.
pub fn lens_names() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = KERNEL_LENSES.iter().map(|s| (*s).to_string()).collect();
    names.extend(super::store::stored_lens_names());
    names
}

/// The lens names to choose from on the request's site: the kernel's, and those
/// of the configurations it draws with, shipped or its own. A stored setting may
/// name more ([`lens_names`]).
pub fn offered_lens_names() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = KERNEL_LENSES.iter().map(|s| (*s).to_string()).collect();
    names.extend(super::store::drawn_lens_names());
    names
}

/// The pseudo fields a lens may list beside the type's fields, each with
/// the type name its looks accept. Their values come from the item itself,
/// not its fields, so field access does not apply to them; a type that
/// declares a field of one of these names draws that field instead.
pub const PSEUDO_FIELDS: &[(&str, &str)] = &[
    ("title", "title"),
    ("created", "date"),
    ("changed", "date"),
    ("author", "author"),
    ("type", "type"),
    ("read_more", "read_more"),
    ("excerpt", "excerpt"),
];

/// The type name of `name` as a pseudo field of a type with `fields`, or
/// `None` when it is not one (or the type declares a field of that name).
pub fn pseudo_type(name: &str, fields: &[FieldDefinition]) -> Option<&'static str> {
    if fields.iter().any(|f| f.field_name == name) {
        return None;
    }
    PSEUDO_FIELDS
        .iter()
        .find(|(pseudo, _)| *pseudo == name)
        .map(|(_, t)| *t)
}

/// How a field with several values shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValuesSetting {
    /// Show only the first this many (after `offset`); none shows all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<u32>,
    /// Skip this many first.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: u32,
    /// How the values are joined.
    #[serde(default, skip_serializing_if = "is_default_join")]
    pub join: Join,
    /// The separator a `separator` join puts between values; none is the
    /// look's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
}

impl ValuesSetting {
    /// Whether it is the default: every value, joined the look's own way.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// `values` cut by `offset` and `first`.
    pub fn cut<T: Clone>(&self, values: &[T]) -> Vec<T> {
        let skipped = values.iter().skip(self.offset as usize);
        match self.first {
            Some(n) => skipped.take(n as usize).cloned().collect(),
            None => skipped.cloned().collect(),
        }
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_default_join(join: &Join) -> bool {
    *join == Join::Separator
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

/// How several values are joined.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    /// One after another, with the separator between.
    #[default]
    Separator,
    /// A bulleted list.
    Ul,
    /// A numbered list.
    Ol,
}

/// The most fields one lens configuration lists.
const MAX_FIELDS: usize = 200;

/// The most groups one lens configuration declares.
const MAX_GROUPS: usize = 50;

/// How the regions of a lens are laid out: a kernel layout, or one a plugin
/// declares (`lens_layouts/<name>.toml`, [`super::plugin_defs`]). Stored and
/// shown as its name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Layout {
    /// One region, `body`, everything in order.
    #[default]
    Stack,
    /// Media beside the rest.
    MediaLeft,
    /// Media above the rest.
    MediaTop,
    /// The rest drawn over the media.
    Overlay,
    /// Body and aside side by side.
    TwoColumn,
    /// A plugin's layout, by name: drawn through its own template with the
    /// regions it declares, or as `stack` when no enabled plugin declares
    /// it.
    Plugin(String),
}

/// The kernel's layout names, which no plugin may declare.
pub const KERNEL_LAYOUTS: &[&str] = &["stack", "media_left", "media_top", "overlay", "two_column"];

impl Layout {
    /// The layout's name, as a class and a configuration spell it.
    pub fn as_str(&self) -> &str {
        match self {
            Layout::Stack => "stack",
            Layout::MediaLeft => "media_left",
            Layout::MediaTop => "media_top",
            Layout::Overlay => "overlay",
            Layout::TwoColumn => "two_column",
            Layout::Plugin(name) => name,
        }
    }

    /// The layout named `name`: a kernel layout, else a plugin's (which
    /// need not be enabled, so a stored configuration keeps it); `None`
    /// for a name that is not a machine name.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "stack" => Layout::Stack,
            "media_left" => Layout::MediaLeft,
            "media_top" => Layout::MediaTop,
            "overlay" => Layout::Overlay,
            "two_column" => Layout::TwoColumn,
            other if crate::settings_schema::kind::is_machine_name(other) => {
                Layout::Plugin(other.to_string())
            }
            _ => return None,
        })
    }

    /// The plugin layout this names, when an enabled plugin declares it.
    pub fn plugin_layout(&self) -> Option<&'static super::plugin_defs::PluginLayout> {
        match self {
            Layout::Plugin(name) => super::plugin_defs::layout(name),
            _ => None,
        }
    }

    /// The layout's regions, in drawing order. A plugin layout no enabled
    /// plugin declares has `stack`'s.
    pub fn regions(&self) -> &'static [&'static str] {
        match self {
            Layout::Stack => &["body"],
            Layout::MediaLeft | Layout::MediaTop | Layout::Overlay => {
                &["media", "header", "body", "footer"]
            }
            Layout::TwoColumn => &["header", "body", "aside", "footer"],
            Layout::Plugin(_) => self
                .plugin_layout()
                .map_or(&["body"][..], |layout| layout.regions()),
        }
    }

    /// The part of the lens's width `region` is drawn in, and the viewport
    /// width in pixels from which it is; `None` where it is all of it. What
    /// `.lens-layout` in `static/css/base.css` lays out, which stacks every
    /// region up to 768 pixels. A plugin layout's regions count as all of
    /// it: its stylesheet, not the kernel, decides how they sit.
    pub(crate) fn column(&self, region: &str) -> Option<(u32, super::cell_width::Fraction)> {
        use super::cell_width::Fraction;
        const BESIDE_FROM: u32 = 769;
        let part = match (self, region) {
            (Layout::MediaLeft, "media") | (Layout::TwoColumn, "aside") => Fraction::new(1, 3),
            (Layout::MediaLeft, _) | (Layout::TwoColumn, "body") => Fraction::new(2, 3),
            _ => return None,
        };
        Some((BESIDE_FROM, part))
    }

    /// The region a field with none named goes in: `body`, or a plugin
    /// layout's first region when it has no `body`.
    pub fn default_region(&self) -> &'static str {
        match self.plugin_layout() {
            Some(layout) if !layout.regions().contains(&"body") => {
                layout.regions().first().copied().unwrap_or("body")
            }
            _ => "body",
        }
    }
}

impl Serialize for Layout {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Layout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Layout::from_name(&name)
            .ok_or_else(|| serde::de::Error::custom(format!("'{name}' is not a layout name")))
    }
}

/// Where a field's label goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelPosition {
    /// On its own line above the value.
    Above,
    /// Before the value, followed by a colon: today's item page.
    #[default]
    Inline,
    /// Not drawn.
    Hidden,
    /// Drawn for screen readers only.
    VisuallyHidden,
}

/// How a group of fields is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    /// A headed section.
    Section,
    /// A disclosure, open or closed.
    Details,
    /// One of several tabs. Drawn as a headed section until the `tabs`
    /// behaviour ships, which is how it reads without script.
    Tabs,
    /// One panel of an accordion. Drawn as a headed section until the
    /// `accordion` behaviour ships.
    Accordion,
}

/// One field of a lens configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensField {
    /// The field's machine name.
    pub field: String,
    /// The look that draws it; none means the field type's default look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<String>,
    /// The look's settings.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub settings: Map<String, Value>,
    /// Where its label goes.
    #[serde(default)]
    pub label: LabelPosition,
    /// The group it is drawn in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The layout region it is drawn in; none is `body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Which values it shows and how they are joined.
    #[serde(default, skip_serializing_if = "ValuesSetting::is_default")]
    pub values: ValuesSetting,
    /// Whether it is left out entirely (no wrapper, no label) when it has
    /// nothing to show. On by default.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub hide_empty: bool,
    /// A class from the look's declared classes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// Its label in the site's source language, instead of the field's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_text: Option<String>,
    /// Display strings in other languages, by language code, then key: the
    /// `label`, and any text setting of the look by its name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub translations: BTreeMap<String, BTreeMap<String, String>>,
}

impl LensField {
    /// An entry for `field`, drawn with `look` and `settings`, its label at
    /// `label`, every other setting at its default.
    pub fn new(
        field: &str,
        look: Option<&str>,
        settings: Map<String, Value>,
        label: LabelPosition,
    ) -> Self {
        Self {
            field: field.to_string(),
            look: look.map(str::to_string),
            settings,
            label,
            group: None,
            region: None,
            values: ValuesSetting::default(),
            hide_empty: true,
            class: None,
            label_text: None,
            translations: BTreeMap::new(),
        }
    }

    /// The entry drawn in `region`.
    pub fn in_region(mut self, region: &str) -> Self {
        self.region = Some(region.to_string());
        self
    }
}

/// One group of a lens configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensGroup {
    /// The group's name, which fields name.
    pub name: String,
    /// How it is drawn.
    #[serde(rename = "type")]
    pub kind: GroupKind,
    /// Its label in the site's source language.
    pub label: String,
    /// Its label in other languages, by language code.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub translations: BTreeMap<String, String>,
    /// A `section`'s heading level, relative to where the lens is drawn
    /// (2 is one level below it).
    #[serde(default = "default_heading_level")]
    pub heading_level: u8,
    /// Whether a `details` group starts open.
    #[serde(default)]
    pub open: bool,
    /// The layout region it is drawn in; none is `body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

fn default_heading_level() -> u8 {
    2
}

/// A lens configuration: the config entity `lens.<item_type>.<lens>`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensConfig {
    /// The layout.
    #[serde(default)]
    pub layout: Layout,
    /// The fields drawn, in order.
    #[serde(default)]
    pub fields: Vec<LensField>,
    /// The groups fields may be drawn in.
    #[serde(default)]
    pub groups: Vec<LensGroup>,
}

/// The configuration a lens is drawn with for one item type: the stored
/// one, or the default generated from the type's fields.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLens {
    /// The lens name.
    pub lens: String,
    /// The configuration.
    pub config: LensConfig,
    /// Whether it is the generated default. A generated `full` also draws
    /// the stored values no field declares (a field since removed from the
    /// type), after the declared ones, as the item page always has.
    pub generated: bool,
    /// The stored configuration's version (its `changed` time), 0 for a
    /// generated default.
    pub version: i64,
}

impl ResolvedLens {
    /// The configuration the kernel generates for `lens` on a type with
    /// `fields`, when none is stored (`docs/design/display.md`, section 3):
    ///
    /// - `full`: every field in the type's field order, each through the
    ///   look the item page drew it with, labels inline, in one `stack`;
    /// - `summary` (and any name a site builder added): the title linked,
    ///   the date, the author, the summary field or the body trimmed to 200
    ///   characters at a word boundary, a "Read more" link;
    /// - `card`: the first image field, the title linked, the summary
    ///   trimmed to 160 characters;
    /// - `compact`: the title linked;
    /// - `hero`: the first image as the background, the title and summary
    ///   over it;
    /// - `embed`: the title, the first image and the summary;
    /// - `feed`: the summary, then the body (an entry's content when the
    ///   feed asks for full content);
    /// - `search_result`: the title linked, the highlighted excerpt, the
    ///   type and the date.
    pub fn generated(lens: &str, fields: &[FieldDefinition]) -> Self {
        Self {
            lens: lens.to_string(),
            config: generated_config(lens, fields),
            generated: true,
            version: 0,
        }
    }
}

/// The names of a summary field, in the order one is preferred: what
/// content types declare for a hand written teaser.
pub const SUMMARY_FIELD_NAMES: &[&str] = &[
    "field_summary",
    "summary",
    "field_teaser",
    "field_description",
];

/// The names of a body field, in the order one is preferred (BL-21: the
/// field goes by two names).
pub const BODY_FIELD_NAMES: &[&str] = &["field_body", "body"];

/// The type's summary field: the first of [`SUMMARY_FIELD_NAMES`] it
/// declares as text.
pub fn summary_field(fields: &[FieldDefinition]) -> Option<&FieldDefinition> {
    SUMMARY_FIELD_NAMES.iter().find_map(|name| {
        fields.iter().find(|f| {
            f.field_name == *name
                && matches!(f.field_type, FieldType::Text { .. } | FieldType::TextLong)
        })
    })
}

/// The type's body: the first of [`BODY_FIELD_NAMES`] it declares as text,
/// else its first long text field.
pub fn body_field(fields: &[FieldDefinition]) -> Option<&FieldDefinition> {
    BODY_FIELD_NAMES
        .iter()
        .find_map(|name| {
            fields.iter().find(|f| {
                f.field_name == *name
                    && matches!(f.field_type, FieldType::Text { .. } | FieldType::TextLong)
            })
        })
        .or_else(|| {
            fields.iter().find(|f| {
                matches!(f.field_type, FieldType::TextLong)
                    && summary_field(fields).is_none_or(|s| s.field_name != f.field_name)
            })
        })
}

/// The type's first image field: the first Media or File field whose name says
/// it holds images, else its first Media or File field. The image looks draw only the
/// image files of whichever it is.
pub fn image_field(fields: &[FieldDefinition]) -> Option<&FieldDefinition> {
    let files = || {
        fields.iter().filter(|f| {
            crate::content::file_refs::is_file_field(f)
                || crate::content::media_field::is_media_field(f)
        })
    };
    files()
        .find(|f| {
            let name = f.field_name.to_ascii_lowercase();
            [
                "image",
                "photo",
                "picture",
                "cover",
                "hero",
                "thumbnail",
                "media",
            ]
            .iter()
            .any(|w| name.contains(w))
        })
        .or_else(|| files().next())
}

fn settings(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The summary entry: the summary field whole when the type has one and it
/// is filled in, else the body trimmed to `length` characters.
fn summary_entry(
    fields: &[FieldDefinition],
    length: u32,
    plain: bool,
    ellipsis: &str,
) -> Option<LensField> {
    let summary = summary_field(fields);
    let shown = body_field(fields).or(summary)?;
    let mut s = serde_json::json!({ "length": length, "plain": plain, "ellipsis": ellipsis });
    if let Some(summary) = summary
        && summary.field_name != shown.field_name
    {
        s["summary_field"] = Value::String(summary.field_name.clone());
    }
    Some(LensField::new(
        &shown.field_name,
        Some("text_summary_or_trimmed"),
        settings(s),
        LabelPosition::Hidden,
    ))
}

fn title_entry(heading_level: u8, link: bool) -> LensField {
    LensField::new(
        "title",
        Some("title"),
        settings(serde_json::json!({ "heading_level": heading_level, "link": link })),
        LabelPosition::Hidden,
    )
}

fn generated_config(lens: &str, fields: &[FieldDefinition]) -> LensConfig {
    let hidden = LabelPosition::Hidden;
    let mut out: Vec<LensField> = Vec::new();
    let mut layout = Layout::Stack;
    match lens {
        FULL => {
            out = fields
                .iter()
                .map(|f| {
                    match (
                        &f.field_type,
                        f.settings.get("image_style").and_then(Value::as_str),
                    ) {
                        // A RecordReference field's `settings.image_style` moves
                        // into its look ("Migrating field settings"): the look
                        // that drew it, now holding the style as its setting.
                        (FieldType::RecordReference(_), Some(style)) if !style.is_empty() => {
                            LensField::new(
                                &f.field_name,
                                Some("record_reference_template"),
                                settings(serde_json::json!({ "image_style": style })),
                                LabelPosition::Inline,
                            )
                        }
                        _ => LensField::new(&f.field_name, None, Map::new(), LabelPosition::Inline),
                    }
                })
                .collect();
        }
        CARD => {
            if let Some(image) = image_field(fields) {
                let mut entry = LensField::new(
                    &image.field_name,
                    Some("image"),
                    settings(serde_json::json!({ "link": "item" })),
                    hidden,
                );
                entry.values.first = Some(1);
                out.push(entry);
            }
            out.push(title_entry(2, true));
            out.extend(summary_entry(fields, 160, true, "…"));
        }
        COMPACT => {
            out.push(LensField::new(
                "title",
                Some("text_linked"),
                Map::new(),
                hidden,
            ));
        }
        HERO => {
            layout = Layout::Overlay;
            if let Some(image) = image_field(fields) {
                let mut entry = LensField::new(
                    &image.field_name,
                    Some("image_background"),
                    Map::new(),
                    hidden,
                )
                .in_region("media");
                entry.values.first = Some(1);
                out.push(entry);
            }
            out.push(title_entry(2, true).in_region("body"));
            out.extend(summary_entry(fields, 200, true, "…").map(|e| e.in_region("body")));
        }
        EMBED => {
            out.push(title_entry(2, true));
            if let Some(image) = image_field(fields) {
                let mut entry =
                    LensField::new(&image.field_name, Some("image"), Map::new(), hidden);
                entry.values.first = Some(1);
                out.push(entry);
            }
            out.extend(summary_entry(fields, 200, true, "…"));
        }
        FEED => {
            // The first field is the entry's summary; the rest are its
            // content, printed when the feed asks for full content.
            out.extend(summary_entry(fields, 300, true, "..."));
            if let Some(body) = body_field(fields) {
                out.push(LensField::new(
                    &body.field_name,
                    Some("text_formatted"),
                    Map::new(),
                    hidden,
                ));
            }
        }
        SEARCH_RESULT => {
            out.push(title_entry(2, true));
            out.push(LensField::new(
                "excerpt",
                Some("excerpt"),
                Map::new(),
                hidden,
            ));
            out.push(LensField::new(
                "type",
                Some("text_plain"),
                Map::new(),
                hidden,
            ));
            out.push(LensField::new(
                "created",
                Some("date"),
                settings(serde_json::json!({ "preset": "medium" })),
                hidden,
            ));
        }
        // `summary`, and any lens a site builder named: the summary default.
        _ => {
            out.push(title_entry(2, true));
            out.push(LensField::new(
                "created",
                Some("date"),
                settings(serde_json::json!({ "preset": "long" })),
                hidden,
            ));
            out.push(LensField::new("author", Some("author"), Map::new(), hidden));
            // Plain text, as both teasers it replaces were: a cut never
            // leaves a tag open and never carries a heading into a list.
            out.extend(summary_entry(fields, 200, true, "…"));
            out.push(LensField::new(
                "read_more",
                Some("read_more"),
                Map::new(),
                hidden,
            ));
        }
    }
    LensConfig {
        layout,
        fields: out,
        groups: Vec::new(),
    }
}

/// The settings schema's name for a field type, as `field` and `look`
/// settings name types (`text`, `text_long`, `file`, …).
// `File` is deprecated for new fields; its values are drawn for all of 1.x.
#[allow(deprecated)]
pub fn field_type_name(field_type: &FieldType) -> &'static str {
    match field_type {
        FieldType::Text { .. } => "text",
        FieldType::TextLong => "text_long",
        FieldType::Integer => "integer",
        FieldType::Float => "float",
        FieldType::Boolean => "boolean",
        FieldType::RecordReference(_) => "record_reference",
        FieldType::CategoryReference(_) => "category_reference",
        FieldType::File => "file",
        FieldType::Date => "date",
        FieldType::Email => "email",
        FieldType::Compound { .. } => "compound",
        FieldType::Blocks => "blocks",
        FieldType::PageBuilder => "page_builder",
        FieldType::Link => "link",
        FieldType::List => "list",
        FieldType::Telephone => "telephone",
        FieldType::DateTime => "datetime",
        FieldType::Media => "media",
        FieldType::Plugin { .. } => "plugin",
        _ => "other",
    }
}

/// One refusal of a lens configuration: where, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LensError {
    /// The key it concerns (`fields.2.look`), empty for the whole thing.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

impl std::fmt::Display for LensError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// The schema of one group entry, checked with the settings schema.
const GROUP_SCHEMA: &str = r#"
[[settings]]
name = "name"
type = "text"
max_length = 64

[[settings]]
name = "type"
type = "select"
options = [
  { value = "section", label = "Section" },
  { value = "details", label = "Details" },
  { value = "tabs", label = "Tabs" },
  { value = "accordion", label = "Accordion" },
]

[[settings]]
name = "label"
type = "text"
max_length = 200

[[settings]]
name = "heading_level"
type = "heading_level"
default = 2

[[settings]]
name = "open"
type = "boolean"
default = false
"#;

/// The schema of one field entry's look and label, checked with the
/// settings schema against the item type's fields and the look registry.
const FIELD_SCHEMA: &str = r#"
[[settings]]
name = "field"
type = "field"

[[settings]]
name = "look"
type = "look"

[[settings]]
name = "label"
type = "select"
default = "inline"
options = [
  { value = "above", label = "Above" },
  { value = "inline", label = "Inline" },
  { value = "hidden", label = "Hidden" },
  { value = "visually_hidden", label = "Visually hidden" },
]
"#;

static GROUP: std::sync::LazyLock<Option<SettingsSchema>> =
    std::sync::LazyLock::new(|| SettingsSchema::parse(GROUP_SCHEMA).ok());
static FIELD: std::sync::LazyLock<Option<SettingsSchema>> =
    std::sync::LazyLock::new(|| SettingsSchema::parse(FIELD_SCHEMA).ok());

/// Whether `name` is a well formed lens name: lowercase letters, digits and
/// underscores, starting with a letter, at most 64.
pub fn is_lens_name(name: &str) -> bool {
    name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Strict on write: every problem with `config` as the `lens` configuration
/// of a type with `fields`, all at once; empty when it may be saved.
///
/// Refused: a lens name that is not a kernel lens; a field the type does not
/// declare, or one listed twice; a look that does not exist or does not
/// draw the field's type; look settings its schema refuses; a group a field
/// names that is not declared; two groups of one name; a group entry its
/// schema refuses; a region the layout does not have.
pub fn validate(lens: &str, config: &LensConfig, fields: &[FieldDefinition]) -> Vec<LensError> {
    validate_beside(lens, config, fields, &BTreeSet::new())
}

/// [`validate`], where `config` may also name one of `coming`: the lenses an
/// import brings with it, which need not be stored yet.
pub fn validate_beside(
    lens: &str,
    config: &LensConfig,
    fields: &[FieldDefinition],
    coming: &BTreeSet<String>,
) -> Vec<LensError> {
    let mut errors = Vec::new();
    let mut fail = |path: String, message: String| errors.push(LensError { path, message });
    if !is_lens_name(lens) {
        fail(
            String::new(),
            format!(
                "'{lens}' is not a lens name: lowercase letters, digits and underscores, starting with a letter"
            ),
        );
    }
    if config.fields.len() > MAX_FIELDS {
        fail(
            "fields".into(),
            format!("at most {MAX_FIELDS} fields may be listed"),
        );
    }
    if config.groups.len() > MAX_GROUPS {
        fail(
            "groups".into(),
            format!("at most {MAX_GROUPS} groups may be declared"),
        );
    }
    let regions = config.layout.regions();
    if let Layout::Plugin(name) = &config.layout
        && config.layout.plugin_layout().is_none()
    {
        fail(
            "layout".into(),
            format!("no enabled plugin declares the layout '{name}'"),
        );
    }
    let mut item_fields: Vec<ItemField> = fields
        .iter()
        .map(|f| ItemField {
            name: f.field_name.clone(),
            field_type: field_type_name(&f.field_type).to_string(),
        })
        .collect();
    for (pseudo, type_name) in PSEUDO_FIELDS {
        if pseudo_type(pseudo, fields).is_some() {
            item_fields.push(ItemField {
                name: (*pseudo).to_string(),
                field_type: (*type_name).to_string(),
            });
        }
    }
    let look_types = looks::accepted_types();
    let mut lens_names = lens_names();
    lens_names.extend(coming.iter().cloned());

    let mut group_names = HashSet::new();
    for (i, group) in config.groups.iter().enumerate() {
        let path = format!("groups.{i}");
        if !group_names.insert(group.name.as_str()) {
            fail(
                format!("{path}.name"),
                format!("group '{}' is declared twice", group.name),
            );
        }
        if let Some(schema) = GROUP.as_ref() {
            let value = serde_json::json!({
                "name": group.name,
                "type": group_kind_name(group.kind),
                "label": group.label,
                "heading_level": group.heading_level,
                "open": group.open,
            });
            if let Err(problems) = schema.validate(&value, &ValidationContext::default()) {
                for problem in problems {
                    fail(format!("{path}.{}", problem.path), problem.message);
                }
            }
        }
        if group.label.trim().is_empty() {
            fail(format!("{path}.label"), "is required".into());
        }
        if !is_lens_name(&group.name) {
            fail(
                format!("{path}.name"),
                "must be lowercase letters, digits and underscores".into(),
            );
        }
        if let Some(region) = &group.region
            && !regions.contains(&region.as_str())
        {
            fail(
                format!("{path}.region"),
                format!(
                    "layout '{}' has no region '{region}'",
                    config.layout.as_str()
                ),
            );
        }
    }

    let mut seen = HashSet::new();
    for (i, entry) in config.fields.iter().enumerate() {
        let path = format!("fields.{i}");
        let definition = fields.iter().find(|f| f.field_name == entry.field);
        // A field may be shown twice, each time through a different look
        // (the `feed` lens's summary and content are both the body); never
        // twice the same way.
        let look = entry.look.clone().unwrap_or_else(|| {
            definition
                .map(|d| super::looks::default_look(lens, &d.field_type).to_string())
                .unwrap_or_default()
        });
        if !seen.insert((entry.field.clone(), look)) {
            fail(
                format!("{path}.field"),
                format!("field '{}' is listed twice", entry.field),
            );
        }
        let pseudo = pseudo_type(&entry.field, fields);
        let field_type = definition
            .map(|d| field_type_name(&d.field_type))
            .or(pseudo);
        if let Some(schema) = FIELD.as_ref() {
            let ctx = ValidationContext {
                item_fields: Some(&item_fields),
                field_type,
                looks: Some(&look_types),
                lenses: Some(&lens_names),
                ..ValidationContext::default()
            };
            let mut value = serde_json::json!({
                "field": entry.field,
                "label": label_name(entry.label),
            });
            if let Some(look) = &entry.look {
                value["look"] = Value::String(look.clone());
            }
            if let Err(problems) = schema.validate(&value, &ctx) {
                for problem in problems {
                    fail(format!("{path}.{}", problem.path), problem.message);
                }
            }
        }
        let look_name = match (&entry.look, definition) {
            (Some(look), _) => Some(look.clone()),
            (None, Some(def)) => Some(looks::default_look(lens, &def.field_type).to_string()),
            (None, None) => pseudo.and_then(pseudo_default_look).map(str::to_string),
        };
        match look_name.as_deref().and_then(looks::find) {
            Some(look) => {
                let ctx = ValidationContext {
                    lenses: Some(&lens_names),
                    item_fields: Some(&item_fields),
                    ..ValidationContext::default()
                };
                if let Some(class) = &entry.class
                    && !look.classes().iter().any(|c| c == class)
                {
                    fail(
                        format!("{path}.class"),
                        format!(
                            "look '{}' declares no class '{class}'{}",
                            look.name(),
                            if look.classes().is_empty() {
                                String::new()
                            } else {
                                format!("; it declares {}", look.classes().join(", "))
                            }
                        ),
                    );
                }
                if look.name() == "date_custom"
                    && let Some(pattern) = entry.settings.get("pattern").and_then(Value::as_str)
                    && !super::format::valid_pattern(pattern)
                {
                    fail(
                        format!("{path}.settings.pattern"),
                        format!(
                            "a letter outside a date token; the tokens are {}",
                            super::format::DATE_TOKENS.join(", ")
                        ),
                    );
                }
                for (language, strings) in &entry.translations {
                    for key in strings.keys() {
                        let text_setting = look.schema().setting(key).is_some_and(|s| {
                            matches!(s.kind, crate::settings_schema::FieldKind::Text { .. })
                        });
                        if key != "label" && !text_setting {
                            fail(
                                format!("{path}.translations.{language}.{key}"),
                                "only the label and the look's text settings are translated".into(),
                            );
                        }
                    }
                    // A translated setting is held to the same rules as the
                    // setting it replaces.
                    let mut translated = entry.settings.clone();
                    for (key, text) in strings {
                        if key != "label" {
                            translated.insert(key.clone(), Value::String(text.clone()));
                        }
                    }
                    if let Err(problems) = look.schema().validate(&Value::Object(translated), &ctx)
                    {
                        for problem in problems {
                            if strings.contains_key(&problem.path) {
                                fail(
                                    format!("{path}.translations.{language}.{}", problem.path),
                                    problem.message,
                                );
                            }
                        }
                    }
                    if strings
                        .get("label")
                        .is_some_and(|l| l.chars().count() > MAX_LABEL)
                    {
                        fail(
                            format!("{path}.translations.{language}.label"),
                            format!("at most {MAX_LABEL} characters"),
                        );
                    }
                }
                if let Err(problems) = look
                    .schema()
                    .validate(&Value::Object(entry.settings.clone()), &ctx)
                {
                    for problem in problems {
                        fail(format!("{path}.settings.{}", problem.path), problem.message);
                    }
                }
            }
            None if !entry.settings.is_empty() => fail(
                format!("{path}.settings"),
                "settings need a look that declares them".into(),
            ),
            None => {}
        }
        if entry.values.first == Some(0) {
            fail(format!("{path}.values.first"), "must be at least 1".into());
        }
        if entry
            .values
            .separator
            .as_ref()
            .is_some_and(|s| s.chars().count() > 16)
        {
            fail(
                format!("{path}.values.separator"),
                "at most 16 characters".into(),
            );
        }
        if entry
            .label_text
            .as_ref()
            .is_some_and(|s| s.chars().count() > MAX_LABEL)
        {
            fail(
                format!("{path}.label_text"),
                format!("at most {MAX_LABEL} characters"),
            );
        }
        if let Some(group) = &entry.group
            && !group_names.contains(group.as_str())
        {
            fail(
                format!("{path}.group"),
                format!("there is no group '{group}'"),
            );
        }
        if let Some(region) = &entry.region
            && !regions.contains(&region.as_str())
        {
            fail(
                format!("{path}.region"),
                format!(
                    "layout '{}' has no region '{region}'",
                    config.layout.as_str()
                ),
            );
        }
    }
    errors
}

/// The look a pseudo field of type `type_name` is drawn with when its entry
/// names none.
pub fn pseudo_default_look(type_name: &str) -> Option<&'static str> {
    Some(match type_name {
        "title" => "title",
        "date" => "date",
        "author" => "author",
        "type" => "text_plain",
        "read_more" => "read_more",
        "excerpt" => "excerpt",
        _ => return None,
    })
}

fn group_kind_name(kind: GroupKind) -> &'static str {
    match kind {
        GroupKind::Section => "section",
        GroupKind::Details => "details",
        GroupKind::Tabs => "tabs",
        GroupKind::Accordion => "accordion",
    }
}

fn label_name(label: LabelPosition) -> &'static str {
    match label {
        LabelPosition::Above => "above",
        LabelPosition::Inline => "inline",
        LabelPosition::Hidden => "hidden",
        LabelPosition::VisuallyHidden => "visually_hidden",
    }
}

/// Lenient on read: the configuration a stored one gives, never an error.
///
/// An entry naming a field the type no longer declares is dropped, a look
/// that is gone or no longer draws the field's type is read as the type's
/// default look, settings outside a look's schema are read leniently by it,
/// and a group or region that is not there is read as none; each is logged,
/// naming the lens. What remains is drawn.
pub fn read_lenient(
    item_type: &str,
    lens: &str,
    mut config: LensConfig,
    fields: &[FieldDefinition],
) -> LensConfig {
    let owner = format!("lens.{item_type}.{lens}");
    if let Layout::Plugin(name) = &config.layout
        && config.layout.plugin_layout().is_none()
    {
        super::plugin_defs::warn_once(
            &format!("layout:{owner}:{name}"),
            &format!(
                "lens {owner} names the layout '{name}', which no enabled plugin declares; drawn as stack"
            ),
        );
        config.layout = Layout::Stack;
    }
    let groups: HashSet<String> = config.groups.iter().map(|g| g.name.clone()).collect();
    let regions = config.layout.regions();
    config.fields.retain(|entry| {
        let known = fields.iter().any(|f| f.field_name == entry.field)
            || pseudo_type(&entry.field, fields).is_some();
        if !known {
            tracing::warn!(lens = %owner, field = %entry.field, "lens names a field the type no longer has; left out");
        }
        known
    });
    for entry in &mut config.fields {
        let type_name = match fields.iter().find(|f| f.field_name == entry.field) {
            Some(def) => field_type_name(&def.field_type),
            None => match pseudo_type(&entry.field, fields) {
                Some(t) => t,
                None => continue,
            },
        };
        if let Some(look) = &entry.look
            && !looks::find(look).is_some_and(|l| l.accepts_name(type_name))
        {
            super::plugin_defs::warn_once(
                &format!("look:{owner}:{}:{look}", entry.field),
                &format!(
                    "lens {owner}, field {}, names the look '{look}', which is missing, disabled or cannot draw the field; its default look is used",
                    entry.field
                ),
            );
            entry.look = None;
            entry.settings = Map::new();
        }
        if let Some(class) = &entry.class
            && !entry
                .look
                .as_deref()
                .and_then(looks::find)
                .is_some_and(|l| l.classes().iter().any(|c| c == class))
        {
            entry.class = None;
        }
        if entry.group.as_ref().is_some_and(|g| !groups.contains(g)) {
            tracing::warn!(lens = %owner, field = %entry.field, "lens names a group it does not declare; drawn without it");
            entry.group = None;
        }
        if entry
            .region
            .as_ref()
            .is_some_and(|r| !regions.contains(&r.as_str()))
        {
            entry.region = None;
        }
    }
    for group in &mut config.groups {
        if group
            .region
            .as_ref()
            .is_some_and(|r| !regions.contains(&r.as_str()))
        {
            group.region = None;
        }
        group.heading_level = group.heading_level.clamp(2, 6);
    }
    // As validation keys it: a field listed again through another look
    // stays (the `feed` lens's summary and content are both the body); the
    // same field the same way again is left out.
    let mut seen = HashSet::new();
    config.fields.retain(|entry| {
        let look = entry.look.clone().unwrap_or_else(|| {
            fields
                .iter()
                .find(|f| f.field_name == entry.field)
                .map(|d| looks::default_look(lens, &d.field_type).to_string())
                .unwrap_or_default()
        });
        seen.insert((entry.field.clone(), look))
    });
    config
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x.
#[allow(deprecated)]
mod tests {
    use super::*;

    fn fields() -> Vec<FieldDefinition> {
        vec![
            FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
            FieldDefinition::new("field_photo", FieldType::File).label("Photo"),
            FieldDefinition::new("field_related", FieldType::RecordReference("page".into()))
                .label("Related"),
        ]
    }

    /// Every layout but `stack` draws wrappers, and the stock stylesheet
    /// lays each out, so choosing one changes what the page looks like.
    #[test]
    fn the_stock_stylesheet_lays_out_every_layout_and_region() {
        let css = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../static/css/base.css"),
        )
        .unwrap();
        for layout in [
            Layout::MediaLeft,
            Layout::MediaTop,
            Layout::Overlay,
            Layout::TwoColumn,
        ] {
            let name = serde_json::to_value(&layout).unwrap();
            let name = name.as_str().unwrap();
            assert!(css.contains(&format!(".lens-layout--{name} {{")), "{name}");
            for region in layout.regions() {
                assert!(
                    css.contains(&format!(".lens-region--{region} {{")),
                    "{name}: {region}"
                );
            }
        }
    }

    #[test]
    fn the_schemas_parse() {
        SettingsSchema::parse(GROUP_SCHEMA).expect("the group schema parses");
        SettingsSchema::parse(FIELD_SCHEMA).expect("the field schema parses");
    }

    #[test]
    fn the_generated_default_is_valid() {
        let lens = ResolvedLens::generated(FULL, &fields());
        assert!(validate(FULL, &lens.config, &fields()).is_empty());
        let order: Vec<&str> = lens
            .config
            .fields
            .iter()
            .map(|f| f.field.as_str())
            .collect();
        assert_eq!(order, ["field_body", "field_photo", "field_related"]);
    }

    #[test]
    fn a_configuration_round_trips_through_yaml_shaped_json() {
        let config: LensConfig = serde_json::from_value(serde_json::json!({
            "layout": "two_column",
            "fields": [
                { "field": "field_photo", "look": "file_link", "region": "aside" },
                { "field": "field_body", "label": "hidden", "group": "more" },
                { "field": "field_related", "look": "reference_lens", "settings": { "lens": "full" } }
            ],
            "groups": [
                { "name": "more", "type": "details", "label": "More", "translations": { "it": "Altro" } }
            ]
        }))
        .unwrap();
        assert!(
            validate(FULL, &config, &fields()).is_empty(),
            "{:?}",
            validate(FULL, &config, &fields())
        );
        let back: LensConfig =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(back, config);
    }

    #[test]
    fn every_refusal_is_named() {
        let config: LensConfig = serde_json::from_value(serde_json::json!({
            "layout": "stack",
            "fields": [
                { "field": "field_gone" },
                { "field": "field_body", "look": "file_link" },
                { "field": "field_photo", "look": "file_link", "settings": { "size": 3 } },
                { "field": "field_photo" },
                { "field": "field_related", "group": "nope", "region": "aside" },
            ],
            "groups": [
                { "name": "a", "type": "section", "label": "" },
                { "name": "a", "type": "details", "label": "Again" },
            ]
        }))
        .unwrap();
        let errors: Vec<String> = validate("Not A Lens", &config, &fields())
            .iter()
            .map(ToString::to_string)
            .collect();
        let has = |needle: &str| errors.iter().any(|e| e.contains(needle));
        assert!(has("is not a lens name"), "{errors:?}");
        assert!(has("fields.0.field"), "{errors:?}");
        assert!(has("fields.1.look"), "{errors:?}");
        assert!(has("fields.2.settings.size"), "{errors:?}");
        assert!(has("field 'field_photo' is listed twice"), "{errors:?}");
        assert!(has("there is no group 'nope'"), "{errors:?}");
        assert!(has("has no region 'aside'"), "{errors:?}");
        assert!(has("group 'a' is declared twice"), "{errors:?}");
        assert!(has("groups.0.label"), "{errors:?}");
    }

    #[test]
    fn an_unknown_key_is_refused_by_the_reader() {
        let refused = serde_json::from_value::<LensConfig>(serde_json::json!({
            "fields": [{ "field": "field_body", "colour": "red" }]
        }));
        assert!(refused.is_err());
    }

    #[test]
    fn a_stale_configuration_reads_leniently() {
        let config: LensConfig = serde_json::from_value(serde_json::json!({
            "fields": [
                { "field": "field_gone" },
                { "field": "field_body", "look": "file_link", "group": "gone" },
                { "field": "field_body" },
            ]
        }))
        .unwrap();
        let read = read_lenient("page", FULL, config, &fields());
        assert_eq!(read.fields.len(), 1);
        assert_eq!(read.fields[0].look, None);
        assert_eq!(read.fields[0].group, None);
    }

    /// A saved lens naming a look that is not there draws with the default
    /// look on every read, and says so once per server.
    #[test]
    fn a_missing_look_is_logged_once() {
        let look = format!("gone_{}", uuid::Uuid::new_v4().simple());
        let config: LensConfig = serde_json::from_value(serde_json::json!({
            "fields": [{ "field": "field_body", "look": look }]
        }))
        .unwrap();
        let ((), log) = crate::test_log::capture_logs(tracing::Level::WARN, || {
            for _ in 0..3 {
                let read = read_lenient("page", FULL, config.clone(), &fields());
                assert_eq!(read.fields[0].look, None);
            }
        });
        assert_eq!(
            log.lines()
                .filter(|line| line.contains(look.as_str()))
                .count(),
            1,
            "{log}"
        );
    }

    /// A saved lens showing one field through two looks keeps both when it
    /// is read back, as validation accepted it: the saved `feed` keeps its
    /// summary and its content.
    #[test]
    fn a_saved_field_under_two_looks_reads_back_whole() {
        let generated = generated_config(FEED, &blog());
        assert_eq!(generated.fields.len(), 2, "{:?}", generated.fields);
        assert!(validate(FEED, &generated, &blog()).is_empty());
        let read = read_lenient("blog", FEED, generated.clone(), &blog());
        assert_eq!(read.fields, generated.fields);
    }

    fn blog() -> Vec<FieldDefinition> {
        vec![
            FieldDefinition::new("field_body", FieldType::TextLong).label("Body"),
            FieldDefinition::new("field_summary", FieldType::Text { max_length: None })
                .label("Summary"),
            FieldDefinition::new("field_image", FieldType::File).label("Image"),
            FieldDefinition::new("field_tags", FieldType::CategoryReference("tags".into()))
                .label("Tags"),
        ]
    }

    fn plan_of(lens: &str, fields: &[FieldDefinition]) -> Vec<(String, Option<String>)> {
        ResolvedLens::generated(lens, fields)
            .config
            .fields
            .iter()
            .map(|f| (f.field.clone(), f.look.clone()))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        expected
            .iter()
            .map(|(f, l)| ((*f).to_string(), Some((*l).to_string())))
            .collect()
    }

    /// Every core lens works with no configuration: each generated default
    /// is valid for a typical type, and draws what section 3 lists.
    #[test]
    fn every_core_lens_generates_a_valid_default() {
        let fields = blog();
        for lens in KERNEL_LENSES {
            let resolved = ResolvedLens::generated(lens, &fields);
            assert!(resolved.generated, "{lens}");
            let errors = validate(lens, &resolved.config, &fields);
            assert!(errors.is_empty(), "{lens}: {errors:?}");
        }
        assert_eq!(
            plan_of(SUMMARY, &fields),
            pairs(&[
                ("title", "title"),
                ("created", "date"),
                ("author", "author"),
                ("field_body", "text_summary_or_trimmed"),
                ("read_more", "read_more"),
            ])
        );
        assert_eq!(
            plan_of(CARD, &fields),
            pairs(&[
                ("field_image", "image"),
                ("title", "title"),
                ("field_body", "text_summary_or_trimmed"),
            ])
        );
        assert_eq!(
            plan_of(COMPACT, &fields),
            pairs(&[("title", "text_linked")])
        );
        assert_eq!(
            plan_of(FEED, &fields),
            pairs(&[
                ("field_body", "text_summary_or_trimmed"),
                ("field_body", "text_formatted")
            ])
        );
        assert_eq!(
            plan_of(SEARCH_RESULT, &fields),
            pairs(&[
                ("title", "title"),
                ("excerpt", "excerpt"),
                ("type", "text_plain"),
                ("created", "date"),
            ])
        );
        let hero = ResolvedLens::generated(HERO, &fields);
        assert_eq!(hero.config.layout, Layout::Overlay);
        assert_eq!(
            hero.config.fields[0].look.as_deref(),
            Some("image_background")
        );
        let embed = plan_of(EMBED, &fields);
        assert!(embed.iter().any(|(f, _)| f == "field_image"), "{embed:?}");
        // The summary field, when the type has one, is read before the body.
        let summary = &ResolvedLens::generated(SUMMARY, &fields).config.fields[3];
        assert_eq!(
            summary.settings.get("summary_field"),
            Some(&Value::from("field_summary"))
        );
    }

    /// A type with no body, image or summary still gets a teaser: its title.
    #[test]
    fn a_bare_type_still_gets_every_lens() {
        let fields: Vec<FieldDefinition> = Vec::new();
        for lens in KERNEL_LENSES {
            let resolved = ResolvedLens::generated(lens, &fields);
            assert!(
                validate(lens, &resolved.config, &fields).is_empty(),
                "{lens}"
            );
        }
        assert_eq!(plan_of(CARD, &fields), pairs(&[("title", "title")]));
    }

    /// A RecordReference field's `settings.image_style` moves into its look
    /// in the generated `full` ("Migrating field settings").
    #[test]
    fn a_reference_image_style_moves_into_its_look() {
        let mut related =
            FieldDefinition::new("field_related", FieldType::RecordReference("page".into()));
        related.settings = serde_json::json!({ "image_style": "thumbnail" });
        let fields = vec![
            related,
            FieldDefinition::new("field_other", FieldType::RecordReference("page".into())),
        ];
        let resolved = ResolvedLens::generated(FULL, &fields);
        assert!(validate(FULL, &resolved.config, &fields).is_empty());
        let moved = &resolved.config.fields[0];
        assert_eq!(moved.look.as_deref(), Some("record_reference_template"));
        assert_eq!(
            moved.settings.get("image_style"),
            Some(&Value::from("thumbnail"))
        );
        assert_eq!(resolved.config.fields[1].look, None, "no style, no change");
    }
}
