//! Page builder component registry.
//!
//! The registry is every component a page may use: the kernel's standard set
//! and every enabled plugin's, each declared in a `<name>.component.toml` file
//! ([`schema`]). It is built once at startup, from the plugins enabled then,
//! which is when every other plugin asset is picked up: enabling or disabling
//! a plugin takes effect on the next restart. It is used by:
//!
//! - the `/api/v1/page-builder/components` endpoint, which the editor reads on
//!   init to build its component list and field forms;
//! - server side validation of a saved page ([`ComponentRegistry::validate_page`]),
//!   on every write `ItemService` makes;
//! - the renderer, which finds each component's template, declared fields,
//!   variant classes and stylesheets here.
//!
//! Two declarations of one type name are refused when the registry is built,
//! naming both sources: a plugin cannot silently replace a standard component
//! or another plugin's.
//!
//! The registry also holds the page root fields: page level values (beyond
//! the built in `title`) a plugin declares in `components/<name>.root.toml`,
//! with the same field types, limits and checks as component fields. The
//! editor builds its page settings form from them, a save is checked against
//! them, and page, region and tile templates receive the validated values as
//! `page_root` (see `page_builder::page_root_values`). Two plugins declaring
//! one root field name are refused the same way as a duplicate component.

pub mod schema;
mod validate;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub use schema::{
    ComponentDefinition, ComponentSource, FieldDefinition, FieldKind, RESERVED_ROOT_FIELD_NAMES,
    ReferenceTarget, RootFieldDefinition, SelectOption, to_kebab_case,
};
pub use validate::{FieldError, is_gather_id, is_safe_url};

/// The tap a plugin draws its live components in (B651).
pub const LIVE_TAP: &str = "tap_component";

/// Deepest nesting of zones a page may have.
pub const MAX_ZONE_DEPTH: usize = 10;

/// The standard components, in the order the editor offers them.
const STANDARD: &[(&str, &str)] = &[
    (
        "columns.component.toml",
        include_str!("page_builder_components/standard/columns.component.toml"),
    ),
    (
        "section-wrapper.component.toml",
        include_str!("page_builder_components/standard/section-wrapper.component.toml"),
    ),
    (
        "hero.component.toml",
        include_str!("page_builder_components/standard/hero.component.toml"),
    ),
    (
        "text-block.component.toml",
        include_str!("page_builder_components/standard/text-block.component.toml"),
    ),
    (
        "cta.component.toml",
        include_str!("page_builder_components/standard/cta.component.toml"),
    ),
    (
        "content-feature.component.toml",
        include_str!("page_builder_components/standard/content-feature.component.toml"),
    ),
    (
        "blockquote-extended.component.toml",
        include_str!("page_builder_components/standard/blockquote-extended.component.toml"),
    ),
    (
        "you-tube-embed.component.toml",
        include_str!("page_builder_components/standard/you-tube-embed.component.toml"),
    ),
    (
        "logo-row.component.toml",
        include_str!("page_builder_components/standard/logo-row.component.toml"),
    ),
    (
        "card-grid.component.toml",
        include_str!("page_builder_components/standard/card-grid.component.toml"),
    ),
    (
        "accordion.component.toml",
        include_str!("page_builder_components/standard/accordion.component.toml"),
    ),
    (
        "summary-box.component.toml",
        include_str!("page_builder_components/standard/summary-box.component.toml"),
    ),
    (
        "table-of-contents.component.toml",
        include_str!("page_builder_components/standard/table-of-contents.component.toml"),
    ),
];

/// An enabled plugin the registry reads component files from.
#[derive(Debug, Clone)]
pub struct PluginComponentSource {
    /// The plugin's name.
    pub name: String,
    /// The plugin's directory: components are in `components/`, stylesheets
    /// and scripts under `static/`.
    pub dir: PathBuf,
}

/// Registry of available page builder components.
#[derive(Debug, Clone)]
pub struct ComponentRegistry {
    /// In registration order: standard, then plugins by name, files by name.
    components: Vec<ComponentDefinition>,
    /// Type name to (index, file it was read from).
    index: HashMap<String, (usize, String)>,
    /// The declared page root fields, in load order: plugins by name, files
    /// by name, fields in file order.
    root_fields: Vec<RootFieldDefinition>,
    /// The same fields without their source, for the shared field checks.
    root_field_defs: Vec<FieldDefinition>,
    /// Root field name to the file it was read from.
    root_files: HashMap<String, String>,
    /// Every class a root select option may add to `page_root.variant_classes`.
    root_classes: Vec<String>,
}

impl ComponentRegistry {
    /// A registry holding the standard components only.
    ///
    /// # Panics
    ///
    /// If a standard component file is invalid. They are compiled into the
    /// kernel and parsed by `the_standard_components_load` on every test run,
    /// so a failure here is a build defect, not a runtime condition.
    pub fn new() -> Self {
        // Infallible at runtime: see `# Panics`.
        #[allow(clippy::expect_used)]
        Self::standard().expect("the standard page builder components are valid")
    }

    fn standard() -> Result<Self> {
        let mut registry = Self {
            components: Vec::new(),
            index: HashMap::new(),
            root_fields: Vec::new(),
            root_field_defs: Vec::new(),
            root_files: HashMap::new(),
            root_classes: Vec::new(),
        };
        for (file, text) in STANDARD {
            let def =
                schema::parse_component(text, ComponentSource::Kernel, "/static/", &|_| false)
                    .with_context(|| format!("standard component {file}"))?;
            registry.insert(def, format!("kernel {file}"))?;
        }
        Ok(registry)
    }

