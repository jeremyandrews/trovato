//! The page builder component file format, `<name>.component.toml`.
//!
//! One file declares one component: its type name, label, category, fields,
//! zones, the CSS classes its variants may add, its template, its stylesheets
//! and its scripts. A live component (`live = true`, B651) has no template: its
//! plugin's `tap_component` draws it on every view. The kernel's standard components and every plugin's use the
//! same format and the same parser, so there is one path and not two.
//!
//! A file is read into `RawComponent` with unknown keys refused, then checked
//! into a [`ComponentDefinition`]: a misspelt key, a select option class the
//! component did not declare, or a key that does not belong to a field's type
//! is an error naming the file, at load, rather than a silently ignored line.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Where a component definition came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum ComponentSource {
    /// One of the kernel's standard components.
    Kernel,
    /// A component an enabled plugin ships, by plugin name.
    Plugin(String),
}

impl std::fmt::Display for ComponentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Kernel => write!(f, "the kernel"),
            Self::Plugin(name) => write!(f, "plugin '{name}'"),
        }
    }
}

// The field kinds and one field's definition are the settings schema's
// (`crate::settings_schema`), which page builder components were the first
// users of; they are re-exported here under the names they always had.
pub use crate::settings_schema::kind::{
    DEFAULT_ALT_MAX_LENGTH, DEFAULT_GATHER_LIMIT, DEFAULT_LABEL_MAX_LENGTH, FieldDefinition,
    FieldKind, MAX_GATHER_LIMIT, ReferenceTarget, SelectOption,
};
use crate::settings_schema::kind::{RawField, Surface, check_fields};

/// A checked component definition, as the registry, validator, renderer and
/// editor use it.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentDefinition {
    /// PascalCase type name, as stored in a page's `type` (e.g. `"Hero"`).
    pub type_name: String,
    /// The editor's label.
    pub label: String,
    /// The editor's category.
    pub category: String,
    /// One sentence for the component picker.
    pub description: String,
    /// The fields, in editor order.
    pub fields: Vec<FieldDefinition>,
    /// Named drop zones; empty for a component with none.
    pub zone_names: Vec<String>,
    /// Whether the component has any drop zone.
    pub has_zones: bool,
    /// Every CSS class a variant may add to the component.
    pub classes: Vec<String>,
    /// The Tera template, resolved on the kernel's template search path;
    /// empty for a live component, which has none.
    pub template: String,
    /// Drawn by its plugin's `tap_component` on every view, from no template
    /// (B651). Left out of the registry's answer when `false`, which is what
    /// a client that knows nothing of it reads.
    #[serde(skip_serializing_if = "is_false")]
    pub live: bool,
    /// Stylesheet URLs the page includes whenever the component renders.
    pub stylesheets: Vec<String>,
    /// ES module URLs the page attaches whenever the component renders.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    /// Offered in the editor's component picker.
    pub in_editor: bool,
    /// The component may be the page's one level 1 heading (`headingLevel`
    /// 1); no other may. Declared `page_heading = true`; the standard Hero is.
    pub page_heading: bool,
    /// Who declared it.
    pub source: ComponentSource,
    /// A JSON-Schema-like summary of the fields, kept for clients that read
    /// the registry before field definitions existed.
    pub props: serde_json::Value,
}

impl ComponentDefinition {
    /// The field named `name`.
    pub fn field(&self, name: &str) -> Option<&FieldDefinition> {
        self.fields.iter().find(|f| f.name == name)
    }
}

// ---------------------------------------------------------------------------
// The file as written
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawComponent {
    #[serde(rename = "type")]
    type_name: String,
    label: String,
    category: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    live: bool,
    #[serde(default)]
    stylesheets: Vec<String>,
    #[serde(default)]
    scripts: Vec<String>,
    #[serde(default)]
    zones: Option<Vec<String>>,
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default = "yes")]
    in_editor: bool,
    #[serde(default)]
    page_heading: bool,
    #[serde(default)]
    fields: Vec<RawField>,
}

fn yes() -> bool {
    true
}

/// For `skip_serializing_if`, which hands a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

/// The field keys only the display layer or plugin settings read.
const DISPLAY_ONLY_KEYS: &[&str] = &["step", "types", "of", "advanced", "section"];

