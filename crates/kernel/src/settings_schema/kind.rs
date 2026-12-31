//! The setting kinds, one setting's definition, and how a definition is read
//! from TOML.
//!
//! The kinds the page builder had (`text`, `rich_text`, `number`,
//! `heading_level`, `url`, `image`, `link`, `select`, `boolean`, `list`,
//! `reference`) are here unchanged in name, keys and serialized shape: a
//! `<name>.component.toml` file parses exactly as it did when they lived in
//! `content::page_builder_components::schema`. The display layer's kinds
//! (`docs/design/display.md`, "1. Settings schema, one mechanism") are added
//! beside them and offered to display settings only ([`Surface`]): the page
//! builder editor has no control for them, so a component file naming one is
//! refused as it always was.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// One option of a `select` field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOption {
    /// The stored value.
    pub value: String,
    /// What the editor shows. Defaults to the value.
    #[serde(default)]
    pub label: Option<String>,
    /// The CSS class this option adds to the component's `variant_classes`.
    /// Must be one of the component's declared `classes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
}

/// What a reference field points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceTarget {
    /// A content item, by its UUID.
    Item,
    /// A gather query, by its query id; the template receives its first page.
    Gather,
}

/// A setting's type, with the limits that belong to that type.
///
/// The first eleven kinds are the page builder's. The rest are the display
/// layer's and are read only where [`Surface::Display`] is given.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FieldKind {
    /// Plain text. `multiline` makes it a textarea in the editor.
    Text {
        /// Most characters allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
        /// Fewest characters allowed in a non empty value.
        #[serde(skip_serializing_if = "Option::is_none")]
        min_length: Option<usize>,
        /// A textarea rather than a single line.
        multiline: bool,
    },
    /// Markdown, rendered and sanitized by the kernel. The template receives
    /// the source as `<name>` and the sanitized HTML as `<name>_html`.
    RichText {
        /// Most characters of Markdown source allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
        /// The smallest heading level the HTML may contain (default 2: the
        /// page template owns the level one heading).
        min_heading: u8,
    },
    /// A number, optionally an integer, within optional bounds.
    Number {
        /// Smallest value allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        /// Largest value allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        /// Whole numbers only.
        integer: bool,
    },
    /// A heading level, 2 to 6: the page template owns level 1.
    HeadingLevel,
    /// A URL: relative, or `http`, `https`, `mailto` or `tel`.
    Url,
    /// An image from the media library: `{ src, alt, decorative }`. Alt text
    /// is required unless `decorative` is true.
    Image {
        /// Most characters of alt text allowed.
        alt_max_length: usize,
    },
    /// A link: `{ url, label, new_tab }`. A link with a URL needs a label.
    Link {
        /// Most characters of label allowed.
        label_max_length: usize,
    },
    /// One of a declared list of values.
    Select {
        /// The allowed values, in the order the editor offers them.
        options: Vec<SelectOption>,
    },
    /// True or false.
    Boolean,
    /// A repeatable list of objects, each with the sub fields declared here.
    List {
        /// The fields of one entry.
        fields: Vec<FieldDefinition>,
        /// Fewest entries allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        min_items: Option<usize>,
        /// Most entries allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        max_items: Option<usize>,
        /// The values a new entry starts with in the editor.
        #[serde(skip_serializing_if = "Option::is_none")]
        default_item: Option<serde_json::Value>,
    },
    /// A reference to a content item or a gather listing.
    Reference {
        /// What it refers to.
        target: ReferenceTarget,
        /// For a gather, the most rows the template receives (default 10).
        limit: u32,
        /// For an item, the content type the editor searches.
        #[serde(skip_serializing_if = "Option::is_none")]
        item_type: Option<String>,
        /// For an item, the lens it is drawn through for the template's
        /// `rendered` (`summary` when absent), unless the component's own
        /// `lens` field picks another.
        #[serde(skip_serializing_if = "Option::is_none")]
        lens: Option<String>,
    },
    /// A whole number within optional bounds, on a step from `min` (or 0).
    /// `number { integer = true }` means the same with `step = 1`.
    Integer {
        /// Smallest value allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        min: Option<i64>,
        /// Largest value allowed.
        #[serde(skip_serializing_if = "Option::is_none")]
        max: Option<i64>,
        /// The value is `min` (or 0) plus a multiple of this; at least 1.
        step: i64,
    },
    /// A length of time in milliseconds, stored as an integer and shown and
    /// entered in seconds.
    Duration {
        /// Fewest milliseconds allowed.
        min: u64,
        /// Most milliseconds allowed.
        max: u64,
    },
    /// A token of the gap scale (`none`, `xs`, `sm`, `md`, `lg`, `xl`),
    /// never a length.
    Spacing,
    /// One of the fixed aspect ratios ([`crate::theme::tokens::ASPECT_RATIOS`]).
    AspectRatio,
    /// A colour token name of the active theme's palette, never a colour.
    Color,
    /// A field machine name of the row's item type, of one of `types` (any
    /// type when `types` is empty).
    Field {
        /// The field types accepted, as the content type names them.
        types: Vec<String>,
    },
    /// A lens, by name.
    Lens,
    /// A look, by name; it must accept the field's type.
    Look,
    /// An image set, by name.
    ImageSet,
    /// One email address, checked with the parser the kernel uses for an
    /// account's email. Offered to plugin settings only.
    Email,
    /// A value never shown once stored: the form says only whether one is
    /// set. Offered to plugin settings only.
    Secret {
        /// Most characters allowed.
        max_length: usize,
    },
    /// A value per breakpoint: `{ base, sm, md, lg, xl }`, `base` required,
    /// each a value of `of`.
    Responsive {
        /// The kind of each breakpoint's value.
        of: Box<FieldKind>,
    },
}