    /// The standard components plus every component file each of `plugins`
    /// ships under `components/`.
    ///
    /// Plugins are read in name order and their files in file name order, so
    /// the editor's list is stable. Any invalid file, a stylesheet or script that is not
    /// there, or a type name declared twice is an error naming the file (and,
    /// for a duplicate, both declarations): the server does not start with a
    /// component it would render differently from what its author wrote.
    pub fn load(plugins: &[PluginComponentSource]) -> Result<Self> {
        let mut registry = Self::standard()?;
        let mut plugins: Vec<&PluginComponentSource> = plugins.iter().collect();
        plugins.sort_by(|a, b| a.name.cmp(&b.name));
        for plugin in plugins {
            for path in component_files(&plugin.dir)? {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                let static_dir = plugin.dir.join("static");
                let def = schema::parse_component(
                    &text,
                    ComponentSource::Plugin(plugin.name.clone()),
                    &format!("/static/plugins/{}/", plugin.name),
                    &|asset| static_dir.join(asset).is_file(),
                )
                .with_context(|| {
                    format!(
                        "plugin '{}': page builder component {}",
                        plugin.name,
                        path.display()
                    )
                })?;
                registry.insert(def, path.display().to_string())?;
            }
            for path in plugin_files(&plugin.dir, ".root.toml")? {
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                let declaration =
                    schema::parse_root(&text, ComponentSource::Plugin(plugin.name.clone()))
                        .with_context(|| {
                            format!(
                                "plugin '{}': page root file {}",
                                plugin.name,
                                path.display()
                            )
                        })?;
                registry.insert_root(declaration, path.display().to_string())?;
            }
        }
        Ok(registry)
    }

    fn insert_root(&mut self, declaration: schema::RootDeclaration, file: String) -> Result<()> {
        for root_field in declaration.fields {
            let name = root_field.field.name.clone();
            if let Some(existing_file) = self.root_files.get(&name) {
                let existing = self
                    .root_fields
                    .iter()
                    .find(|f| f.field.name == name)
                    .map(|f| f.source.to_string())
                    .unwrap_or_default();
                bail!(
                    "page root field '{name}' is declared twice: by {existing} ({existing_file}) \
                     and by {} ({file}). Rename one of them, or disable one of the plugins.",
                    root_field.source,
                );
            }
            // A default the field's own rules refuse would be put in every
            // page that leaves the field alone, so it is an error at load.
            if let Some(default) = &root_field.field.default {
                let mut errors = Vec::new();
                let fields = std::slice::from_ref(&root_field.field);
                validate::Checker {
                    location: "root",
                    component: "",
                    errors: &mut errors,
                }
                .check_props(
                    fields,
                    &serde_json::json!({ name.clone(): default }),
                    "",
                );
                if let Some(error) = errors.first() {
                    bail!(
                        "{} ({file}): page root field '{name}' has a default its own rules \
                         refuse: {}",
                        root_field.source,
                        error.message
                    );
                }
            }
            self.root_files.insert(name, file.clone());
            self.root_field_defs.push(root_field.field.clone());
            self.root_fields.push(root_field);
        }
        for class in declaration.classes {
            if !self.root_classes.contains(&class) {
                self.root_classes.push(class);
            }
        }
        Ok(())
    }

    /// The declared page root fields, in load order, each with its source.
    pub fn root_fields(&self) -> &[RootFieldDefinition] {
        &self.root_fields
    }

    /// The answer of `GET /api/v1/page-builder/components`: `data`, the
    /// components in the editor's order, and `root_fields`, the declared
    /// page root fields. The route serves exactly this, and the editor's
    /// fixture and the component round trip test pin it.
    ///
    /// A live component of a plugin this site does not run is left out.
    pub fn api_response(&self) -> serde_json::Value {
        let here: Vec<&ComponentDefinition> = self
            .components
            .iter()
            .filter(|def| !Self::is_absent_here(def))
            .collect();
        serde_json::json!({
            "data": here,
            "root_fields": self.root_fields(),
        })
    }

    /// The declared page root fields' definitions, in load order.
    pub fn root_field_definitions(&self) -> &[FieldDefinition] {
        &self.root_field_defs
    }

    /// Every class a page root select option may add.
    pub fn root_classes(&self) -> &[String] {
        &self.root_classes
    }

    fn insert(&mut self, def: ComponentDefinition, file: String) -> Result<()> {
        if let Some((existing, existing_file)) = self.index.get(&def.type_name) {
            let existing = &self.components[*existing];
            bail!(
                "page builder component type '{}' is declared twice: by {} ({existing_file}) \
                 and by {} ({file}). Rename one of them, or disable one of the plugins.",
                def.type_name,
                existing.source,
                def.source,
            );
        }
        self.index
            .insert(def.type_name.clone(), (self.components.len(), file));
        self.components.push(def);
        Ok(())
    }

    /// Get a component definition by type name.
    pub fn get(&self, type_name: &str) -> Option<&ComponentDefinition> {
        self.index.get(type_name).map(|(i, _)| &self.components[*i])
    }