/// A TOML read error as the page builder reports it. serde lists the keys a
/// field may set in an "unknown field, expected one of" message, and the list
/// is the shared field record's: the display only keys are left out here, since
/// a component file may not use them.
fn parse_error(what: &str, err: &toml::de::Error) -> anyhow::Error {
    let message = err.to_string();
    let cleaned: Vec<String> = message
        .lines()
        .map(|line| match line.split_once("expected one of ") {
            Some((head, keys)) => {
                let kept: Vec<&str> = keys
                    .split(", ")
                    .filter(|key| !DISPLAY_ONLY_KEYS.iter().any(|d| *key == format!("`{d}`")))
                    .collect();
                format!("{head}expected one of {}", kept.join(", "))
            }
            None => line.to_string(),
        })
        .collect();
    anyhow::anyhow!("{what}: {}", cleaned.join("\n"))
}

/// A PascalCase type name: an ASCII capital, then letters and digits.
fn is_type_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_alphanumeric())
        && name.len() <= 64
}

/// A CSS class name the sanitizer and a browser both read as one class.
fn is_class_name(class: &str) -> bool {
    !class.is_empty()
        && class.len() <= 100
        && class
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && class
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A template, stylesheet or script path: relative, `/` separated, no `..`.
fn is_relative_asset_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Convert `PascalCase` to `kebab-case`: `"CardGrid"` → `"card-grid"`.
pub fn to_kebab_case(name: &str) -> String {
    let mut result = String::with_capacity(name.len() + 4);
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            result.push('-');
        }
        result.push(ch.to_ascii_lowercase());
    }
    result
}

/// The JSON-Schema-like `props` summary the registry served before fields
/// had definitions.
fn props_summary(fields: &[FieldDefinition]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for field in fields {
        let mut entry = serde_json::Map::new();
        let (ty, extra): (&str, Vec<(&str, serde_json::Value)>) = match &field.kind {
            FieldKind::Text { max_length, .. } | FieldKind::RichText { max_length, .. } => (
                "string",
                max_length
                    .map(|m| vec![("maxLength", serde_json::Value::from(m))])
                    .unwrap_or_default(),
            ),
            FieldKind::Url => ("string", vec![("format", "uri-reference".into())]),
            FieldKind::Number { min, max, integer } => {
                let mut extra = Vec::new();
                if let Some(min) = min {
                    extra.push(("minimum", serde_json::Value::from(*min)));
                }
                if let Some(max) = max {
                    extra.push(("maximum", serde_json::Value::from(*max)));
                }
                (if *integer { "integer" } else { "number" }, extra)
            }
            FieldKind::HeadingLevel => (
                "integer",
                vec![("minimum", 2.into()), ("maximum", 6.into())],
            ),
            FieldKind::Select { options } => (
                "string",
                vec![(
                    "enum",
                    options
                        .iter()
                        .map(|o| serde_json::Value::String(o.value.clone()))
                        .collect(),
                )],
            ),
            FieldKind::Boolean => ("boolean", vec![]),
            FieldKind::List { .. } => ("array", vec![]),
            FieldKind::Image { .. } | FieldKind::Link { .. } => ("object", vec![]),
            FieldKind::Reference { .. } => ("string", vec![]),
            // The display kinds: a component file cannot declare them
            // (`Surface::PageBuilder`), so these never reach the editor.
            FieldKind::Integer { min, max, .. } => {
                let mut extra = Vec::new();
                if let Some(min) = min {
                    extra.push(("minimum", serde_json::Value::from(*min)));
                }
                if let Some(max) = max {
                    extra.push(("maximum", serde_json::Value::from(*max)));
                }
                ("integer", extra)
            }
            FieldKind::Duration { .. } => ("integer", vec![]),
            FieldKind::Responsive { .. } => ("object", vec![]),
            FieldKind::Spacing
            | FieldKind::AspectRatio
            | FieldKind::Color
            | FieldKind::Field { .. }
            | FieldKind::Lens
            | FieldKind::Look
            | FieldKind::Email
            | FieldKind::Secret { .. }
            | FieldKind::ImageSet => ("string", vec![]),
        };
        entry.insert("type".into(), ty.into());
        for (k, v) in extra {
            entry.insert(k.into(), v);
        }
        if field.required {
            entry.insert("required".into(), true.into());
        }
        if let Some(default) = &field.default {
            entry.insert("default".into(), default.clone());
        }
        map.insert(field.name.clone(), serde_json::Value::Object(entry));
    }
    serde_json::Value::Object(map)
}