impl FieldKind {
    /// The `type` name the file uses for this kind.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::RichText { .. } => "rich_text",
            Self::Number { .. } => "number",
            Self::HeadingLevel => "heading_level",
            Self::Url => "url",
            Self::Image { .. } => "image",
            Self::Link { .. } => "link",
            Self::Select { .. } => "select",
            Self::Boolean => "boolean",
            Self::List { .. } => "list",
            Self::Reference { .. } => "reference",
            Self::Integer { .. } => "integer",
            Self::Duration { .. } => "duration",
            Self::Spacing => "spacing",
            Self::AspectRatio => "aspect_ratio",
            Self::Color => "color",
            Self::Field { .. } => "field",
            Self::Lens => "lens",
            Self::Look => "look",
            Self::ImageSet => "image_set",
            Self::Email => "email",
            Self::Secret { .. } => "secret",
            Self::Responsive { .. } => "responsive",
        }
    }

    /// Whether the value is a number (`number`, `integer`, `duration`), the
    /// kinds `min_le_max` compares.
    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Number { .. } | Self::Integer { .. } | Self::Duration { .. }
        )
    }
}

/// One field of a component, or of a list entry: one setting of a schema.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldDefinition {
    /// The prop name the value is stored under.
    pub name: String,
    /// What the editor shows. `None` lets the editor use the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Help text shown under the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// A save without a value is refused.
    pub required: bool,
    /// The value a new component starts with in the editor. Not applied at
    /// render: a template gives an absent value its own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    /// Accepted and validated, not offered in the editor.
    pub hidden: bool,
    /// Why the field is kept, if it is only kept so stored pages validate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deprecated: Option<String>,
    /// A plugin setting kept out of the main list: the form draws every
    /// advanced setting in one closed "Advanced settings" group after the
    /// rest. Plugin settings only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub advanced: bool,
    /// A plugin setting's group label: settings sharing one are drawn in one
    /// fieldset with that legend. Plugin settings only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// A `url` or `image` field that is only decoration: it needs no alt text
    /// and renders with `alt=""` (WCAG 1.1.1), because what it decorates names
    /// it in text beside it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub decorative: bool,
    /// The type and its limits.
    #[serde(flatten)]
    pub kind: FieldKind,
}

/// Which file is being read: which kinds it may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// A page builder component or page root file: the page builder's
    /// eleven kinds only, as before the display layer, so the editor has a
    /// control for every field.
    PageBuilder,
    /// A display definition (spread, look, lens): every kind.
    Display,
    /// A plugin's `[config.settings.<name>]` table in its manifest: `text`,
    /// `integer`, `number`, `boolean`, `select`, `url`, `duration`, `email`
    /// and `secret`.
    PluginSettings,
}

/// The kinds every surface reads, in the page builder's error message order.
const PAGE_BUILDER_KINDS: &[&str] = &[
    "text",
    "rich_text",
    "number",
    "heading_level",
    "url",
    "image",
    "link",
    "select",
    "boolean",
    "list",
    "reference",
];