    /// All component definitions, in registration order: the standard set in
    /// the editor's order, then each plugin's.
    pub fn all(&self) -> Vec<&ComponentDefinition> {
        self.components.iter().collect()
    }

    /// The number of registered components.
    pub fn len(&self) -> usize {
        self.components.len()
    }

    /// Whether the registry is empty (it never is: the standard set is always
    /// registered).
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }

    /// Refuse to start with a component whose template no directory on the
    /// template search path supplies.
    pub fn check_templates(&self, has_template: impl Fn(&str) -> bool) -> Result<()> {
        for def in self.components.iter().filter(|def| !def.live) {
            if !has_template(&def.template) {
                bail!(
                    "page builder component '{}' from {} needs the template '{}', and no \
                     directory on the template search path (the enabled plugins' templates/ \
                     and TEMPLATES_DIR) has it",
                    def.type_name,
                    def.source,
                    def.template
                );
            }
        }
        Ok(())
    }

    /// Refuse to start with a live component whose plugin does not implement
    /// the tap that draws it: `implements` says whether its manifest lists the
    /// tap, `exports` whether its compiled module holds it.
    pub fn check_live(
        &self,
        implements: impl Fn(&str) -> bool,
        exports: impl Fn(&str) -> bool,
    ) -> Result<()> {
        for def in &self.components {
            let ComponentSource::Plugin(plugin) = &def.source else {
                continue;
            };
            if !def.live {
                continue;
            }
            let missing = if !implements(plugin) {
                "list it in [taps] implements"
            } else if !exports(plugin) {
                "its manifest lists the tap, and its compiled module exports none"
            } else {
                continue;
            };
            let file = self
                .index
                .get(&def.type_name)
                .map(|(_, file)| file.as_str())
                .unwrap_or_default();
            bail!(
                "page builder component '{}' ({file}) has live = true, and {} does not \
                     implement {LIVE_TAP}, which draws it: {missing}",
                def.type_name,
                def.source,
            );
        }
        Ok(())
    }

    /// Whether any component is live, so a site without one looks no further.
    pub fn has_live(&self) -> bool {
        self.components.iter().any(|def| def.live)
    }

    /// Whether `def` is a live component of a plugin the current site does
    /// not run: there it is what a component of a disabled plugin is, a type
    /// nobody knows.
    pub fn is_absent_here(def: &ComponentDefinition) -> bool {
        match &def.source {
            ComponentSource::Plugin(plugin) if def.live => {
                !crate::plugin::site_plugins::active_here(plugin)
            }
            _ => false,
        }
    }

    /// Validate a Puck page JSON against the registry.
    ///
    /// Returns every error (empty = valid): unknown component types, values
    /// outside their field's type or limits, an image without alt text, a
    /// heading level of 1, zones nested deeper than [`MAX_ZONE_DEPTH`], and
    /// in the page root ([`Self::validate_root`]) a value outside its root
    /// field's rules or a key no enabled plugin declares.
    pub fn validate_page(&self, page: &serde_json::Value) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if let Some(root) = page.get("root") {
            self.validate_root(root, &mut errors);
        }
        let Some(content) = page.get("content") else {
            errors.push(page_error("page data needs a content list"));
            return errors;
        };
        let Some(content) = content.as_array() else {
            errors.push(page_error("content must be a list of components"));
            return errors;
        };
        // Whether a component already holds the page's one level 1 heading.
        let mut heading_taken = false;
        for (i, component) in content.iter().enumerate() {
            self.validate_component(
                &format!("content[{i}]"),
                component,
                0,
                &mut heading_taken,
                &mut errors,
            );
        }
        // The references one page may hold: past either limit the page
        // would draw without some of them, so the save says so instead.
        if let Ok(parsed) =
            serde_json::from_value::<crate::content::page_builder::PuckPage>(page.clone())
        {
            for message in crate::content::page_builder::reference_limit_errors(&parsed, self) {
                errors.push(page_error(&message));
            }
            let live = crate::content::page_builder::count_live_blocks(&parsed, self);
            if let Some(message) = crate::content::page_builder::live_limit_error(live) {
                errors.push(page_error(&message));
            }
        }
        errors
    }

    /// The refusal of a save whose page builder fields together hold more live
    /// blocks than the one page that shows them draws, and the field it is for.
    /// `pages` are the item's page builder values, each with its field's name
    /// and whether this save changes it. `None` when it changes none that holds
    /// a live block, or when one field is past the limit by itself, which
    /// [`Self::validate_page`] says.
    pub fn live_limit_across<'a>(
        &self,
        pages: impl IntoIterator<Item = (&'a str, &'a serde_json::Value, bool)>,
    ) -> Option<(&'a str, FieldError)> {
        use crate::content::page_builder::{MAX_LIVE_BLOCKS, PuckPage, count_live_blocks};
        use serde::Deserialize as _;
        if !self.has_live() {
            return None;
        }
        let count =
            |page| PuckPage::deserialize(page).map_or(0, |page| count_live_blocks(&page, self));
        let mut total = 0;
        let mut last_changed = None;
        let mut unchanged = Vec::new();
        for (field, page, changed) in pages {
            if !changed {
                unchanged.push(page);
                continue;
            }
            let held = count(page);
            if held > MAX_LIVE_BLOCKS {
                return None;
            }
            total += held;
            if held > 0 {
                last_changed = Some(field);
            }
        }
        // The other fields count only beside a changed one that holds some.
        last_changed?;
        total += unchanged.into_iter().map(count).sum::<usize>();
        let message = crate::content::page_builder::live_limit_error(total)?;
        Some((last_changed?, page_error(&message)))
    }

    /// Check a page's `root` against the declared root fields.
    ///
    /// Both shapes the editor's Puck may write are read: values directly
    /// under `root`, as the stored pages have them, and under `root.props`,
    /// as current Puck versions keep them ([`root_values`]). `title` is the
    /// built in root field and must be text. Any other key no enabled plugin
    /// declares is refused, so a misspelt name or a value meant for a disabled
    /// plugin is not saved silently. Only a write checks this: a stored page
    /// is never validated to render, and an unknown key is simply not handed
    /// to templates.
    pub fn validate_root(&self, root: &serde_json::Value, errors: &mut Vec<FieldError>) {
        let push = |field: &str, message: String, errors: &mut Vec<FieldError>| {
            errors.push(FieldError {
                location: "root".to_string(),
                component: String::new(),
                field: field.to_string(),
                message,
            });
        };
        if root.is_null() {
            return;
        }
        if !root.is_object() {
            push("", "the page root must be an object".to_string(), errors);
            return;
        }
        if let Some(props) = root.get("props")
            && !props.is_object()
            && !props.is_null()
        {
            push("props", "must be an object".to_string(), errors);
            return;
        }
        let values = root_values(root);
        if let Some(title) = values.get("title")
            && !title.is_string()
            && !title.is_null()
        {
            push("title", "must be text".to_string(), errors);
        }
        for key in values.keys() {
            if key != "title" && !self.root_files.contains_key(key) {
                push(
                    key,
                    format!("'{key}' is not a page root field any enabled plugin declares"),
                    errors,
                );
            }
        }
        validate::Checker {
            location: "root",
            component: "",
            errors,
        }
        .check_props(
            &self.root_field_defs,
            &serde_json::Value::Object(values),
            "",
        );
    }

    fn validate_component(
        &self,
        location: &str,
        component: &serde_json::Value,
        depth: usize,
        heading_taken: &mut bool,
        errors: &mut Vec<FieldError>,
    ) {
        let type_name = component.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let push = |field: &str, message: String, errors: &mut Vec<FieldError>| {
            errors.push(FieldError {
                location: location.to_string(),
                component: type_name.to_string(),
                field: field.to_string(),
                message,
            });
        };
        if depth > MAX_ZONE_DEPTH {
            push(
                "",
                format!("zones are nested more than {MAX_ZONE_DEPTH} deep"),
                errors,
            );
            return;
        }
        let props = component.get("props").unwrap_or(&serde_json::Value::Null);
        if !props.is_null() && !props.is_object() {
            push("", "props must be an object".to_string(), errors);
            return;
        }

        match self.get(type_name).filter(|def| !Self::is_absent_here(def)) {
            None => push("", format!("unknown component type '{type_name}'"), errors),
            Some(def) => {
                // A component that may be the page heading may hold level 1,
                // once on the page: the field check below is given level 2 in
                // its place, and the page's one level 1 is counted here.
                let level = props.get("headingLevel").and_then(|l| l.as_u64());
                let mut checked = std::borrow::Cow::Borrowed(props);
                if def.page_heading && level == Some(1) {
                    if *heading_taken {
                        push(
                            "headingLevel",
                            "the page already has a level 1 heading; only one component may be it"
                                .to_string(),
                            errors,
                        );
                    }
                    *heading_taken = true;
                    let mut patched = props.clone();
                    patched["headingLevel"] = serde_json::Value::from(2);
                    checked = std::borrow::Cow::Owned(patched);
                }
                validate::Checker {
                    location,
                    component: type_name,
                    errors,
                }
                .check_props(&def.fields, &checked, "");

                // The checks that predate field definitions, by prop name, for
                // the props a definition does not declare with a type of its own.
                if def.field("headingLevel").is_none()
                    && let Some(level) = level
                    && !(2..=6).contains(&level)
                    && !(def.page_heading && level == 1)
                {
                    push(
                        "headingLevel",
                        "must be a heading level from 2 to 6 (the page title is the level 1 heading)"
                            .to_string(),
                        errors,
                    );
                }
                if let Some(url) = props.get("imageUrl").and_then(|u| u.as_str())
                    && !url.is_empty()
                    && !def.field("imageUrl").is_some_and(|f| f.decorative)
                {
                    let is_decorative = props
                        .get("isDecorative")
                        .and_then(|d| d.as_bool())
                        .unwrap_or(false);
                    let has_alt = props
                        .get("imageAlt")
                        .and_then(|a| a.as_str())
                        .is_some_and(|a| !a.trim().is_empty());
                    if !is_decorative && !has_alt {
                        push(
                            "imageAlt",
                            "an image needs alt text, or isDecorative must be true (WCAG 1.1.1)"
                                .to_string(),
                            errors,
                        );
                    }
                }
            }
        }

        // Recurse into zones
        if let Some(zones) = component.get("zones").and_then(|z| z.as_object()) {
            for (zone, children) in zones {
                if let Some(arr) = children.as_array() {
                    for (j, child) in arr.iter().enumerate() {
                        self.validate_component(
                            &format!("{location}.zones.{zone}[{j}]"),
                            child,
                            depth + 1,
                            heading_taken,
                            errors,
                        );
                    }
                }
            }
        }
    }
}