/// The page root field names the kernel keeps for itself: `title`, the built
/// in root field; `props`, under which current Puck versions nest the root's
/// values; and `variant_classes`, which templates receive beside the values.
pub const RESERVED_ROOT_FIELD_NAMES: &[&str] = &["title", "props", "variant_classes"];

/// The page root file as written: `components/<name>.root.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoot {
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default)]
    fields: Vec<RawField>,
}

/// One page level field a plugin declares, as the registry serves it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RootFieldDefinition {
    /// The field, exactly as a component field is declared.
    #[serde(flatten)]
    pub field: FieldDefinition,
    /// Who declared it.
    pub source: ComponentSource,
}

/// A checked page root file: the fields it declares and the CSS classes its
/// select options may add to the page's `page_root.variant_classes`.
#[derive(Debug, Clone, PartialEq)]
pub struct RootDeclaration {
    /// Every class a select option in this file may add.
    pub classes: Vec<String>,
    /// The fields, in the order the editor's page settings form shows them.
    pub fields: Vec<RootFieldDefinition>,
}

/// Parse and check one page root file.
///
/// The fields use the component field format, types, limits and checks; a
/// name the kernel reserves ([`RESERVED_ROOT_FIELD_NAMES`]) is refused, and a
/// select option's class must be one of the file's own `classes`.
pub fn parse_root(text: &str, source: ComponentSource) -> Result<RootDeclaration> {
    let raw: RawRoot =
        toml::from_str(text).map_err(|e| parse_error("not a valid page root file", &e))?;
    if let Some(class) = raw.classes.iter().find(|c| !is_class_name(c)) {
        bail!("'{class}' is not a CSS class name");
    }
    for field in &raw.fields {
        if RESERVED_ROOT_FIELD_NAMES.contains(&field.name.as_str()) {
            bail!(
                "page root field name '{}' is reserved by the kernel ({})",
                field.name,
                RESERVED_ROOT_FIELD_NAMES.join(", ")
            );
        }
    }
    let fields = check_fields(raw.fields, &raw.classes, 0, Surface::PageBuilder)?;
    Ok(RootDeclaration {
        classes: raw.classes,
        fields: fields
            .into_iter()
            .map(|field| RootFieldDefinition {
                field,
                source: source.clone(),
            })
            .collect(),
    })
}