/// The kinds only display definitions read.
const DISPLAY_KINDS: &[&str] = &[
    "integer",
    "duration",
    "spacing",
    "aspect_ratio",
    "color",
    "field",
    "lens",
    "look",
    "image_set",
    "responsive",
];

/// The kinds a plugin setting may use.
const PLUGIN_KINDS: &[&str] = &[
    "text", "integer", "number", "boolean", "select", "url", "duration", "email", "secret",
];

/// Default most characters of a `secret` setting.
pub const DEFAULT_SECRET_MAX_LENGTH: usize = 512;

/// The kinds a `responsive` setting may hold per breakpoint: single values,
/// not objects or lists.
const RESPONSIVE_INNER_KINDS: &[&str] = &[
    "text",
    "number",
    "integer",
    "duration",
    "heading_level",
    "select",
    "boolean",
    "spacing",
    "aspect_ratio",
    "color",
    "url",
    "field",
    "lens",
    "look",
    "image_set",
];

/// Every key any field type takes; which ones a type accepts is checked in
/// when the field is checked, so a key the type does not use is an error too.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawField {
    /// The setting's name.
    pub name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    help: Option<String>,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: Option<toml::Value>,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    deprecated: Option<String>,
    #[serde(default)]
    advanced: Option<bool>,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    decorative: Option<bool>,
    // text, rich_text
    #[serde(default)]
    max_length: Option<usize>,
    #[serde(default)]
    min_length: Option<usize>,
    #[serde(default)]
    multiline: Option<bool>,
    #[serde(default)]
    min_heading: Option<u8>,
    // number, integer, duration
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    integer: Option<bool>,
    #[serde(default)]
    step: Option<i64>,
    // image, link
    #[serde(default)]
    alt_max_length: Option<usize>,
    #[serde(default)]
    label_max_length: Option<usize>,
    // select
    #[serde(default)]
    options: Option<Vec<SelectOption>>,
    // list
    #[serde(default)]
    fields: Option<Vec<RawField>>,
    #[serde(default)]
    min_items: Option<usize>,
    #[serde(default)]
    max_items: Option<usize>,
    #[serde(default)]
    default_item: Option<toml::Value>,
    // reference
    #[serde(default)]
    target: Option<ReferenceTarget>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    item_type: Option<String>,
    #[serde(default)]
    lens: Option<String>,
    // field
    #[serde(default)]
    types: Option<Vec<String>>,
    // responsive
    #[serde(default)]
    of: Option<String>,
}

/// Default most characters of image alt text.
pub const DEFAULT_ALT_MAX_LENGTH: usize = 250;
/// Default most characters of a link label.
pub const DEFAULT_LABEL_MAX_LENGTH: usize = 120;
/// Default rows a gather reference hands its template.
pub const DEFAULT_GATHER_LIMIT: u32 = 10;
/// Most rows a gather reference may ask for.
pub const MAX_GATHER_LIMIT: u32 = 50;
/// The longest `duration` a setting may declare or hold: one day, in
/// milliseconds.
pub const MAX_DURATION_MS: u64 = 86_400_000;