impl Default for ComponentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn page_error(message: &str) -> FieldError {
    FieldError {
        location: String::new(),
        component: String::new(),
        field: String::new(),
        message: message.to_string(),
    }
}

/// A page root's values, from either shape Puck writes: directly under
/// `root` (the stored shape, and older Puck versions'), and under
/// `root.props` (current Puck versions'). A key in both takes the value
/// under `props`. Anything that is not an object holds no values.
pub fn root_values(root: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut values = serde_json::Map::new();
    let Some(obj) = root.as_object() else {
        return values;
    };
    for (key, value) in obj {
        if key != "props" {
            values.insert(key.clone(), value.clone());
        }
    }
    if let Some(props) = obj.get("props").and_then(|p| p.as_object()) {
        for (key, value) in props {
            values.insert(key.clone(), value.clone());
        }
    }
    values
}

/// The `*.component.toml` files under `dir/components`, sorted by name. A
/// plugin without the directory has none.
fn component_files(dir: &Path) -> Result<Vec<PathBuf>> {
    plugin_files(dir, ".component.toml")
}

/// The files under `dir/components` whose names end in `suffix`, sorted by
/// name.
fn plugin_files(dir: &Path, suffix: &str) -> Result<Vec<PathBuf>> {
    let components = dir.join("components");
    if !components.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&components)
        .with_context(|| format!("failed to read {}", components.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(suffix))
        })
        .collect();
    files.sort();
    Ok(files)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_standard_components_load() {
        ComponentRegistry::standard().unwrap();
    }

    #[test]
    fn registry_has_all_12_components() {
        let registry = ComponentRegistry::new();
        assert_eq!(registry.len(), 13); // 12 + TableOfContents
        for name in [
            "Hero",
            "Columns",
            "TextBlock",
            "CardGrid",
            "Cta",
            "Accordion",
            "ContentFeature",
            "LogoRow",
            "SummaryBox",
            "SectionWrapper",
            "BlockquoteExtended",
            "YouTubeEmbed",
            "TableOfContents",
        ] {
            let def = registry.get(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(def.source, ComponentSource::Kernel);
            assert_eq!(def.template, format!("pb/{}.html", to_kebab_case(name)));
        }
    }

    #[test]
    fn the_standard_set_is_in_editor_order() {
        let registry = ComponentRegistry::new();
        let order: Vec<&str> = registry
            .all()
            .iter()
            .map(|d| d.type_name.as_str())
            .collect();
        assert_eq!(&order[..3], &["Columns", "SectionWrapper", "Hero"]);
        assert_eq!(order.last(), Some(&"TableOfContents"));
    }

    #[test]
    fn validate_page_catches_unknown_component() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [ { "type": "NonexistentWidget", "props": {} } ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].message.contains("NonexistentWidget"));
        assert_eq!(errors[0].location, "content[0]");
    }

    #[test]
    fn validate_page_catches_h1_heading() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [ { "type": "Cta", "props": { "headingLevel": 1 } } ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "headingLevel");
    }

    #[test]
    fn a_heading_level_past_six_is_refused_on_save() {
        let registry = ComponentRegistry::new();
        let page =
            json!({ "content": [ { "type": "TextBlock", "props": { "headingLevel": 7 } } ] });
        assert!(!registry.validate_page(&page).is_empty());
    }

    #[test]
    fn a_hero_may_be_the_page_heading() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [ { "type": "Hero", "props": { "headingLevel": 1 } } ] });
        assert!(registry.validate_page(&page).is_empty());
        // Level 0 is still no level.
        let page = json!({ "content": [ { "type": "Hero", "props": { "headingLevel": 0 } } ] });
        assert!(!registry.validate_page(&page).is_empty());
    }

    #[test]
    fn a_second_page_heading_is_refused_with_a_field_error() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "Hero", "props": { "headingLevel": 1 } },
            { "type": "Hero", "props": { "headingLevel": 2 } },
            { "type": "Hero", "props": { "headingLevel": 1 } }
        ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].location, "content[2]");
        assert_eq!(errors[0].field, "headingLevel");
        assert!(
            errors[0].message.contains("already has a level 1 heading"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_page_heading_in_a_zone_counts_too() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "Hero", "props": { "headingLevel": 1 } },
            { "type": "Columns", "props": {}, "zones": {
                "zone-0": [ { "type": "Hero", "props": { "headingLevel": 1 } } ] } }
        ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].location.contains("zones"), "{errors:?}");
    }

    #[test]
    fn a_quote_with_an_avatar_and_no_alt_saves() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [ { "type": "BlockquoteExtended", "props": {
            "text": "Fine.", "attribution": "Ada", "imageUrl": "/files/ada.jpg"
        } } ] });
        assert!(registry.validate_page(&page).is_empty());
    }

    const GALLERY: &str = r#"
