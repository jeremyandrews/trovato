//! Lenses: the names, and the per item type configuration entity
//! `lens.<item_type>.<lens>` (`docs/design/display.md`, section 3).
//!
//! A lens is a name. For each item type it may have a stored configuration;
//! without one the kernel generates the default from the type's field list,
//! so every lens works for every type the moment the type exists. Only
//! `full` is a kernel lens in this release; the other core lenses arrive
//! with the looks catalogue.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use trovato_sdk::types::{FieldDefinition, FieldType};

use super::looks;
use crate::settings_schema::SettingsSchema;
use crate::settings_schema::validate::{ItemField, ValidationContext};

/// The lens the item page draws an item through.
pub const FULL: &str = "full";

/// The kernel's lens names.
pub const KERNEL_LENSES: &[&str] = &[FULL];

/// The lens names that exist, for the settings schema's `lens` kind.
pub fn lens_names() -> BTreeSet<String> {
    KERNEL_LENSES.iter().map(|s| (*s).to_string()).collect()
}

/// The most fields one lens configuration lists.
const MAX_FIELDS: usize = 200;

/// The most groups one lens configuration declares.
const MAX_GROUPS: usize = 50;

/// How the regions of a lens are laid out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
}

impl Layout {
    /// The layout's name, as a class and a configuration spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Layout::Stack => "stack",
            Layout::MediaLeft => "media_left",
            Layout::MediaTop => "media_top",
            Layout::Overlay => "overlay",
            Layout::TwoColumn => "two_column",
        }
    }

    /// The layout's regions, in drawing order.
    pub fn regions(self) -> &'static [&'static str] {
        match self {
            Layout::Stack => &["body"],
            Layout::MediaLeft | Layout::MediaTop | Layout::Overlay => {
                &["media", "header", "body", "footer"]
            }
            Layout::TwoColumn => &["header", "body", "aside", "footer"],
        }
    }

    /// The region a field with none named goes in.
    pub fn default_region(self) -> &'static str {
        "body"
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
    /// The default `lens` configuration for a type with `fields`: every field
    /// in the type's field order, each through its type's default look with
    /// an inline label, in one `stack`.
    pub fn generated(lens: &str, fields: &[FieldDefinition]) -> Self {
        Self {
            lens: lens.to_string(),
            config: LensConfig {
                layout: Layout::Stack,
                fields: fields
                    .iter()
                    .map(|f| LensField {
                        field: f.field_name.clone(),
                        look: None,
                        settings: Map::new(),
                        label: LabelPosition::Inline,
                        group: None,
                        region: None,
                    })
                    .collect(),
                groups: Vec::new(),
            },
            generated: true,
            version: 0,
        }
    }
}

/// The settings schema's name for a field type, as `field` and `look`
/// settings name types (`text`, `text_long`, `file`, …).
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
    let mut errors = Vec::new();
    let mut fail = |path: String, message: String| errors.push(LensError { path, message });
    if !lens_names().contains(lens) {
        fail(
            String::new(),
            format!(
                "there is no lens '{lens}'; the lenses are {}",
                KERNEL_LENSES.join(", ")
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
    let item_fields: Vec<ItemField> = fields
        .iter()
        .map(|f| ItemField {
            name: f.field_name.clone(),
            field_type: field_type_name(&f.field_type).to_string(),
        })
        .collect();
    let look_types = looks::accepted_types();
    let lens_names = lens_names();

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
        if !seen.insert(entry.field.as_str()) {
            fail(
                format!("{path}.field"),
                format!("field '{}' is listed twice", entry.field),
            );
        }
        let field_type = definition.map(|d| field_type_name(&d.field_type));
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
            (None, Some(def)) => Some(looks::default_look_for_type(&def.field_type).to_string()),
            (None, None) => None,
        };
        match look_name.as_deref().and_then(looks::find) {
            Some(look) => {
                let ctx = ValidationContext {
                    lenses: Some(&lens_names),
                    ..ValidationContext::default()
                };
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
    let groups: HashSet<String> = config.groups.iter().map(|g| g.name.clone()).collect();
    let regions = config.layout.regions();
    config.fields.retain(|entry| {
        let known = fields.iter().any(|f| f.field_name == entry.field);
        if !known {
            tracing::warn!(lens = %owner, field = %entry.field, "lens names a field the type no longer has; left out");
        }
        known
    });
    let mut seen = HashSet::new();
    config
        .fields
        .retain(|entry| seen.insert(entry.field.clone()));
    for entry in &mut config.fields {
        let Some(def) = fields.iter().find(|f| f.field_name == entry.field) else {
            continue;
        };
        if let Some(look) = &entry.look
            && !looks::find(look).is_some_and(|l| l.accepts(&def.field_type))
        {
            tracing::warn!(lens = %owner, field = %entry.field, look = %look, "lens names a look that cannot draw the field; its default look is used");
            entry.look = None;
            entry.settings = Map::new();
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
    config
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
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
            let name = serde_json::to_value(layout).unwrap();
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
        let errors: Vec<String> = validate("card", &config, &fields())
            .iter()
            .map(ToString::to_string)
            .collect();
        let has = |needle: &str| errors.iter().any(|e| e.contains(needle));
        assert!(has("there is no lens 'card'"), "{errors:?}");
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
}