impl RawField {
    /// The keys this field set, other than the ones every field may set.
    fn set_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        let mut note = |set: bool, key: &'static str| {
            if set {
                keys.push(key);
            }
        };
        note(self.decorative.is_some(), "decorative");
        note(self.max_length.is_some(), "max_length");
        note(self.min_length.is_some(), "min_length");
        note(self.multiline.is_some(), "multiline");
        note(self.min_heading.is_some(), "min_heading");
        note(self.min.is_some(), "min");
        note(self.max.is_some(), "max");
        note(self.integer.is_some(), "integer");
        note(self.step.is_some(), "step");
        note(self.alt_max_length.is_some(), "alt_max_length");
        note(self.label_max_length.is_some(), "label_max_length");
        note(self.options.is_some(), "options");
        note(self.fields.is_some(), "fields");
        note(self.min_items.is_some(), "min_items");
        note(self.max_items.is_some(), "max_items");
        note(self.default_item.is_some(), "default_item");
        note(self.target.is_some(), "target");
        note(self.limit.is_some(), "limit");
        note(self.item_type.is_some(), "item_type");
        note(self.lens.is_some(), "lens");
        note(self.types.is_some(), "types");
        note(self.of.is_some(), "of");
        keys
    }

    /// Check the field and build its definition. `classes` are the classes a
    /// select option may add; `depth` is 0 for a top level field and 1 in a
    /// list entry.
    pub(crate) fn check(
        self,
        classes: &[String],
        depth: usize,
        surface: Surface,
    ) -> Result<FieldDefinition> {
        let name = self.name.clone();
        if !is_prop_name(&name) {
            bail!(
                "field name '{name}' must be letters, digits and underscores, starting with a letter"
            );
        }
        if surface != Surface::PluginSettings && (self.advanced.is_some() || self.section.is_some())
        {
            bail!("field '{name}': 'advanced' and 'section' apply to plugin settings only");
        }
        if self.kind == "secret" && self.default.is_some() {
            bail!(
                "field '{name}': a secret setting must not declare a default; a default would \
                 ship the secret in the manifest"
            );
        }
        let kind = self.check_kind(classes, depth, surface)?;
        Ok(FieldDefinition {
            name,
            label: self.label,
            help: self.help,
            required: self.required,
            default: self.default.map(toml_to_json),
            hidden: self.hidden,
            deprecated: self.deprecated,
            advanced: self.advanced.unwrap_or(false),
            section: self.section,
            decorative: self.decorative.unwrap_or(false),
            kind,
        })
    }

    /// The kind this field declares, with its keys checked.
    fn check_kind(&self, classes: &[String], depth: usize, surface: Surface) -> Result<FieldKind> {
        let name = &self.name;
        let plugin = surface == Surface::PluginSettings;
        if plugin && !PLUGIN_KINDS.contains(&self.kind.as_str()) {
            bail!(
                "field '{name}' has type '{}', which a plugin setting cannot use (expected {})",
                self.kind,
                PLUGIN_KINDS.join(", ")
            );
        }
        // Plugin settings read the display layer's integer and duration too.
        let display = surface == Surface::Display
            || (plugin && matches!(self.kind.as_str(), "integer" | "duration"));
        let allowed: &[&str] = match self.kind.as_str() {
            "text" => &["max_length", "min_length", "multiline"],
            "rich_text" => &["max_length", "min_heading"],
            "number" => &["min", "max", "integer"],
            "heading_level" | "boolean" => &[],
            "url" => &["decorative"],
            "image" => &["alt_max_length", "decorative"],
            "link" => &["label_max_length"],
            "select" => &["options"],
            "list" => &["fields", "min_items", "max_items", "default_item"],
            "reference" => &["target", "limit", "item_type", "lens"],
            // A component picks the lens its item references are drawn
            // through, so the page builder reads this display kind too.
            "lens" if surface == Surface::PageBuilder => &[],
            "integer" if display => &["min", "max", "step"],
            "duration" if display => &["min", "max"],
            "spacing" | "aspect_ratio" | "color" | "lens" | "look" | "image_set" if display => &[],
            "email" if plugin => &[],
            "secret" if plugin => &["max_length"],
            "field" if display => &["types"],
            // The inner kind's keys are checked when the inner kind is.
            "responsive" if display => &[
                "of",
                "types",
                "multiline",
                "max_length",
                "min_length",
                "min",
                "max",
                "integer",
                "step",
                "options",
            ],
            other if display => bail!(
                "field '{name}' has unknown type '{other}' (expected {} or {})",
                PAGE_BUILDER_KINDS.join(", "),
                DISPLAY_KINDS.join(", ")
            ),
            other => bail!(
                "field '{name}' has unknown type '{other}' (expected text, rich_text, number, \
                 heading_level, url, image, link, select, boolean, list, reference or lens)"
            ),
        };
        if let Some(key) = self.set_keys().into_iter().find(|k| !allowed.contains(k)) {
            bail!(
                "field '{name}': '{key}' does not apply to a {} field",
                self.kind
            );
        }

        let kind = match self.kind.as_str() {
            "text" => {
                if let (Some(min), Some(max)) = (self.min_length, self.max_length)
                    && min > max
                {
                    bail!("field '{name}': min_length {min} is more than max_length {max}");
                }
                let multiline = self.multiline.unwrap_or(false);
                // A plugin setting is stored in `site_config`, so it always
                // has a limit: 255 characters, or 8192 for a textarea.
                let max_length = match (self.max_length, plugin) {
                    (None, true) => Some(if multiline { 8192 } else { 255 }),
                    (given, _) => given,
                };
                FieldKind::Text {
                    max_length,
                    min_length: self.min_length,
                    multiline,
                }
            }
            "rich_text" => {
                let min_heading = self.min_heading.unwrap_or(2);
                if !(1..=6).contains(&min_heading) {
                    bail!("field '{name}': min_heading must be 1 to 6");
                }
                FieldKind::RichText {
                    max_length: self.max_length,
                    min_heading,
                }
            }
            "number" => {
                if let (Some(min), Some(max)) = (self.min, self.max)
                    && min > max
                {
                    bail!("field '{name}': min {min} is more than max {max}");
                }
                FieldKind::Number {
                    min: self.min,
                    max: self.max,
                    integer: self.integer.unwrap_or(false),
                }
            }
            "email" => FieldKind::Email,
            "secret" => FieldKind::Secret {
                max_length: self.max_length.unwrap_or(DEFAULT_SECRET_MAX_LENGTH),
            },
            "heading_level" => FieldKind::HeadingLevel,
            "url" => FieldKind::Url,
            "boolean" => FieldKind::Boolean,
            "image" => FieldKind::Image {
                alt_max_length: self.alt_max_length.unwrap_or(DEFAULT_ALT_MAX_LENGTH),
            },
            "link" => FieldKind::Link {
                label_max_length: self.label_max_length.unwrap_or(DEFAULT_LABEL_MAX_LENGTH),
            },
            "select" => {
                let options = self.options.clone().unwrap_or_default();
                if options.is_empty() {
                    bail!("select field '{name}' declares no options");
                }
                let mut seen = std::collections::HashSet::new();
                for option in &options {
                    if !seen.insert(option.value.as_str()) {
                        bail!(
                            "select field '{name}' declares the value '{}' twice",
                            option.value
                        );
                    }
                    if let Some(class) = &option.class
                        && !classes.contains(class)
                    {
                        bail!(
                            "select field '{name}', option '{}': class '{class}' is not in the \
                             declared classes list",
                            option.value
                        );
                    }
                }
                FieldKind::Select { options }
            }
            "list" => {
                if depth > 0 {
                    bail!("list field '{name}': a list entry cannot hold another list");
                }
                let raw = self.fields.clone().unwrap_or_default();
                if raw.is_empty() {
                    bail!("list field '{name}' declares no fields");
                }
                let fields = check_fields(raw, classes, depth + 1, surface)
                    .with_context(|| format!("in list field '{name}'"))?;
                if let (Some(min), Some(max)) = (self.min_items, self.max_items)
                    && min > max
                {
                    bail!("list field '{name}': min_items {min} is more than max_items {max}");
                }
                FieldKind::List {
                    fields,
                    min_items: self.min_items,
                    max_items: self.max_items,
                    default_item: self.default_item.clone().map(toml_to_json),
                }
            }
            "reference" => {
                let Some(target) = self.target else {
                    bail!("reference field '{name}' needs a target: \"item\" or \"gather\"");
                };
                let limit = self.limit.unwrap_or(DEFAULT_GATHER_LIMIT);
                if limit == 0 || limit > MAX_GATHER_LIMIT {
                    bail!("reference field '{name}': limit must be 1 to {MAX_GATHER_LIMIT}");
                }
                if self.item_type.is_some() && target != ReferenceTarget::Item {
                    bail!("reference field '{name}': item_type applies to an item reference only");
                }
                if let Some(lens) = &self.lens {
                    if target != ReferenceTarget::Item {
                        bail!("reference field '{name}': lens applies to an item reference only");
                    }
                    if !crate::display::lens::is_lens_name(lens) {
                        bail!("reference field '{name}': '{lens}' is not a lens name");
                    }
                }
                FieldKind::Reference {
                    target,
                    limit,
                    item_type: self.item_type.clone(),
                    lens: self.lens.clone(),
                }
            }
            "integer" => {
                let whole = |v: Option<f64>, key: &str| -> Result<Option<i64>> {
                    match v {
                        None => Ok(None),
                        Some(v) if v.fract() == 0.0 && v.abs() <= 9.0e15 => Ok(Some(v as i64)),
                        Some(v) => bail!("field '{name}': {key} {v} is not a whole number"),
                    }
                };
                let min = whole(self.min, "min")?;
                let max = whole(self.max, "max")?;
                if let (Some(min), Some(max)) = (min, max)
                    && min > max
                {
                    bail!("field '{name}': min {min} is more than max {max}");
                }
                let step = self.step.unwrap_or(1);
                if step < 1 {
                    bail!("field '{name}': step must be at least 1");
                }
                FieldKind::Integer { min, max, step }
            }
            "duration" => {
                let ms = |v: Option<f64>, key: &str, fallback: u64| -> Result<u64> {
                    match v {
                        None => Ok(fallback),
                        Some(v)
                            if v.fract() == 0.0 && (0.0..=MAX_DURATION_MS as f64).contains(&v) =>
                        {
                            Ok(v as u64)
                        }
                        Some(v) => bail!(
                            "field '{name}': {key} {v} must be whole milliseconds from 0 to \
                             {MAX_DURATION_MS}"
                        ),
                    }
                };
                let min = ms(self.min, "min", 0)?;
                let max = ms(self.max, "max", MAX_DURATION_MS)?;
                if min > max {
                    bail!("field '{name}': min {min} is more than max {max}");
                }
                FieldKind::Duration { min, max }
            }
            "spacing" => FieldKind::Spacing,
            "aspect_ratio" => FieldKind::AspectRatio,
            "color" => FieldKind::Color,
            "lens" => FieldKind::Lens,
            "look" => FieldKind::Look,
            "image_set" => FieldKind::ImageSet,
            "field" => {
                let types = self.types.clone().unwrap_or_default();
                if let Some(bad) = types.iter().find(|t| !is_machine_name(t)) {
                    bail!("field '{name}': '{bad}' is not a field type name");
                }
                FieldKind::Field { types }
            }
            "responsive" => {
                let Some(of) = self.of.clone() else {
                    bail!("responsive field '{name}' needs `of`, the kind of each value");
                };
                if !RESPONSIVE_INNER_KINDS.contains(&of.as_str()) {
                    bail!(
                        "responsive field '{name}': of = '{of}' must be one of {}",
                        RESPONSIVE_INNER_KINDS.join(", ")
                    );
                }
                let inner = RawField {
                    kind: of,
                    of: None,
                    ..self.clone()
                };
                FieldKind::Responsive {
                    of: Box::new(inner.check_kind(classes, depth, surface)?),
                }
            }
            other => bail!("field '{name}' has unknown type '{other}'"),
        };
        Ok(kind)
    }
}