type = "Gallery"
label = "Gallery"
category = "content"
[[fields]]
name = "slides"
type = "list"
[[fields.fields]]
name = "photo"
type = "image"
[[fields.fields]]
name = "flourish"
type = "image"
decorative = true
"#;

    #[test]
    fn a_declared_image_in_a_list_needs_alt_unless_declared_decorative() {
        let dir = plugin_dir("gallery", &[("components/gallery.component.toml", GALLERY)]);
        let registry = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }])
        .unwrap();
        let page = |slide: serde_json::Value| json!({ "content": [ { "type": "Gallery", "props": { "slides": [slide] } } ] });
        let errors = registry.validate_page(&page(json!({ "photo": { "src": "/a.jpg" } })));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "slides[0].photo.alt");
        // The same image with alt text, or marked decorative in the value.
        assert!(
            registry
                .validate_page(&page(
                    json!({ "photo": { "src": "/a.jpg", "alt": "A lake" } })
                ))
                .is_empty()
        );
        assert!(
            registry
                .validate_page(&page(
                    json!({ "photo": { "src": "/a.jpg", "decorative": true } })
                ))
                .is_empty()
        );
        // A field declared decorative needs neither.
        assert!(
            registry
                .validate_page(&page(json!({ "flourish": { "src": "/a.jpg" } })))
                .is_empty()
        );
        std::fs::remove_dir_all(dir).ok();
    }
    #[test]
    fn validate_page_catches_missing_alt() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "ContentFeature", "props": { "imageUrl": "/img/photo.jpg" } }
        ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.contains("alt text"));
    }

    #[test]
    fn validate_page_allows_decorative_image() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "ContentFeature", "props": { "imageUrl": "/img/bg.jpg", "isDecorative": true } }
        ] });
        assert!(registry.validate_page(&page).is_empty());
    }

    #[test]
    fn validate_valid_page() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "Hero", "props": { "title": "Hello", "variant": "standard" } },
            { "type": "TextBlock", "props": { "content": "Some text" } }
        ] });
        assert!(registry.validate_page(&page).is_empty());
    }

    #[test]
    fn an_unknown_variant_is_refused_in_a_zone() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "Columns", "props": { "layout": "1/2+1/2" }, "zones": {
                "zone-0": [ { "type": "Cta", "props": { "variant": "blinking" } } ]
            } }
        ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].location, "content[0].zones.zone-0[0]");
        assert_eq!(errors[0].field, "variant");
        assert!(errors[0].message.contains("blinking"));
    }

    #[test]
    fn a_javascript_url_is_refused() {
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "Hero", "props": { "ctaText": "Go", "ctaUrl": "javascript:alert(1)" } }
        ] });
        let errors = registry.validate_page(&page);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "ctaUrl");
    }

    #[test]
    fn a_legacy_style_prop_still_validates() {
        // Pages saved before variants replaced the inline style props.
        let registry = ComponentRegistry::new();
        let page = json!({ "content": [
            { "type": "Hero", "props": { "title": "x", "backgroundColor": "#123456" } },
            { "type": "Columns", "props": { "layout": "1/2+1/2", "gap": "3rem" } },
            { "type": "SectionWrapper", "props": { "backgroundColor": "red" } },
            { "type": "Cta", "props": { "backgroundColor": "blue" } }
        ] });
        assert!(registry.validate_page(&page).is_empty());
    }

    fn plugin_dir(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "trovato-pb-registry-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        for (rel, body) in files {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        dir
    }

    const PROMO: &str = r#"