/// Parse and check one component file.
///
/// `asset_base` turns a declared stylesheet or script path into the URL a page
/// links (for a plugin, `/static/plugins/<name>/`); `asset_exists` says
/// whether the file is there, so a typo is a load error and not a 404 on
/// every page that uses the component.
pub fn parse_component(
    text: &str,
    source: ComponentSource,
    asset_base: &str,
    asset_exists: &dyn Fn(&str) -> bool,
) -> Result<ComponentDefinition> {
    let raw: RawComponent =
        toml::from_str(text).map_err(|e| parse_error("not a valid component file", &e))?;

    if !is_type_name(&raw.type_name) {
        bail!(
            "type '{}' must be PascalCase: an ASCII capital, then letters and digits",
            raw.type_name
        );
    }
    let type_name = raw.type_name;
    if raw.label.trim().is_empty() {
        bail!("component '{type_name}' has an empty label");
    }
    if raw.category.trim().is_empty() {
        bail!("component '{type_name}' has an empty category");
    }
    if let Some(class) = raw.classes.iter().find(|c| !is_class_name(c)) {
        bail!("component '{type_name}': '{class}' is not a CSS class name");
    }
    let zones = raw.zones.as_deref().unwrap_or_default();
    for zone in zones {
        if zone.is_empty()
            || !zone
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!(
                "component '{type_name}': zone name '{zone}' must be letters, digits, '-' and '_'"
            );
        }
    }

    if raw.live {
        if raw.template.is_some() {
            bail!(
                "component '{type_name}' has live = true and a template: its plugin's \
                 tap_component draws a live component, so remove the template"
            );
        }
        if raw.zones.is_some() {
            bail!(
                "component '{type_name}' has live = true and zones: a live component holds \
                 no other components, so remove the zones"
            );
        }
        if raw.page_heading {
            bail!(
                "component '{type_name}' has live = true and page_heading = true: what a live \
                 component draws holds no page heading, so remove page_heading"
            );
        }
        if source == ComponentSource::Kernel {
            bail!("component '{type_name}' has live = true, which only a plugin's component may");
        }
    }

    let template = match raw.template {
        None if raw.live => String::new(),
        Some(t) => {
            if !is_relative_asset_path(&t) {
                bail!("component '{type_name}': template '{t}' must be a relative path");
            }
            t
        }
        None => format!("pb/{}.html", to_kebab_case(&type_name)),
    };

    let assets = |what: &str, extension: &str, declared: Vec<String>| -> Result<Vec<String>> {
        declared
            .into_iter()
            .map(|file| {
                if !is_relative_asset_path(&file) || !file.ends_with(extension) {
                    bail!(
                        "component '{type_name}': {what} '{file}' must be a relative path to a \
                         {extension} file"
                    );
                }
                if !asset_exists(&file) {
                    bail!("component '{type_name}': {what} '{file}' does not exist");
                }
                Ok(format!("{asset_base}{file}"))
            })
            .collect()
    };
    let stylesheets = assets("stylesheet", ".css", raw.stylesheets)?;
    let scripts = assets("script", ".js", raw.scripts)?;

    let fields = check_fields(raw.fields, &raw.classes, 0, Surface::PageBuilder)
        .with_context(|| format!("component '{type_name}'"))?;
    let props = props_summary(&fields);

    Ok(ComponentDefinition {
        type_name,
        label: raw.label,
        category: raw.category,
        description: raw.description,
        fields,
        has_zones: !zones.is_empty(),
        zone_names: zones.to_vec(),
        classes: raw.classes,
        template,
        live: raw.live,
        stylesheets,
        scripts,
        in_editor: raw.in_editor,
        page_heading: raw.page_heading,
        source,
        props,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<ComponentDefinition> {
        parse_component(text, ComponentSource::Kernel, "/static/", &|_| true)
    }

    #[test]
    fn a_minimal_file_gets_the_kebab_case_template() {
        let def =
            parse("type = \"PromoCards\"\nlabel = \"Promo\"\ncategory = \"content\"\n").unwrap();
        assert_eq!(def.template, "pb/promo-cards.html");
        assert!(def.fields.is_empty());
        assert!(def.in_editor);
    }

    #[test]
    fn an_unknown_key_is_refused() {
        let err =
            parse("type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\ncolour = \"red\"\n").unwrap_err();
        assert!(format!("{err:#}").contains("colour"), "{err:#}");
    }

    /// **B478o.** A refused file's message lists the keys a component file
    /// may use, not the display layer's `step`, `types` and `of`.
    #[test]
    fn an_unknown_field_key_lists_only_page_builder_keys() {
        let err = parse(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\n[[fields]]\nname = \"a\"\ntype = \"text\"\ncolour = \"red\"\n",
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("unknown field `colour`"), "{message}");
        assert!(message.contains("expected one of"), "{message}");
        assert!(message.contains("`max_length`"), "{message}");
        assert!(message.contains("`decorative`"), "{message}");
        for display_only in ["`step`", "`types`", "`of`", "`advanced`", "`section`"] {
            assert!(!message.contains(display_only), "{display_only}: {message}");
        }
        // The same for a page root file.
        let err = parse_root(
            "[[fields]]\nname = \"a\"\ntype = \"text\"\ncolour = \"red\"\n",
            ComponentSource::Kernel,
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("expected one of"), "{message}");
        assert!(!message.contains("`step`"), "{message}");
    }

    #[test]
    fn page_heading_and_decorative_are_declared_in_the_file() {
        let def = parse(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\npage_heading = true\n[[fields]]\nname = \"u\"\ntype = \"url\"\ndecorative = true\n",
        )
        .unwrap();
        assert!(def.page_heading);
        assert!(def.field("u").unwrap().decorative);
        let err = parse(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\n[[fields]]\nname = \"t\"\ntype = \"text\"\ndecorative = true\n",
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("does not apply"), "{err:#}");
    }
    #[test]
    fn a_key_of_another_type_is_refused() {
        let err = parse(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\n[[fields]]\nname = \"x\"\ntype = \"boolean\"\nmax_length = 3\n",
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("'max_length' does not apply to a boolean field"),
            "{err:#}"
        );
    }

    #[test]
    fn a_select_class_must_be_declared() {
        let err = parse(
            r#"type = "A"
label = "A"
category = "c"
classes = ["a--dark"]
[[fields]]
name = "tone"
type = "select"
options = [{ value = "light", class = "a--light" }]
"#,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("'a--light' is not in"),
            "{err:#}"
        );
    }

    #[test]
    fn a_missing_stylesheet_is_refused() {
        let err = parse_component(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\nstylesheets = [\"a.css\"]\n",
            ComponentSource::Plugin("p".into()),
            "/static/plugins/p/",
            &|_| false,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("does not exist"), "{err:#}");
    }

    #[test]
    fn a_stylesheet_cannot_climb_out() {
        let err = parse_component(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\nstylesheets = [\"../x.css\"]\n",
            ComponentSource::Plugin("p".into()),
            "/static/plugins/p/",
            &|_| true,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("relative path"), "{err:#}");
    }

    #[test]
    fn nested_lists_are_refused() {
        let err = parse(
            r#"type = "A"
label = "A"
category = "c"
[[fields]]
name = "outer"
type = "list"
  [[fields.fields]]
  name = "inner"
  type = "list"
    [[fields.fields.fields]]
    name = "x"
    type = "text"
"#,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot hold another list"),
            "{err:#}"
        );
    }

    #[test]
    fn the_id_prop_is_reserved() {
        let err = parse(
            "type = \"A\"\nlabel = \"A\"\ncategory = \"c\"\n[[fields]]\nname = \"id\"\ntype = \"text\"\n",
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("reserved"), "{err:#}");
    }

    #[test]
    fn a_root_file_declares_fields_with_the_component_format() {
        let root = parse_root(
            r#"classes = ["page--quiet"]
[[fields]]
name = "mode"
type = "select"
default = "a"
options = [{ value = "a" }, { value = "b", class = "page--quiet" }]
[[fields]]
name = "note"
type = "rich_text"
max_length = 20
"#,
            ComponentSource::Plugin("p".into()),
        )
        .unwrap();
        assert_eq!(root.classes, vec!["page--quiet"]);
        let names: Vec<&str> = root.fields.iter().map(|f| f.field.name.as_str()).collect();
        assert_eq!(names, vec!["mode", "note"]);
        assert_eq!(root.fields[0].source, ComponentSource::Plugin("p".into()));
    }

    #[test]
    fn a_root_file_cannot_take_a_reserved_name_or_an_unknown_key() {
        for name in ["title", "props", "variant_classes"] {
            let err = parse_root(
                &format!("[[fields]]\nname = \"{name}\"\ntype = \"text\"\n"),
                ComponentSource::Kernel,
            )
            .unwrap_err();
            assert!(format!("{err:#}").contains("reserved"), "{err:#}");
        }
        let err = parse_root("label = \"x\"\n", ComponentSource::Kernel).unwrap_err();
        assert!(format!("{err:#}").contains("label"), "{err:#}");
        let err = parse_root(
            "[[fields]]\nname = \"m\"\ntype = \"select\"\noptions = [{ value = \"a\", class = \"x\" }]\n",
            ComponentSource::Kernel,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("'x' is not in"), "{err:#}");
    }

    #[test]
    fn kebab_case() {
        assert_eq!(to_kebab_case("Hero"), "hero");
        assert_eq!(to_kebab_case("CardGrid"), "card-grid");
        assert_eq!(to_kebab_case("YouTubeEmbed"), "you-tube-embed");
        assert_eq!(to_kebab_case("Cta"), "cta");
    }
}