/// Check a list of fields: each one, and no name twice. At the top level
/// (`depth` 0) the name `id` is reserved for the page builder editor.
pub(crate) fn check_fields(
    raw: Vec<RawField>,
    classes: &[String],
    depth: usize,
    surface: Surface,
) -> Result<Vec<FieldDefinition>> {
    let mut out: Vec<FieldDefinition> = Vec::with_capacity(raw.len());
    for field in raw {
        let field = field.check(classes, depth, surface)?;
        if out.iter().any(|f| f.name == field.name) {
            bail!("field '{}' is declared twice", field.name);
        }
        if depth == 0 && field.name == "id" {
            bail!("field name 'id' is reserved: the editor stores each component's id there");
        }
        out.push(field);
    }
    Ok(out)
}

/// A prop name: ASCII letters, digits and underscores, starting with a letter.
pub fn is_prop_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A machine name (a field, lens, look or image set, a field type): a lower
/// case ASCII letter, then lower case letters, digits and underscores, at
/// most 64 characters.
pub fn is_machine_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A TOML value as JSON. A float JSON cannot hold (NaN, infinity) is null.
pub(crate) fn toml_to_json(value: toml::Value) -> serde_json::Value {
    match value {
        toml::Value::String(s) => serde_json::Value::String(s),
        toml::Value::Integer(i) => serde_json::Value::from(i),
        toml::Value::Float(f) => serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        toml::Value::Boolean(b) => serde_json::Value::Bool(b),
        toml::Value::Datetime(d) => serde_json::Value::String(d.to_string()),
        toml::Value::Array(a) => {
            serde_json::Value::Array(a.into_iter().map(toml_to_json).collect())
        }
        toml::Value::Table(t) => {
            serde_json::Value::Object(t.into_iter().map(|(k, v)| (k, toml_to_json(v))).collect())
        }
    }
}