type = "Promo"
label = "Promo"
category = "marketing"
stylesheets = ["promo.css"]
[[fields]]
name = "title"
type = "text"
max_length = 10
required = true
"#;

    #[test]
    fn a_plugin_component_is_registered_with_its_stylesheet_url() {
        let dir = plugin_dir(
            "ok",
            &[
                ("components/promo.component.toml", PROMO),
                ("static/promo.css", ".promo{}"),
            ],
        );
        let registry = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }])
        .unwrap();
        let def = registry.get("Promo").unwrap();
        assert_eq!(def.source, ComponentSource::Plugin("site".into()));
        assert_eq!(def.stylesheets, vec!["/static/plugins/site/promo.css"]);
        assert_eq!(registry.all().last().unwrap().type_name, "Promo");

        let errors = registry.validate_page(&json!({ "content": [
            { "type": "Promo", "props": { "title": "far too long a title" } },
            { "type": "Promo", "props": {} }
        ] }));
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].message.contains("at most 10 characters"));
        assert_eq!(errors[1].message, "is required");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn two_plugins_declaring_one_type_are_refused_naming_both() {
        let a = plugin_dir(
            "dup-a",
            &[
                ("components/promo.component.toml", PROMO),
                ("static/promo.css", ""),
            ],
        );
        let b = plugin_dir(
            "dup-b",
            &[
                ("components/promo.component.toml", PROMO),
                ("static/promo.css", ""),
            ],
        );
        let err = ComponentRegistry::load(&[
            PluginComponentSource {
                name: "alpha".into(),
                dir: a.clone(),
            },
            PluginComponentSource {
                name: "beta".into(),
                dir: b.clone(),
            },
        ])
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("plugin 'alpha'"), "{msg}");
        assert!(msg.contains("plugin 'beta'"), "{msg}");
        assert!(msg.contains("'Promo'"), "{msg}");
        std::fs::remove_dir_all(a).ok();
        std::fs::remove_dir_all(b).ok();
    }

    #[test]
    fn a_plugin_cannot_replace_a_standard_component() {
        let dir = plugin_dir(
            "hero",
            &[(
                "components/hero.component.toml",
                "type = \"Hero\"\nlabel = \"Mine\"\ncategory = \"c\"\n",
            )],
        );
        let err = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }])
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("the kernel") && msg.contains("plugin 'site'"),
            "{msg}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// The registry built from one component file of a plugin `site`, whose
    /// directory holds `static/live.js`.
    fn one_live_file(tag: &str, rest: &str) -> Result<ComponentRegistry> {
        let text = format!("type = \"Seats\"\nlabel = \"Seats\"\ncategory = \"c\"\n{rest}");
        let dir = plugin_dir(
            tag,
            &[
                ("components/seats.component.toml", text.as_str()),
                ("static/live.js", "export {};"),
            ],
        );
        let registry = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }]);
        std::fs::remove_dir_all(dir).ok();
        registry
    }

    /// **B651.** A live component is drawn by its plugin's code, so it needs
    /// no template; a `template` or `zones` beside `live = true` is refused at
    /// boot, naming the file.
    #[test]
    fn a_live_component_has_no_template_and_no_zones() {
        let registry = one_live_file("live-ok", "live = true\nscripts = [\"live.js\"]\n").unwrap();
        let def = registry.get("Seats").unwrap();
        assert!(def.live);
        assert_eq!(def.scripts, vec!["/static/plugins/site/live.js"]);
        registry
            .check_templates(|name| name != "pb/seats.html" && !name.is_empty())
            .expect("a live component needs no template");

        for (tag, rest, key) in [
            (
                "live-template",
                "live = true\ntemplate = \"pb/x.html\"\n",
                "template",
            ),
            ("live-zones", "live = true\nzones = [\"main\"]\n", "zones"),
            ("live-no-zones", "live = true\nzones = []\n", "zones"),
        ] {
            let err = one_live_file(tag, rest).unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains("seats.component.toml"), "{msg}");
            assert!(msg.contains("live = true") && msg.contains(key), "{msg}");
        }
    }

    /// **B651.** A live component of a plugin that does not implement
    /// `tap_component` stops the boot, naming the plugin and the file.
    #[test]
    fn a_live_component_needs_the_tap() {
        let registry = one_live_file("live-tap", "live = true\n").unwrap();
        registry
            .check_live(|plugin| plugin == "site", |plugin| plugin == "site")
            .expect("the plugin implements the tap");
        let unlisted = registry.check_live(|_| false, |_| true).unwrap_err();
        let msg = format!("{unlisted:#}");
        assert!(msg.contains("plugin 'site'"), "{msg}");
        assert!(msg.contains("tap_component"), "{msg}");
        assert!(msg.contains("seats.component.toml"), "{msg}");
        let not_exported = registry.check_live(|_| true, |_| false).unwrap_err();
        let msg = format!("{not_exported:#}");
        assert!(msg.contains("exports none"), "{msg}");
        assert!(msg.contains("seats.component.toml"), "{msg}");
        ComponentRegistry::new()
            .check_live(|_| false, |_| false)
            .expect("no standard component is live");
    }

    /// **B651.** A script that is not there, or is not a `.js` file under the
    /// plugin's `static/`, stops the boot naming the file, live or not.
    #[test]
    fn a_component_script_is_checked_at_boot() {
        for (tag, rest, needle) in [
            ("script-gone", "scripts = [\"gone.js\"]\n", "gone.js"),
            ("script-climb", "scripts = [\"../live.js\"]\n", "../live.js"),
            (
                "script-css",
                "live = true\nscripts = [\"live.css\"]\n",
                "live.css",
            ),
        ] {
            let msg = format!("{:#}", one_live_file(tag, rest).unwrap_err());
            assert!(msg.contains("seats.component.toml"), "{msg}");
            assert!(msg.contains(needle), "{msg}");
        }
        let registry = one_live_file("script-plain", "scripts = [\"live.js\"]\n").unwrap();
        let def = registry.get("Seats").unwrap();
        assert!(
            !def.live,
            "a component with a template may have scripts too"
        );
        assert_eq!(def.scripts, vec!["/static/plugins/site/live.js"]);
    }

    const FOOTER_ROOT: &str = r#"
classes = ["page--no-footer-cta"]
[[fields]]
name = "footer_mode"
type = "select"
default = "default"
options = [
  { value = "default" },
  { value = "hide", class = "page--no-footer-cta" },
  { value = "custom" },
]
[[fields]]
name = "footer_text"
type = "rich_text"
max_length = 20
"#;

    fn root_registry(tag: &str) -> (ComponentRegistry, PathBuf) {
        let dir = plugin_dir(tag, &[("components/page.root.toml", FOOTER_ROOT)]);
        let registry = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }])
        .unwrap();
        (registry, dir)
    }

    #[test]
    fn a_plugin_declares_page_root_fields() {
        let (registry, dir) = root_registry("root-ok");
        let names: Vec<&str> = registry
            .root_fields()
            .iter()
            .map(|f| f.field.name.as_str())
            .collect();
        assert_eq!(names, vec!["footer_mode", "footer_text"]);
        assert_eq!(
            registry.root_fields()[0].source,
            ComponentSource::Plugin("site".into())
        );
        assert_eq!(registry.root_classes(), ["page--no-footer-cta"]);
        // The standard registry declares none.
        assert!(ComponentRegistry::new().root_fields().is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn root_values_are_validated_in_either_shape() {
        let (registry, dir) = root_registry("root-validate");
        let valid = [
            json!({ "content": [], "root": { "title": "T", "footer_mode": "hide" } }),
            json!({ "content": [], "root": { "props": { "title": "T", "footer_mode": "custom", "footer_text": "Hi" } } }),
            json!({ "content": [], "root": {} }),
            json!({ "content": [] }),
        ];
        for page in &valid {
            assert!(registry.validate_page(page).is_empty(), "{page}");
        }

        for (page, field, needle) in [
            (
                json!({ "content": [], "root": { "footer_mode": "blink" } }),
                "footer_mode",
                "'blink' is not one of: default, hide, custom",
            ),
            (
                json!({ "content": [], "root": { "props": { "footer_text": "x".repeat(21) } } }),
                "footer_text",
                "at most 20 characters",
            ),
            (
                json!({ "content": [], "root": { "title": "T", "colour": "red" } }),
                "colour",
                "not a page root field",
            ),
            (
                json!({ "content": [], "root": { "title": 3 } }),
                "title",
                "must be text",
            ),
        ] {
            let errors = registry.validate_page(&page);
            assert_eq!(errors.len(), 1, "{page}: {errors:?}");
            assert_eq!(errors[0].location, "root");
            assert_eq!(errors[0].component, "");
            assert_eq!(errors[0].field, field);
            assert!(errors[0].message.contains(needle), "{errors:?}");
            assert!(
                errors[0]
                    .to_string()
                    .starts_with(&format!("root: {field}: "))
            );
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_root_key_without_a_declaring_plugin_is_refused_on_save() {
        // The plugin that declared it is disabled: the standard registry.
        let registry = ComponentRegistry::new();
        let errors = registry.validate_page(&json!({
            "content": [], "root": { "title": "T", "footer_mode": "hide" }
        }));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "footer_mode");
    }

    #[test]
    fn two_plugins_declaring_one_root_field_are_refused_naming_both() {
        let a = plugin_dir("root-dup-a", &[("components/page.root.toml", FOOTER_ROOT)]);
        let b = plugin_dir(
            "root-dup-b",
            &[(
                "components/other.root.toml",
                "[[fields]]\nname = \"footer_text\"\ntype = \"text\"\n",
            )],
        );
        let err = ComponentRegistry::load(&[
            PluginComponentSource {
                name: "beta".into(),
                dir: b.clone(),
            },
            PluginComponentSource {
                name: "alpha".into(),
                dir: a.clone(),
            },
        ])
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("page root field 'footer_text'"), "{msg}");
        assert!(msg.contains("plugin 'alpha'"), "{msg}");
        assert!(msg.contains("plugin 'beta'"), "{msg}");
        std::fs::remove_dir_all(a).ok();
        std::fs::remove_dir_all(b).ok();
    }

    #[test]
    fn a_root_field_cannot_redeclare_title_or_default_outside_its_rules() {
        let dir = plugin_dir(
            "root-title",
            &[(
                "components/page.root.toml",
                "[[fields]]\nname = \"title\"\ntype = \"text\"\n",
            )],
        );
        let err = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }])
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("reserved") && msg.contains("plugin 'site'"),
            "{msg}"
        );
        std::fs::remove_dir_all(dir).ok();

        let dir = plugin_dir(
            "root-default",
            &[(
                "components/page.root.toml",
                "[[fields]]\nname = \"mode\"\ntype = \"select\"\ndefault = \"z\"\noptions = [{ value = \"a\" }]\n",
            )],
        );
        let err = ComponentRegistry::load(&[PluginComponentSource {
            name: "site".into(),
            dir: dir.clone(),
        }])
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("default its own rules refuse"), "{msg}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn root_values_read_both_shapes_props_first() {
        let values =
            root_values(&json!({ "title": "flat", "a": 1, "props": { "title": "nested" } }));
        assert_eq!(values["title"], "nested");
        assert_eq!(values["a"], 1);
        assert!(!values.contains_key("props"));
        assert!(root_values(&json!("x")).is_empty());
    }

    #[test]
    fn a_missing_template_is_named() {
        let registry = ComponentRegistry::new();
        let err = registry
            .check_templates(|t| t != "pb/hero.html")
            .unwrap_err();
        assert!(err.to_string().contains("pb/hero.html"), "{err}");
        registry.check_templates(|_| true).unwrap();
    }

    /// The editor's tests run against `standard-registry.json`, the standard
    /// registry exactly as `/api/v1/page-builder/components` serves it, so the
    /// editor is tested against what the kernel declares. Regenerate with
    /// `TROVATO_UPDATE_FIXTURES=1 cargo test -p trovato-kernel --lib editor_fixture`.
    #[test]
    fn the_editor_fixture_is_the_standard_registry() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../plugins/trovato_page_builder/editor/src/__fixtures__/standard-registry.json",
        );
        let registry = ComponentRegistry::new();
        let mut current = serde_json::to_string_pretty(&registry.api_response()).unwrap();
        current.push('\n');
        if std::env::var_os("TROVATO_UPDATE_FIXTURES").is_some() {
            std::fs::write(&path, &current).unwrap();
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            committed == current,
            "{} is out of date; regenerate it with TROVATO_UPDATE_FIXTURES=1",
            path.display()
        );
    }
}
