//! Puck-based page builder renderer.
//!
//! Parses Puck JSON component trees and renders them to HTML using Tera
//! templates. Each component's definition in the [`ComponentRegistry`] names
//! its template, resolved on the kernel's template search path, so a plugin's
//! `templates/` directory or a theme on `TEMPLATES_DIR` supplies it.
//! Zone-based nesting allows arbitrary component composition (e.g., Columns
//! containing CTA + TextBlock children).
//!
//! A template receives the component's declared fields only, each normalized
//! to its type: a select value outside its options, an unsafe URL or a value
//! of the wrong type is left out, so the template's own default applies. It
//! also receives `variant_classes`, the classes the chosen select options add,
//! every one from the component's declared `classes`.
//!
//! The page's root values (the built in `title` and every page root field
//! the enabled plugins declare) are normalized the same way, declared
//! defaults filled in, into [`RenderedPage::root`]: what page, region and
//! tile templates receive as `page_root` ([`page_root_values`]).
//!
//! A component that cannot be drawn (its template errors or is missing, or
//! it fails the accessibility checks) hides only itself: the rest of the
//! page, its zone siblings included, renders. A viewer who may compose
//! layouts sees a placeholder in its place, `pb/render-error.html`, naming
//! the component; anyone else sees nothing there. The failure is logged once,
//! with the component type (the caller's span carries the item id).
//!
//! Security: each component is sanitized individually via Ammonia before
//! assembly, and the allowlist carries no `style` attribute: a component
//! expresses a variant as a declared class, never as inline CSS. The page
//! wrapper template is kernel-controlled and trusted.
//!
//! The markup the kernel drew for a reference (a gather listing's `html`, an
//! item's `rendered`) is its own, drawn and cleaned by the display layer, and
//! is not cleaned again, which would strip the `data-` attributes and
//! buttons its behaviours need. A template receives a marker in its place
//! (`Drawn`): random for each render, made of a private use character
//! [`Policy::PageBuilder`](crate::content::Policy::PageBuilder) keeps only as
//! text. Once the page is assembled, a marker standing as a text node of its
//! own is replaced with the markup, its ids prefixed `pb-`; any other marker,
//! one an editor typed included, is removed.

/// Permission to compose page layouts.
pub const USE_PAGE_BUILDER: &str = "use page builder";

/// Whether this writer may change a layout.
pub fn may_edit_layout(user: &crate::tap::UserContext) -> bool {
    user.can(USE_PAGE_BUILDER)
}

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::page_builder_components::{
    ComponentDefinition, ComponentRegistry, FieldDefinition, FieldError, FieldKind, MAX_ZONE_DEPTH,
    ReferenceTarget, is_safe_url, root_values,
};

/// Regex for extracting heading levels from rendered HTML.
// Infallible: hard-coded valid regex pattern — Regex::new cannot fail here.
#[allow(clippy::expect_used)]
static HEADING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<h([2-6])[^>]*>").expect("hard-coded regex"));

/// Regex for rewriting Markdown heading levels.
// Infallible: hard-coded valid regex pattern — Regex::new cannot fail here.
#[allow(clippy::expect_used)]
static MD_HEADING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(#{1,6})\s").expect("hard-coded regex"));

/// The standard components' stylesheet, linked whenever a page builder
/// component renders.
pub const STANDARD_STYLESHEET: &str = "/static/css/page-builder.css";

tokio::task_local! {
    /// The item whose page builder field is being drawn, set around the draw
    /// by the item's display, so the log line of a component that cannot be
    /// drawn names it.
    pub static RENDERING_ITEM: Option<uuid::Uuid>;
}

/// The item [`RENDERING_ITEM`] names, if a draw is under way for one.
fn rendering_item() -> Option<uuid::Uuid> {
    RENDERING_ITEM.try_with(|id| *id).ok().flatten()
}

/// The template drawn in place of a component that could not be drawn, for a
/// viewer who may compose layouts.
pub const RENDER_ERROR_TEMPLATE: &str = "pb/render-error.html";

/// The most live blocks one page holds (B651): each is drawn by plugin code
/// on every view.
pub const MAX_LIVE_BLOCKS: usize = 20;

/// Maximum zone depth to prevent infinite recursion from malformed JSON.
const MAX_RECURSION_DEPTH: usize = MAX_ZONE_DEPTH;

/// A full Puck page as stored in the database.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PuckPage {
    /// Page-level metadata.
    pub root: Option<PuckRoot>,
    /// Top-level component list.
    pub content: Vec<PuckComponent>,
}

/// Page-level values from Puck's root config.
///
/// `title` is built in. Every other key is kept in `fields` as stored, in
/// either shape the editor's Puck may write (directly under `root`, or under
/// `root.props`); [`PuckRoot::values`] reads both. Nothing here is validated:
/// a stored page always renders, and only the values a page root field
/// declares reach a template ([`page_root_values`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PuckRoot {
    /// Page title (may be used by the page template).
    #[serde(default)]
    pub title: Option<String>,
    /// Every other root key, as stored.
    #[serde(flatten)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

impl PuckRoot {
    /// The root's values, `title` included, from either stored shape: a key
    /// under `props` takes precedence over the same key directly under root.
    pub fn values(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut flat = self.fields.clone();
        if let Some(title) = &self.title {
            flat.insert("title".into(), serde_json::Value::String(title.clone()));
        }
        root_values(&serde_json::Value::Object(flat))
    }
}

/// A single Puck component with optional child zones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PuckComponent {
    /// PascalCase component type name (e.g., `"Hero"`, `"Columns"`, `"CardGrid"`).
    #[serde(rename = "type")]
    pub component_type: String,
    /// Component-specific properties (arbitrary JSON object).
    #[serde(default)]
    pub props: serde_json::Value,
    /// Named drop zones containing child components.
    #[serde(default)]
    pub zones: HashMap<String, Vec<PuckComponent>>,
}

/// What a page renders to: the HTML, the stylesheets the components that
/// rendered declared, each once, in first-use order, and the page's root
/// values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderedPage {
    /// The concatenated, sanitized component HTML.
    pub html: String,
    /// Stylesheet URLs the page must link for this HTML.
    pub stylesheets: Vec<String>,
    /// ES module URLs the page must attach for this HTML: those the
    /// components that rendered declared, the behaviours the rows of its
    /// gather references need, and their spreads' modules.
    pub scripts: Vec<String>,
    /// The page's root values as templates receive them, `page_root`: see
    /// [`page_root_values`].
    pub root: serde_json::Map<String, serde_json::Value>,
    /// The HTML holds the page's level 1 heading (a component declared
    /// `page_heading` at `headingLevel` 1), so the `full` lens leaves out
    /// its own title heading.
    pub has_page_heading: bool,
}

/// A reference a page's components hold, to be resolved before rendering.
///
/// Two references are one only when everything that decides what they show
/// is the same: an item through two lenses, or a gather at two row limits or
/// with two sets of arguments, are resolved apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReferenceKey {
    /// What it refers to.
    pub target: ReferenceTarget,
    /// The item UUID or gather query id, as stored.
    pub id: String,
    /// For a gather, how many rows the template receives.
    pub limit: u32,
    /// For an item, the lens its `rendered` is drawn through: the
    /// component's `lens` field when it has a value, else the reference
    /// field's declared `lens`, else `summary`. `None` for a gather.
    pub lens: Option<String>,
    /// For a gather, the arguments the reference gives it, by the gather's
    /// argument name; empty for an item and for a gather given none.
    pub args: BTreeMap<String, GatherArgument>,
}

/// The lens an item reference is drawn through when nothing names one.
pub const DEFAULT_REFERENCE_LENS: &str = "summary";

/// The most item references one page resolves: one batch loads, checks and
/// draws them all, so the limit bounds the batch, not a query count.
pub const MAX_ITEM_REFERENCES: usize = 200;

/// The most gather references one page resolves: each runs its own query.
pub const MAX_GATHER_REFERENCES: usize = 20;

/// One argument a gather reference gives its gather: a fixed value, or a
/// field of the item the page belongs to, read after that item's field
/// access filter (`{ "from": "item.<field>" }`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GatherArgument {
    /// The value, as a URL argument would give it.
    Fixed(String),
    /// A field of the page's item.
    From {
        /// `item.<field>`.
        from: String,
    },
}

impl GatherArgument {
    /// The page item's field this argument reads, for a `from` argument.
    pub fn from_field(&self) -> Option<&str> {
        match self {
            Self::Fixed(_) => None,
            Self::From { from } => {
                from.strip_prefix(crate::settings_schema::validate::FROM_ITEM_PREFIX)
            }
        }
    }
}

/// A reference field's stored value read as its id and, for a gather, its
/// arguments: a string id, or `{ "id": …, "args": { … } }`. Arguments that
/// do not read as [`GatherArgument`]s are left out, as the save refuses them.
pub fn reference_parts(
    target: ReferenceTarget,
    value: &serde_json::Value,
) -> Option<(&str, BTreeMap<String, GatherArgument>)> {
    match (target, value) {
        (_, serde_json::Value::String(id)) => {
            Some((id.as_str(), BTreeMap::new())).filter(|(id, _)| !id.is_empty())
        }
        (ReferenceTarget::Gather, serde_json::Value::Object(map)) => {
            let id = map.get("id")?.as_str().filter(|s| !s.is_empty())?;
            let args = map
                .get("args")
                .and_then(serde_json::Value::as_object)
                .map(|args| {
                    args.iter()
                        .filter_map(|(name, v)| {
                            Some((name.clone(), serde_json::from_value(v.clone()).ok()?))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((id, args))
        }
        _ => None,
    }
}

/// The value of the first `lens` field `fields` declare that `props` sets:
/// the lens the component's item references are drawn through.
fn component_lens<'a>(fields: &[FieldDefinition], props: &'a serde_json::Value) -> Option<&'a str> {
    fields
        .iter()
        .filter(|f| matches!(f.kind, FieldKind::Lens))
        .find_map(|f| props.get(&f.name)?.as_str())
        .filter(|lens| crate::display::lens::is_lens_name(lens))
}

/// The key a reference field's `value` resolves under, `lens` being the
/// component's own lens choice ([`component_lens`]).
fn reference_key(
    kind: &FieldKind,
    value: &serde_json::Value,
    lens: Option<&str>,
) -> Option<ReferenceKey> {
    let FieldKind::Reference {
        target,
        limit,
        lens: declared,
        ..
    } = kind
    else {
        return None;
    };
    let (id, args) = reference_parts(*target, value)?;
    Some(ReferenceKey {
        target: *target,
        id: id.to_string(),
        limit: *limit,
        lens: (*target == ReferenceTarget::Item).then(|| {
            lens.or(declared.as_deref())
                .unwrap_or(DEFAULT_REFERENCE_LENS)
                .to_string()
        }),
        args,
    })
}

/// Resolved references, by [`ReferenceKey`]: what a template receives for
/// each. A reference the viewer may not see, or that no longer exists, is
/// simply absent, and the template renders without it.
#[derive(Debug, Clone, Default)]
pub struct ResolvedReferences {
    resolved: HashMap<ReferenceKey, serde_json::Value>,
    /// The references past [`MAX_ITEM_REFERENCES`] or [`MAX_GATHER_REFERENCES`], left
    /// unresolved: a viewer who may compose layouts sees a note in place of
    /// each component holding one.
    over_limit: std::collections::HashSet<ReferenceKey>,
    /// What each live block drew, by its path on the page
    /// ([`LiveBlockCall::path`]).
    live: HashMap<String, LiveOutcome>,
}

/// What came of asking a plugin to draw one live block (B651).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveOutcome {
    /// Its finished HTML: the body cleaned, the form the kernel's own.
    Drawn(String),
    /// The plugin failed, or answered nothing the kernel can show.
    Failed,
    /// The plugin does not run here, and was not asked.
    Absent,
    /// Past [`MAX_LIVE_BLOCKS`], and not asked.
    OverLimit,
}

/// One live block of a page, as its plugin is asked to draw it.
#[derive(Debug, Clone)]
pub struct LiveBlockCall {
    /// Where the block is on the page: `content[1].zones.main[0]`.
    pub path: String,
    /// The id the editor gave the block, when it has one.
    pub id: Option<String>,
    /// The component's type name.
    pub component: String,
    /// The plugin that declares and draws it.
    pub plugin: String,
    /// Its fields, normalized as a template's are.
    pub fields: serde_json::Map<String, serde_json::Value>,
    /// The classes its chosen select options add.
    pub variant_classes: String,
}

/// The live blocks `page` holds, in the order they are drawn, each with its
/// fields as a template would get them, `references` resolved. A block the
/// renderer would not draw, for an image without alt text say, is left out, so
/// its plugin is not called for it.
pub fn collect_live_blocks(
    page: &PuckPage,
    registry: &ComponentRegistry,
    references: &ResolvedReferences,
) -> Vec<LiveBlockCall> {
    let mut out = Vec::new();
    walk_live_blocks(page, registry, &mut |path, component, def| {
        let crate::content::page_builder_components::ComponentSource::Plugin(plugin) = &def.source
        else {
            return;
        };
        if validate_accessibility(&component.component_type, &component.props, Some(def)).is_err() {
            return;
        }
        let fields = normalize_props(
            &def.fields,
            &component.props,
            references,
            component_lens(&def.fields, &component.props),
            None,
        );
        out.push(LiveBlockCall {
            path,
            id: component
                .props
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            component: component.component_type.clone(),
            plugin: plugin.clone(),
            fields: match fields {
                serde_json::Value::Object(fields) => fields,
                _ => serde_json::Map::new(),
            },
            variant_classes: variant_classes(def, &component.props),
        });
    });
    out
}

/// How many live blocks `page` holds.
pub fn count_live_blocks(page: &PuckPage, registry: &ComponentRegistry) -> usize {
    let mut count = 0;
    walk_live_blocks(page, registry, &mut |_, _, _| count += 1);
    count
}

/// What a save says of `count` live blocks, when that is too many.
pub fn live_limit_error(count: usize) -> Option<String> {
    (count > MAX_LIVE_BLOCKS).then(|| {
        format!("a page may hold at most {MAX_LIVE_BLOCKS} live blocks (this one holds {count})")
    })
}

/// Call `found` with the path, the component and the definition of each live
/// block of `page`, in the order they are drawn. Reads nothing when no
/// component of `registry` is live.
fn walk_live_blocks<'a>(
    page: &'a PuckPage,
    registry: &'a ComponentRegistry,
    found: &mut dyn FnMut(String, &'a PuckComponent, &'a ComponentDefinition),
) {
    fn walk<'a>(
        path: String,
        component: &'a PuckComponent,
        registry: &'a ComponentRegistry,
        depth: usize,
        found: &mut dyn FnMut(String, &'a PuckComponent, &'a ComponentDefinition),
    ) {
        if depth > MAX_RECURSION_DEPTH {
            return;
        }
        // An unknown component is skipped with everything in its zones.
        let Some(def) = registry.get(&component.component_type) else {
            return;
        };
        if def.live {
            found(path, component, def);
            return;
        }
        let mut zones: Vec<&String> = component.zones.keys().collect();
        zones.sort();
        for zone in zones {
            for (n, child) in component.zones[zone].iter().enumerate() {
                let path = child_path(&path, zone, n);
                walk(path, child, registry, depth + 1, found);
            }
        }
    }
    if !registry.has_live() {
        return;
    }
    for (n, component) in page.content.iter().enumerate() {
        walk(content_path(n), component, registry, 0, found);
    }
}

/// Where the `n`th top level component is.
fn content_path(n: usize) -> String {
    format!("content[{n}]")
}

/// Where the `n`th component in `zone` of the one at `parent` is.
fn child_path(parent: &str, zone: &str, n: usize) -> String {
    format!("{parent}.zones.{zone}[{n}]")
}

impl ResolvedReferences {
    /// Record what `key` resolved to.
    pub fn insert(&mut self, key: &ReferenceKey, value: serde_json::Value) {
        self.resolved.insert(key.clone(), value);
    }

    /// Record that `key` was left unresolved, past the page's limit.
    pub fn insert_over_limit(&mut self, key: &ReferenceKey) {
        self.over_limit.insert(key.clone());
    }

    /// Record what came of the live block at `path`.
    pub fn insert_live(&mut self, path: String, outcome: LiveOutcome) {
        self.live.insert(path, outcome);
    }

    fn get(&self, key: &ReferenceKey) -> Option<&serde_json::Value> {
        self.resolved.get(key)
    }
}

/// Every reference the page's components hold, each once, in page order, so
/// a caller with the request's services can resolve them (see
/// `routes::helpers::draw_page_builder_field`).
pub fn collect_references(page: &PuckPage, registry: &ComponentRegistry) -> Vec<ReferenceKey> {
    fn walk(
        component: &PuckComponent,
        registry: &ComponentRegistry,
        depth: usize,
        out: &mut Collected,
    ) {
        if depth > MAX_RECURSION_DEPTH {
            return;
        }
        if let Some(def) = registry.get(&component.component_type) {
            // What is not drawn here refers to nothing.
            if ComponentRegistry::is_absent_here(def) {
                return;
            }
            let lens = component_lens(&def.fields, &component.props);
            collect_in(&def.fields, &component.props, lens, out);
        }
        // Zones in the order they are drawn (by name), so the references
        // past a limit are the same ones on every render.
        let mut zone_names: Vec<&String> = component.zones.keys().collect();
        zone_names.sort();
        for name in zone_names {
            for child in &component.zones[name] {
                walk(child, registry, depth + 1, out);
            }
        }
    }
    let mut out = Collected::default();
    if let Some(root) = &page.root {
        collect_in(
            registry.root_field_definitions(),
            &serde_json::Value::Object(root.values()),
            None,
            &mut out,
        );
    }
    for component in &page.content {
        walk(component, registry, 0, &mut out);
    }
    out.keys
}

/// References collected in page order, each once: the set makes the check
/// for a repeat constant time however many references a page holds.
#[derive(Default)]
struct Collected {
    keys: Vec<ReferenceKey>,
    seen: std::collections::HashSet<ReferenceKey>,
}

/// The references `props` holds under `fields`, added to `out` once each.
fn collect_in(
    fields: &[FieldDefinition],
    props: &serde_json::Value,
    lens: Option<&str>,
    out: &mut Collected,
) {
    for field in fields {
        let Some(value) = props.get(&field.name) else {
            continue;
        };
        match &field.kind {
            FieldKind::Reference { .. } => {
                if let Some(key) = reference_key(&field.kind, value, lens)
                    && out.seen.insert(key.clone())
                {
                    out.keys.push(key);
                }
            }
            FieldKind::List { fields, .. } => {
                for item in value.as_array().into_iter().flatten() {
                    collect_in(fields, item, lens, out);
                }
            }
            _ => {}
        }
    }
}

/// `keys` cut to what one page resolves: the first
/// [`MAX_ITEM_REFERENCES`] item references and the first
/// [`MAX_GATHER_REFERENCES`] gather references, in page order, and the
/// references past either limit.
pub fn within_limits(keys: Vec<ReferenceKey>) -> (Vec<ReferenceKey>, Vec<ReferenceKey>) {
    let (mut items, mut gathers) = (0usize, 0usize);
    let mut kept = Vec::with_capacity(keys.len());
    let mut over = Vec::new();
    for key in keys {
        match key.target {
            ReferenceTarget::Item => {
                items += 1;
                if items <= MAX_ITEM_REFERENCES {
                    kept.push(key);
                } else {
                    over.push(key);
                }
            }
            ReferenceTarget::Gather => {
                gathers += 1;
                if gathers <= MAX_GATHER_REFERENCES {
                    kept.push(key);
                } else {
                    over.push(key);
                }
            }
        }
    }
    (kept, over)
}

/// What a page builder value's limits refuse: a message naming each limit
/// the page's references pass, for the save to refuse ([`ComponentRegistry::validate_page`]).
pub fn reference_limit_errors(page: &PuckPage, registry: &ComponentRegistry) -> Vec<String> {
    let keys = collect_references(page, registry);
    let items = keys
        .iter()
        .filter(|k| k.target == ReferenceTarget::Item)
        .count();
    let gathers = keys.len() - items;
    let mut out = Vec::new();
    if items > MAX_ITEM_REFERENCES {
        out.push(format!(
            "a page may refer to at most {MAX_ITEM_REFERENCES} items (this one refers to {items})"
        ));
    }
    if gathers > MAX_GATHER_REFERENCES {
        out.push(format!(
            "a page may hold at most {MAX_GATHER_REFERENCES} gather listings (this one holds {gathers})"
        ));
    }
    out
}

/// What a page's gather reference arguments refuse on save: an argument the
/// gather does not declare (`declared` gives a gather's argument names,
/// `None` for one that does not exist or that the writer may not run, whose
/// arguments go unchecked alike), and a `from` argument naming a field
/// `item_fields` (the page's content type's fields) does not hold. One
/// error for each, at the component and field holding the reference, in the
/// shape [`ComponentRegistry::validate_page`] gives its own.
pub fn gather_argument_errors(
    page: &serde_json::Value,
    registry: &ComponentRegistry,
    declared: &dyn Fn(&str) -> Option<std::collections::BTreeSet<String>>,
    item_fields: &[&str],
) -> Vec<FieldError> {
    struct Walk<'a> {
        declared: &'a dyn Fn(&str) -> Option<std::collections::BTreeSet<String>>,
        item_fields: &'a [&'a str],
        out: Vec<FieldError>,
    }
    impl Walk<'_> {
        fn props(
            &mut self,
            location: &str,
            component: &str,
            fields: &[FieldDefinition],
            props: &serde_json::Value,
            prefix: &str,
        ) {
            for field in fields {
                let Some(value) = props.get(&field.name) else {
                    continue;
                };
                let path = if prefix.is_empty() {
                    field.name.clone()
                } else {
                    format!("{prefix}.{}", field.name)
                };
                match &field.kind {
                    FieldKind::Reference { .. } => {
                        if let Some(key) = reference_key(&field.kind, value, None)
                            && key.target == ReferenceTarget::Gather
                            && !key.args.is_empty()
                        {
                            self.arguments(location, component, &path, &key);
                        }
                    }
                    FieldKind::List { fields, .. } => {
                        for (i, entry) in value.as_array().into_iter().flatten().enumerate() {
                            self.props(location, component, fields, entry, &format!("{path}[{i}]"));
                        }
                    }
                    _ => {}
                }
            }
        }

        fn arguments(&mut self, location: &str, component: &str, path: &str, key: &ReferenceKey) {
            let names = (self.declared)(&key.id);
            for (name, argument) in &key.args {
                let mut refuse = |message: String| {
                    self.out.push(FieldError {
                        location: location.to_string(),
                        component: component.to_string(),
                        field: format!("{path}.args.{name}"),
                        message,
                    });
                };
                if let Some(names) = &names
                    && !names.contains(name)
                {
                    let takes = if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.iter().cloned().collect::<Vec<_>>().join(", ")
                    };
                    refuse(format!(
                        "the gather '{}' takes no argument '{name}' (it takes: {takes})",
                        key.id
                    ));
                }
                // An empty fixed value would constrain nothing and list every
                // row; the editor never stores one, so refuse it.
                if let GatherArgument::Fixed(value) = argument
                    && value.trim().is_empty()
                {
                    refuse(format!(
                        "the argument '{name}' has no value: give it one or leave it out"
                    ));
                }
                if let Some(field) = argument.from_field()
                    && !self.item_fields.contains(&field)
                {
                    refuse(format!(
                        "the argument '{name}' reads the field '{field}', which this content \
                         type does not have"
                    ));
                }
            }
        }

        fn component(
            &mut self,
            registry: &ComponentRegistry,
            location: &str,
            component: &serde_json::Value,
            depth: usize,
        ) {
            if depth > MAX_RECURSION_DEPTH {
                return;
            }
            let type_name = component.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if let Some(def) = registry.get(type_name) {
                let props = component.get("props").unwrap_or(&serde_json::Value::Null);
                self.props(location, type_name, &def.fields, props, "");
            }
            for (zone, children) in component
                .get("zones")
                .and_then(|z| z.as_object())
                .into_iter()
                .flatten()
            {
                for (j, child) in children.as_array().into_iter().flatten().enumerate() {
                    self.component(
                        registry,
                        &format!("{location}.zones.{zone}[{j}]"),
                        child,
                        depth + 1,
                    );
                }
            }
        }
    }

    let mut walk = Walk {
        declared,
        item_fields,
        out: Vec::new(),
    };
    if let Some(root) = page.get("root") {
        let values = serde_json::Value::Object(root_values(root));
        walk.props("root", "", registry.root_field_definitions(), &values, "");
    }
    for (i, component) in page
        .get("content")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
        .enumerate()
    {
        walk.component(registry, &format!("content[{i}]"), component, 0);
    }
    walk.out
}

/// The references a component holds directly (not in its zones), for the
/// over limit note.
fn component_reference_keys(
    def: &ComponentDefinition,
    props: &serde_json::Value,
) -> Vec<ReferenceKey> {
    let mut out = Collected::default();
    collect_in(
        &def.fields,
        props,
        component_lens(&def.fields, props),
        &mut out,
    );
    out.keys
}

/// Validate accessibility constraints on a component's props.
///
/// Returns warnings on success, or a fatal error string if the component
/// must not be rendered (e.g., missing alt text on images).
fn validate_accessibility(
    component_type: &str,
    props: &serde_json::Value,
    def: Option<&ComponentDefinition>,
) -> std::result::Result<Vec<String>, String> {
    let mut warnings = Vec::new();

    // Rule 1: Images must have alt text (WCAG 1.1.1)
    let image_props = ["backgroundImage", "imageUrl", "image_url"];
    let alt_props = ["imageAlt", "image_alt", "alt"];

    // A prop its component declares decorative is no image needing alt text.
    let declared_decorative =
        |p: &str| def.is_some_and(|d| d.field(p).is_some_and(|f| f.decorative));
    let has_image = image_props.iter().any(|p| {
        !declared_decorative(p)
            && props
                .get(p)
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty())
    });

    if has_image {
        let has_alt = alt_props.iter().any(|p| {
            props
                .get(p)
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty())
        });
        let is_decorative = props
            .get("isDecorative")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if !has_alt && !is_decorative {
            return Err(format!(
                "component '{component_type}' has an image but no alt text \
                 (and isDecorative is not true) — WCAG 1.1.1"
            ));
        }
    }

    // Rule 1b: the same for a declared image field, at the top level or in a
    // list entry.
    if let Some(def) = def
        && let Some(path) = image_without_alt(&def.fields, props, "")
    {
        return Err(format!(
            "component '{component_type}' field '{path}' has an image but no alt text \
             (and is not marked decorative) — WCAG 1.1.1"
        ));
    }

    // Rule 2: headingLevel must be 2-6; only a component declared
    // `page_heading` may be level 1, the page's one heading.
    let lowest = if def.is_some_and(|d| d.page_heading) {
        1
    } else {
        2
    };
    if let Some(level) = props.get("headingLevel").and_then(|v| v.as_u64())
        && !(lowest..=6).contains(&level)
    {
        return Err(format!(
            "component '{component_type}' has headingLevel={level}, must be {lowest}-6"
        ));
    }

    // Rule 3: YouTubeEmbed should have a title (WCAG 4.1.2)
    if component_type == "YouTubeEmbed"
        && props
            .get("title")
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.is_empty())
    {
        warnings.push(
            "YouTubeEmbed missing 'title' — screen readers use this to identify the iframe"
                .to_string(),
        );
    }

    Ok(warnings)
}

/// The path of the first declared image field holding an image with neither
/// alt text nor `decorative`.
fn image_without_alt(
    fields: &[FieldDefinition],
    props: &serde_json::Value,
    prefix: &str,
) -> Option<String> {
    for field in fields {
        let Some(value) = props.get(&field.name) else {
            continue;
        };
        let path = if prefix.is_empty() {
            field.name.clone()
        } else {
            format!("{prefix}.{}", field.name)
        };
        match &field.kind {
            FieldKind::Image { .. } => {
                if field.decorative {
                    continue;
                }
                let src = value.get("src").and_then(|v| v.as_str()).unwrap_or("");
                let alt = value.get("alt").and_then(|v| v.as_str()).unwrap_or("");
                let decorative = value
                    .get("decorative")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !src.is_empty() && alt.trim().is_empty() && !decorative {
                    return Some(path);
                }
            }
            FieldKind::List { fields, .. } => {
                for (i, item) in value.as_array().into_iter().flatten().enumerate() {
                    if let Some(found) = image_without_alt(fields, item, &format!("{path}[{i}]")) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Render a full Puck page to HTML.
///
/// Returns the rendered body HTML (component outputs concatenated) and the
/// stylesheets the rendered components declared. The caller wraps the HTML in
/// the page-level Tera template and links the stylesheets in its head.
///
/// A component that cannot be drawn is left out, the rest of the page
/// rendered; `may_edit` (the viewer may compose layouts, see
/// [`may_edit_layout`]) puts the `pb/render-error.html` placeholder in its
/// place. Only a page nested beyond the zone depth limit is an error.
///
/// After rendering, validates heading hierarchy across the full page
/// and logs warnings for skipped heading levels.
pub fn render_puck_page(
    page: &PuckPage,
    tera: &tera::Tera,
    registry: &ComponentRegistry,
    references: &ResolvedReferences,
    may_edit: bool,
) -> Result<RenderedPage> {
    render_page(page, tera, registry, references, may_edit, false)
}

/// [`render_puck_page`] for the editor's canvas: each top level component's
/// zones are drawn as one empty `<div class="pb-zone-slot
/// pb-zone-slot--{zone}">` each, where the zone's children would be, for
/// the editor to mount its own drop zone in; the children themselves are
/// previewed one by one. Everything else is drawn as the page draws it.
pub fn render_puck_preview(
    page: &PuckPage,
    tera: &tera::Tera,
    registry: &ComponentRegistry,
    references: &ResolvedReferences,
    may_edit: bool,
) -> Result<RenderedPage> {
    render_page(page, tera, registry, references, may_edit, true)
}

/// [`render_puck_page`], with zone slots for the canvas when `zone_slots`.
fn render_page(
    page: &PuckPage,
    tera: &tera::Tera,
    registry: &ComponentRegistry,
    references: &ResolvedReferences,
    may_edit: bool,
    zone_slots: bool,
) -> Result<RenderedPage> {
    let renderer = Renderer {
        tera,
        registry,
        references,
        may_edit,
        zone_slots,
        heading_claimed: std::cell::Cell::new(false),
        drawn: std::cell::Cell::new(0),
        slots: Drawn::new(),
        live_marker: (!references.live.is_empty())
            .then(|| format!("pblive{}", uuid::Uuid::new_v4().simple())),
        live_drawn: std::cell::RefCell::new(Vec::new()),
    };
    let root = page_root_values(page.root.as_ref(), registry, references);
    let mut assets = Assets {
        stylesheets: vec![STANDARD_STYLESHEET.to_string()],
        scripts: Vec::new(),
    };
    let mut parts = Vec::with_capacity(page.content.len());
    for (n, component) in page.content.iter().enumerate() {
        let path = renderer.path(|| content_path(n));
        let html = renderer.render_component(component, path, 0, &mut assets)?;
        parts.push(html);
    }
    // Every component is drawn and cleaned, at every depth: the kernel's
    // drawn markup goes where its markers stand, then each live block.
    let rendered = renderer.place_live_blocks(renderer.slots.place(&parts.join("\n")));

    // Post-render heading hierarchy validation (warnings, not errors)
    let hierarchy_warnings = validate_heading_hierarchy(&rendered);
    for w in &hierarchy_warnings {
        tracing::warn!(warning = %w, "page builder heading hierarchy issue");
    }

    if rendered.trim().is_empty() {
        assets = Assets::default();
    }

    let has_page_heading = html_has_h1(&rendered);
    Ok(RenderedPage {
        html: rendered,
        stylesheets: assets.stylesheets,
        scripts: assets.scripts,
        root,
        has_page_heading,
    })
}

/// A page's root values as page, region and tile templates receive them, in
/// the context variable `page_root`.
///
/// - `title`: the root's title, when it is text;
/// - one key per page root field the enabled plugins declare: the page's
///   value, or the field's declared default when the page has none (absent,
///   `null` or empty text), normalized to the field's type exactly as a
///   component prop is (a select value outside its options, an unsafe URL or
///   a value of the wrong type is left out; a `rich_text` field adds
///   `<name>_html`, the sanitized rendering);
/// - `variant_classes`: the classes the chosen select options add, space
///   separated, each one a class a root file declared.
///
/// Root keys no enabled plugin declares are not passed on. `None` (a page
/// with no root, or no page builder field at all) gives the defaults.
pub fn page_root_values(
    root: Option<&PuckRoot>,
    registry: &ComponentRegistry,
    references: &ResolvedReferences,
) -> serde_json::Map<String, serde_json::Value> {
    let values = root.map(PuckRoot::values).unwrap_or_default();
    let fields = registry.root_field_definitions();
    let mut effective = serde_json::Map::new();
    for field in fields {
        let value = values
            .get(&field.name)
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
            .or(field.default.as_ref());
        if let Some(value) = value {
            effective.insert(field.name.clone(), value.clone());
        }
    }
    let effective = serde_json::Value::Object(effective);
    let mut out = match normalize_props(fields, &effective, references, None, None) {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    if let Some(title) = values.get("title").filter(|t| t.is_string()) {
        out.insert("title".into(), title.clone());
    }
    out.insert(
        "variant_classes".into(),
        serde_json::Value::String(chosen_classes(fields, registry.root_classes(), &effective)),
    );
    out
}

/// [`page_root_values`] for a page without page builder content: every
/// declared default, and no title.
pub fn page_root_defaults(registry: &ComponentRegistry) -> serde_json::Value {
    serde_json::Value::Object(page_root_values(
        None,
        registry,
        &ResolvedReferences::default(),
    ))
}

/// Validate heading hierarchy across the full rendered page.
///
/// Scans rendered HTML for `<h2>`..`<h6>` tags and checks that no heading
/// level is skipped (e.g., H2 → H4 without H3 between them). Returns
/// warnings (not errors) — broken hierarchy is a content quality issue
/// that should surface in monitoring, not block rendering.
fn validate_heading_hierarchy(rendered_html: &str) -> Vec<String> {
    let mut warnings = Vec::new();

    let levels: Vec<u8> = HEADING_RE
        .captures_iter(rendered_html)
        .filter_map(|cap| cap[1].parse().ok())
        .collect();

    if levels.is_empty() {
        return warnings;
    }

    for window in levels.windows(2) {
        let current = window[0];
        let next = window[1];
        // Going deeper: next should be at most current + 1
        if next > current + 1 {
            warnings.push(format!(
                "heading hierarchy skip: H{current} → H{next} (expected H{} or same/higher level)",
                current + 1
            ));
        }
    }

    warnings
}

/// Rewrite Markdown headings so the minimum level is `min_level`.
///
/// `# Foo` with min_level=2 becomes `## Foo`.
/// `## Foo` with min_level=2 stays `## Foo`.
/// `### Foo` with min_level=2 stays `### Foo`.
pub fn rewrite_markdown_headings(text: &str, min_level: usize) -> String {
    MD_HEADING_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let current_level = caps[1].len();
            let new_level = current_level.max(min_level);
            format!("{} ", "#".repeat(new_level))
        })
        .into_owned()
}

/// Whether sanitized `html` holds an `<h1>` element.
fn html_has_h1(html: &str) -> bool {
    html.match_indices("<h1")
        .any(|(i, _)| matches!(html.as_bytes().get(i + 3), Some(b'>' | b' ' | b'/' | b'\n')))
}

/// The markup the kernel drew for one page's references, kept out of the
/// page builder's cleaning: see the module docs.
///
/// A template receives [`Drawn::slot`]'s marker in place of each drawn
/// value, and [`Drawn::place`] puts the markup back once the page is
/// assembled and every component cleaned, at whatever depth of zones.
struct Drawn {
    /// This render's own token, so no value or template can name a slot.
    nonce: String,
    /// The markup of each slot, by number.
    html: std::cell::RefCell<Vec<String>>,
}

/// The mark a [`Drawn`] marker begins and ends with.
const MARK: char = crate::content::PAGE_BUILDER_SLOT_MARK;

/// Elements whose content the serializer writes as raw text: a marker there
/// is not content of its own, so it is removed.
const RAW_TEXT: &[&str] = &[
    "iframe",
    "script",
    "style",
    "textarea",
    "title",
    "noscript",
    "xmp",
    "noembed",
    "noframes",
    "plaintext",
];

impl Drawn {
    fn new() -> Self {
        Self {
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            html: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Keep `html` and return the marker that stands for it.
    fn slot(&self, html: String) -> String {
        let mut slots = self.html.borrow_mut();
        let marker = format!("{MARK}{}-{}{MARK}", self.nonce, slots.len());
        slots.push(html);
        marker
    }

    /// The slot whose marker starts `text`, and the marker's length.
    fn marker_at(&self, text: &str, slots: usize) -> Option<(usize, usize)> {
        let rest = text.strip_prefix(MARK)?.strip_prefix(self.nonce.as_str())?;
        let rest = rest.strip_prefix('-')?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let n: usize = rest[..digits].parse().ok()?;
        rest[digits..].starts_with(MARK).then_some(())?;
        let len = text.len() - rest.len() + digits + MARK.len_utf8();
        (n < slots).then_some((n, len))
    }

    /// `html`, the assembled and cleaned page, with each marker that stands
    /// as a text node of its own (whitespace and other such markers beside
    /// it allowed) replaced by the markup it stands for, and every other
    /// [`MARK`] removed: one in a text node beside other text, a partial or
    /// forged one, one in raw text (an `iframe`'s, say). The cleaning drops
    /// an attribute holding one and every comment, so no marker is left in a
    /// tag. The ids of each placement are prefixed `pb-`, a second placement
    /// of the same markup `pb-2-`, and so on, so each keeps ids of its own.
    ///
    /// `html` comes from the sanitizer's serializer: text holds no raw `<`,
    /// and every attribute value is quoted.
    fn place(&self, html: &str) -> String {
        if !html.contains(MARK) {
            return html.to_string();
        }
        let slots = self.html.borrow();
        let mut out =
            String::with_capacity(html.len() + slots.iter().map(String::len).sum::<usize>());
        let mut placed: HashMap<&str, usize> = HashMap::new();
        let mut rest = html;
        while !rest.is_empty() {
            // Text, up to the next tag.
            let text_end = rest.find('<').unwrap_or(rest.len());
            self.text(&rest[..text_end], &slots, &mut placed, &mut out);
            rest = &rest[text_end..];
            if rest.is_empty() {
                break;
            }
            // The tag, to its `>` outside quotes.
            let mut quote: Option<u8> = None;
            let mut tag_end = rest.len();
            for (i, b) in rest.bytes().enumerate().skip(1) {
                match (quote, b) {
                    (Some(q), _) if b == q => quote = None,
                    (Some(_), _) => {}
                    (None, b'"' | b'\'') => quote = Some(b),
                    (None, b'>') => {
                        tag_end = i + 1;
                        break;
                    }
                    _ => {}
                }
            }
            let tag = &rest[..tag_end];
            out.extend(tag.chars().filter(|c| *c != MARK));
            rest = &rest[tag_end..];
            // A raw text element's content, to its end tag: never placed.
            let name: String = tag[1..]
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase();
            if RAW_TEXT.contains(&name.as_str()) && !tag.ends_with("/>") {
                let close = format!("</{name}");
                let end = rest
                    .char_indices()
                    .find(|(i, _)| {
                        rest[*i..]
                            .get(..close.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(&close))
                    })
                    .map_or(rest.len(), |(i, _)| i);
                out.extend(rest[..end].chars().filter(|c| *c != MARK));
                rest = &rest[end..];
            }
        }
        out
    }

    /// One text node of the page, onto `out`: its markers placed when it
    /// holds nothing else but whitespace, else every marker removed.
    fn text<'s>(
        &self,
        text: &str,
        slots: &'s [String],
        placed: &mut HashMap<&'s str, usize>,
        out: &mut String,
    ) {
        if !text.contains(MARK) {
            out.push_str(text);
            return;
        }
        // Whitespace and whole markers only: each placed.
        let mut parts: Vec<Result<usize, &str>> = Vec::new();
        let mut rest = text;
        let alone = loop {
            let ws = rest.len()
                - rest
                    .trim_start_matches(|c: char| c.is_ascii_whitespace())
                    .len();
            if ws > 0 {
                parts.push(Err(&rest[..ws]));
                rest = &rest[ws..];
            }
            if rest.is_empty() {
                break true;
            }
            match self.marker_at(rest, slots.len()) {
                Some((n, len)) => {
                    parts.push(Ok(n));
                    rest = &rest[len..];
                }
                None => break false,
            }
        };
        if alone {
            for part in parts {
                match part {
                    Err(ws) => out.push_str(ws),
                    Ok(n) => {
                        let html = slots[n].as_str();
                        let times = placed.entry(html).or_insert(0);
                        *times += 1;
                        let prefix = if *times == 1 {
                            crate::content::filter::PAGE_BUILDER_ID_PREFIX.to_string()
                        } else {
                            format!("{}{times}-", crate::content::filter::PAGE_BUILDER_ID_PREFIX)
                        };
                        out.push_str(&crate::content::headings::prefix_ids(html, &prefix));
                    }
                }
            }
            return;
        }
        // Beside other text: every marker, whole or not, is removed.
        let mut rest = text;
        while let Some(at) = rest.find(MARK) {
            out.push_str(&rest[..at]);
            let skip = self
                .marker_at(&rest[at..], slots.len())
                .map_or(MARK.len_utf8(), |(_, len)| len);
            rest = &rest[at + skip..];
        }
        out.push_str(rest);
    }
}

/// The stylesheets and ES modules the components drawn so far declared, each
/// once, in first use order.
#[derive(Default)]
struct Assets {
    stylesheets: Vec<String>,
    scripts: Vec<String>,
}

impl Assets {
    /// Add what `def` declares.
    fn add(&mut self, def: &ComponentDefinition) {
        for (declared, linked) in [
            (&def.stylesheets, &mut self.stylesheets),
            (&def.scripts, &mut self.scripts),
        ] {
            for asset in declared {
                if !linked.contains(asset) {
                    linked.push(asset.clone());
                }
            }
        }
    }
}

/// One page's rendering inputs.
struct Renderer<'a> {
    tera: &'a tera::Tera,
    registry: &'a ComponentRegistry,
    references: &'a ResolvedReferences,
    /// The viewer may compose layouts: a component that cannot be drawn
    /// shows the placeholder rather than nothing.
    may_edit: bool,
    /// Draw a top level component's zones as empty slots for the editor's
    /// canvas ([`render_puck_preview`]).
    zone_slots: bool,
    /// A component holding the page's one level 1 heading has been drawn.
    heading_claimed: std::cell::Cell<bool>,
    /// How many components have been drawn: each one's `component_uid`.
    drawn: std::cell::Cell<usize>,
    /// The kernel's drawn markup the components hold, by marker.
    slots: Drawn,
    /// Stands in for each live block until the page is put together, followed
    /// by its place in `live_drawn`: a block is finished HTML, the kernel's own
    /// form in it, which cleaning the component it sits in would take out.
    /// Random, so nothing an editor or a plugin writes can name one. `None` on
    /// a page with no live block.
    live_marker: Option<String>,
    /// The finished HTML of the live blocks drawn.
    live_drawn: std::cell::RefCell<Vec<String>>,
}

impl Renderer<'_> {
    /// Where a component is, which only a page with a live block asks.
    fn path(&self, place: impl FnOnce() -> String) -> String {
        if self.live_marker.is_some() {
            place()
        } else {
            String::new()
        }
    }

    /// Render a single Puck component to HTML, recursively rendering zone children.
    fn render_component(
        &self,
        component: &PuckComponent,
        path: String,
        depth: usize,
        assets: &mut Assets,
    ) -> Result<String> {
        if depth > MAX_RECURSION_DEPTH {
            anyhow::bail!(
                "page builder recursion depth exceeded ({MAX_RECURSION_DEPTH}) \
                 for component type '{}'",
                component.component_type
            );
        }

        // Skip unknown component types gracefully: a page saved while a
        // plugin was enabled keeps rendering, without that component, after it
        // is disabled.
        let Some(def) = self.registry.get(&component.component_type) else {
            tracing::warn!(
                component_type = %component.component_type,
                "unknown page builder component type, skipping"
            );
            return Ok(String::new());
        };
        if def.live {
            return Ok(self.render_live(def, component, &path, assets));
        }
        if self.tera.get_template(&def.template).is_err() {
            tracing::warn!(
                component_type = %component.component_type,
                item_id = ?rendering_item(),
                template = %def.template,
                "page builder component template not found, skipping"
            );
            return Ok(self.placeholder(def));
        }

        // A reference past the page's limits is not resolved. Anyone else
        // sees the component without it, as before; a viewer who may compose
        // layouts sees the component too, with a note for each such
        // reference naming the limit it passed, before it.
        let notes: String = if self.may_edit {
            component_reference_keys(def, &component.props)
                .into_iter()
                .filter(|key| self.references.over_limit.contains(key))
                .map(|key| {
                    let message = match key.target {
                        ReferenceTarget::Gather => crate::i18n::html(
                            "A listing in the {label} component is not shown: a page may hold at most {limit} gather listings.",
                            &[
                                ("label", &def.label),
                                ("limit", &MAX_GATHER_REFERENCES.to_string()),
                            ],
                        ),
                        ReferenceTarget::Item => crate::i18n::html(
                            "An item in the {label} component is not shown: a page may refer to at most {limit} items.",
                            &[
                                ("label", &def.label),
                                ("limit", &MAX_ITEM_REFERENCES.to_string()),
                            ],
                        ),
                    };
                    format!(r#"<div class="pb-render-error" role="note">{message}</div>"#)
                })
                .collect()
        } else {
            String::new()
        };

        // Accessibility validation
        match validate_accessibility(&component.component_type, &component.props, Some(def)) {
            Err(fatal) => {
                tracing::error!(
                    component_type = %component.component_type,
                    item_id = ?rendering_item(),
                    error = %fatal,
                    "accessibility validation failed, skipping component"
                );
                return Ok(self.placeholder(def));
            }
            Ok(warnings) => {
                for w in &warnings {
                    tracing::warn!(
                        component_type = %component.component_type,
                        warning = %w,
                        "accessibility warning"
                    );
                }
            }
        }

        // The page's one level 1 heading: a second claimant is refused here as
        // `ComponentRegistry::validate_page` refuses it on save.
        let holds_heading = def.page_heading
            && component.props.get("headingLevel").and_then(|l| l.as_u64()) == Some(1);
        if holds_heading {
            if self.heading_claimed.get() {
                tracing::error!(
                    component_type = %component.component_type,
                    item_id = ?rendering_item(),
                    "the page already has a level 1 heading, skipping component"
                );
                return Ok(self.placeholder(def));
            }
            self.heading_claimed.set(true);
        }

        // Build the Tera context from the declared fields
        let mut context = tera::Context::new();
        // Distinct per component on the page, for ids a template builds.
        let uid = self.drawn.get() + 1;
        self.drawn.set(uid);
        context.insert("component_uid", &uid);
        if let Some(obj) = normalize_props(
            &def.fields,
            &component.props,
            self.references,
            component_lens(&def.fields, &component.props),
            Some(&self.slots),
        )
        .as_object()
        {
            for (key, value) in obj {
                context.insert(key, value);
            }
        }
        // The heading level field normalizes to 2 through 6; the page heading
        // component's level 1 is the one value outside it (claimed above).
        if holds_heading {
            context.insert("headingLevel", &1);
        }
        context.insert("variant_classes", &variant_classes(def, &component.props));

        // What was linked before the children's: a parent that cannot be drawn
        // takes its children's sheets and scripts off with it.
        let before = (assets.stylesheets.len(), assets.scripts.len());

        // Recursively render zone children BEFORE rendering parent. A child
        // that cannot be drawn is its own placeholder; only the depth limit
        // fails the page.
        if !component.zones.is_empty() {
            let mut rendered_zones: HashMap<String, Vec<String>> = HashMap::new();

            // Collect all zones by iterating the actual keys
            let mut zone_keys: Vec<&String> = component.zones.keys().collect();
            zone_keys.sort();
            for zone_key in zone_keys {
                let children = &component.zones[zone_key];
                if self.zone_slots && depth == 0 {
                    if is_zone_slot_name(zone_key) {
                        rendered_zones.insert(
                            zone_key.clone(),
                            vec![format!(
                                r#"<div class="pb-zone-slot pb-zone-slot--{zone_key}"></div>"#
                            )],
                        );
                    }
                    continue;
                }
                let zone_html: Vec<String> = children
                    .iter()
                    .enumerate()
                    .map(|(n, child)| {
                        let path = self.path(|| child_path(&path, zone_key, n));
                        self.render_component(child, path, depth + 1, assets)
                    })
                    .collect::<Result<Vec<_>>>()?;
                rendered_zones.insert(zone_key.clone(), zone_html);
            }

            context.insert("zones", &rendered_zones);
        }

        // Render template
        let html = match self.tera.render(&def.template, &context) {
            Ok(html) => html,
            Err(e) => {
                tracing::error!(
                    component_type = %component.component_type,
                    item_id = ?rendering_item(),
                    template = %def.template,
                    error = %format!("{:#}", anyhow::Error::from(e)),
                    "page builder component failed to render, skipping"
                );
                if holds_heading {
                    self.heading_claimed.set(false);
                }
                assets.stylesheets.truncate(before.0);
                assets.scripts.truncate(before.1);
                return Ok(self.placeholder(def));
            }
        };

        assets.add(def);

        // Sanitize per-component; the limit notes are the kernel's own.
        let html =
            crate::content::FilterPipeline::sanitize(crate::content::Policy::PageBuilder, &html);
        Ok(if notes.is_empty() {
            html
        } else {
            notes + &html
        })
    }

    /// A live block, from what its plugin answered: a marker
    /// [`Self::place_live_blocks`] replaces with the block. Nothing when the
    /// plugin does not run here, as for a type nobody knows, or when it drew
    /// nothing.
    fn render_live(
        &self,
        def: &ComponentDefinition,
        component: &PuckComponent,
        path: &str,
        assets: &mut Assets,
    ) -> String {
        let Some(marker) = &self.live_marker else {
            return self.placeholder(def);
        };
        let html = match self.references.live.get(path) {
            Some(LiveOutcome::Drawn(html)) => html,
            Some(LiveOutcome::Absent) => return String::new(),
            Some(LiveOutcome::OverLimit) if self.may_edit => {
                return format!(
                    r#"<div class="pb-render-error" role="note">{}</div>"#,
                    crate::i18n::html(
                        "The {label} component is not shown: a page may hold at most {limit} live blocks.",
                        &[
                            ("label", &def.label),
                            ("limit", &MAX_LIVE_BLOCKS.to_string()),
                        ],
                    )
                );
            }
            Some(LiveOutcome::OverLimit) => return String::new(),
            // Logged where the plugin was asked.
            Some(LiveOutcome::Failed) | None => return self.placeholder(def),
        };
        if html.trim().is_empty() {
            return String::new();
        }
        assets.add(def);
        let kind = crate::content::page_builder_components::to_kebab_case(&def.type_name);
        let variants = variant_classes(def, &component.props);
        let class = if variants.is_empty() {
            format!("pb-live pb-live--{kind}")
        } else {
            format!("pb-live pb-live--{kind} {variants}")
        };
        let mut drawn = self.live_drawn.borrow_mut();
        let n = drawn.len();
        drawn.push(format!(r#"<div class="{class}">{html}</div>"#));
        format!("<div>{marker}x{n}x</div>")
    }

    /// `html` with each live block in the place its marker holds.
    /// One pass, which never reads what a block drew.
    fn place_live_blocks(&self, html: String) -> String {
        let blocks = self.live_drawn.borrow();
        let Some(marker) = self.live_marker.as_ref().filter(|_| !blocks.is_empty()) else {
            return html;
        };
        let size: usize = blocks.iter().map(String::len).sum();
        let mut out = String::with_capacity(html.len() + size);
        let opening = format!("<div>{marker}x");
        let mut parts = html.split(&opening);
        out.push_str(parts.next().unwrap_or_default());
        for part in parts {
            let (n, rest) = part.split_once("x</div>").unwrap_or((part, ""));
            if let Some(block) = n.parse::<usize>().ok().and_then(|n| blocks.get(n)) {
                out.push_str(block);
            }
            out.push_str(rest);
        }
        out
    }

    /// What a component that could not be drawn renders to: nothing for a
    /// viewer who may not compose layouts, and for one who may, the
    /// `pb/render-error.html` note naming it (the same words built here,
    /// translated alike, if even that template cannot be drawn).
    fn placeholder(&self, def: &ComponentDefinition) -> String {
        if !self.may_edit {
            return String::new();
        }
        let mut context = tera::Context::new();
        context.insert("label", &def.label);
        self.tera
            .render(RENDER_ERROR_TEMPLATE, &context)
            .unwrap_or_else(|_| {
                format!(
                    r#"<div class="pb-render-error" role="note">{}</div>"#,
                    crate::i18n::html(
                        "The {label} component could not be shown.",
                        &[("label", &def.label)]
                    )
                )
            })
    }
}

/// Whether `zone` may name a canvas zone slot's class: letters, digits, `-`
/// and `_`, as every declared zone name is.
fn is_zone_slot_name(zone: &str) -> bool {
    !zone.is_empty()
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The template's view of `props`: each declared field, normalized to its
/// type, and nothing else. A rich text field adds `<name>_html`. With
/// `slots`, the markup a reference resolved to (a gather's `html`, an item's
/// `rendered`) is kept there and the template receives its marker.
fn normalize_props(
    fields: &[FieldDefinition],
    props: &serde_json::Value,
    references: &ResolvedReferences,
    lens: Option<&str>,
    slots: Option<&Drawn>,
) -> serde_json::Value {
    use serde_json::Value;
    let mut out = serde_json::Map::new();
    for field in fields {
        let Some(value) = props.get(&field.name).filter(|v| !v.is_null()) else {
            continue;
        };
        let normalized = match &field.kind {
            FieldKind::Text { .. } => value.is_string().then(|| value.clone()),
            FieldKind::RichText { min_heading, .. } => {
                if let Some(text) = value.as_str() {
                    out.insert(
                        format!("{}_html", field.name),
                        Value::String(crate::theme::render_markdown(
                            text,
                            usize::from(*min_heading),
                        )),
                    );
                    Some(value.clone())
                } else {
                    None
                }
            }
            FieldKind::Number { .. } => value.is_number().then(|| value.clone()),
            FieldKind::HeadingLevel => value
                .as_u64()
                .filter(|l| (2..=6).contains(l))
                .map(Value::from),
            FieldKind::Boolean => value.is_boolean().then(|| value.clone()),
            FieldKind::Url => value
                .as_str()
                .filter(|u| is_safe_url(u))
                .map(|u| Value::String(u.to_string())),
            FieldKind::Select { options } => value
                .as_str()
                .filter(|v| options.iter().any(|o| o.value == *v))
                .map(|v| Value::String(v.to_string())),
            FieldKind::Image { .. } => {
                let src = value.get("src").and_then(Value::as_str).unwrap_or("");
                if src.is_empty() || !is_safe_url(src) {
                    None
                } else {
                    let decorative = field.decorative
                        || value
                            .get("decorative")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                    let alt = if decorative {
                        ""
                    } else {
                        value.get("alt").and_then(Value::as_str).unwrap_or("")
                    };
                    Some(serde_json::json!({
                        "src": src,
                        "alt": alt,
                        "decorative": decorative,
                    }))
                }
            }
            FieldKind::Link { .. } => {
                let url = value.get("url").and_then(Value::as_str).unwrap_or("");
                if url.is_empty() || !is_safe_url(url) {
                    None
                } else {
                    Some(serde_json::json!({
                        "url": url,
                        "label": value.get("label").and_then(Value::as_str).unwrap_or(""),
                        "new_tab": value.get("new_tab").and_then(Value::as_bool).unwrap_or(false),
                    }))
                }
            }
            FieldKind::List { fields, .. } => value.as_array().map(|items| {
                Value::Array(
                    items
                        .iter()
                        .filter(|i| i.is_object())
                        .map(|i| normalize_props(fields, i, references, lens, slots))
                        .collect(),
                )
            }),
            // An item of another type than the field names is left out,
            // as one the viewer may not see is.
            FieldKind::Reference {
                item_type, target, ..
            } => {
                let key = reference_key(&field.kind, value, lens);
                let resolved = key
                    .as_ref()
                    .and_then(|key| references.get(key))
                    .filter(|resolved| match item_type {
                        Some(wanted) => {
                            resolved.get("type").and_then(Value::as_str) == Some(wanted.as_str())
                        }
                        None => true,
                    })
                    .cloned()
                    .map(|mut resolved| {
                        // The kernel's drawing, cleaned where it was drawn: the
                        // template gets a marker, the page the markup.
                        let drawn = match target {
                            ReferenceTarget::Gather => "html",
                            ReferenceTarget::Item => "rendered",
                        };
                        if let Some(slots) = slots
                            && let Some(Value::String(html)) = resolved.get_mut(drawn)
                            && !html.is_empty()
                        {
                            *html = slots.slot(std::mem::take(html));
                        }
                        resolved
                    });
                // Named, but gone or not for this viewer: a template can
                // leave out the whole entry rather than draw its fallback.
                if resolved.is_none() && key.is_some() {
                    out.insert(format!("{}_unavailable", field.name), Value::Bool(true));
                }
                resolved
            }
            // The display kinds, which a component file cannot declare
            // (`Surface::PageBuilder`): a value in its domain, or nothing.
            FieldKind::Integer { .. }
            | FieldKind::Duration { .. }
            | FieldKind::Spacing
            | FieldKind::AspectRatio
            | FieldKind::Color
            | FieldKind::Field { .. }
            | FieldKind::Lens
            | FieldKind::Look
            | FieldKind::Email
            | FieldKind::Secret { .. }
            | FieldKind::ImageSet
            | FieldKind::Responsive { .. } => crate::settings_schema::validate::is_valid(
                &field.kind,
                value,
                &crate::settings_schema::ValidationContext::default(),
            )
            .then(|| value.clone()),
        };
        if let Some(v) = normalized {
            out.insert(field.name.clone(), v);
        }
    }
    Value::Object(out)
}

/// The classes the component's chosen select options add, space separated,
/// each checked against the component's declared `classes`.
fn variant_classes(def: &ComponentDefinition, props: &serde_json::Value) -> String {
    chosen_classes(&def.fields, &def.classes, props)
}

/// The classes the chosen options of `fields`' select fields add, each one
/// of `declared`, once, in field order.
fn chosen_classes(
    fields: &[FieldDefinition],
    declared: &[String],
    props: &serde_json::Value,
) -> String {
    let mut classes: Vec<&str> = Vec::new();
    for field in fields {
        let FieldKind::Select { options } = &field.kind else {
            continue;
        };
        let Some(choice) = props.get(&field.name).and_then(|v| v.as_str()) else {
            continue;
        };
        if let Some(class) = options
            .iter()
            .find(|o| o.value == choice)
            .and_then(|o| o.class.as_deref())
            && declared.iter().any(|c| c == class)
            && !classes.contains(&class)
        {
            classes.push(class);
        }
    }
    classes.join(" ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Render with the standard registry and no references, returning the HTML.
    fn render(page: &PuckPage, tera: &tera::Tera) -> String {
        render_puck_page(
            page,
            tera,
            &ComponentRegistry::new(),
            &ResolvedReferences::default(),
            false,
        )
        .unwrap()
        .html
    }

    fn test_tera() -> tera::Tera {
        let mut tera = tera::Tera::default();
        // `t`, on every real engine: the components' own words use it.
        tera.register_function("t", crate::i18n::TranslateFunction::new(None));
        // The markdown filter with min_heading support, rendering through the
        // kernel's one Markdown renderer as the real filter in engine.rs does.
        tera.register_filter(
            "markdown",
            |value: &tera::Value, args: &std::collections::HashMap<String, tera::Value>| {
                let Some(text) = value.as_str() else {
                    return Ok(tera::Value::String(String::new()));
                };
                let min_heading = args
                    .get("min_heading")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1) as usize;
                Ok(tera::Value::String(crate::theme::render_markdown(
                    text,
                    min_heading,
                )))
            },
        );

        let template_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("templates/pb");

        // Load all pb/*.html templates from the templates directory.
        // Load macros.html first so {% import %} resolves in other templates.
        if template_dir.exists() {
            let macros_path = template_dir.join("macros.html");
            if macros_path.exists() {
                let content = std::fs::read_to_string(&macros_path).unwrap();
                tera.add_raw_template("pb/macros.html", &content).unwrap();
            }
            for entry in std::fs::read_dir(&template_dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "html") {
                    let name = format!("pb/{}", path.file_name().unwrap().to_str().unwrap());
                    if name == "pb/macros.html" {
                        continue; // Already loaded
                    }
                    let content = std::fs::read_to_string(&path).unwrap();
                    tera.add_raw_template(&name, &content).unwrap();
                }
            }
        }

        tera
    }

    #[test]
    fn puck_json_deserializes() {
        let json_str = r#"{
            "root": { "title": "Test Page" },
            "content": [
                { "type": "Hero", "props": { "title": "Hello", "variant": "standard" } },
                { "type": "Columns", "props": { "layout": "1/2+1/2" }, "zones": {
                    "zone-0": [{ "type": "Cta", "props": { "heading": "Act Now" } }],
                    "zone-1": []
                }}
            ]
        }"#;

        let page: PuckPage = serde_json::from_str(json_str).unwrap();
        assert_eq!(page.content.len(), 2);
        assert_eq!(page.content[0].component_type, "Hero");
        assert_eq!(page.content[1].zones.len(), 2);
    }

    #[test]
    fn render_hero_standard() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "Hero",
                "props": {
                    "title": "Build Better Websites",
                    "subtitle": "Enterprise expertise",
                    "ctaText": "Get Started",
                    "ctaUrl": "/contact",
                    "variant": "standard"
                }
            }]
        }))
        .unwrap();

        let html = render(&page, &tera);
        assert!(html.contains("pb-hero--standard"), "html: {html}");
        assert!(html.contains("Build Better Websites"));
        assert!(html.contains("/contact"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn render_columns_with_nested_children() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "Columns",
                "props": { "layout": "2/3+1/3", "gap": "2rem" },
                "zones": {
                    "zone-0": [{
                        "type": "Cta",
                        "props": { "heading": "Left CTA", "buttonText": "Click", "buttonUrl": "/go" }
                    }],
                    "zone-1": [{
                        "type": "Hero",
                        "props": { "title": "Right Hero", "variant": "minimal" }
                    }]
                }
            }]
        }))
        .unwrap();

        let html = render(&page, &tera);
        assert!(html.contains("pb-columns"), "html: {html}");
        assert!(html.contains("Left CTA"));
        assert!(html.contains("Right Hero"));
    }

    #[test]
    fn render_text_block_with_markdown() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "TextBlock",
                "props": { "content": "## Hello\n\nThis is **bold**." }
            }]
        }))
        .unwrap();

        let html = render(&page, &tera);
        assert!(html.contains("pb-text-block"), "html: {html}");
        assert!(html.contains("<h2>"));
        assert!(html.contains("<strong>bold</strong>"));
    }

    #[test]
    fn render_unknown_component_skips() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "NonexistentWidget",
                "props": { "foo": "bar" }
            }]
        }))
        .unwrap();

        let html = render(&page, &tera);
        assert!(html.trim().is_empty());
    }

    #[test]
    fn render_xss_in_props_sanitized() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "Hero",
                "props": {
                    "title": "<script>alert('xss')</script>Legit Title",
                    "variant": "standard"
                }
            }]
        }))
        .unwrap();

        let html = render(&page, &tera);
        // Ammonia strips <script> elements. The title text in the <h2> must be
        // escaped (not executable). Note: aria-label attribute still contains the
        // raw title string, but attribute values can't execute scripts.
        assert!(
            html.contains("&lt;script&gt;"),
            "script should be HTML-escaped in heading text: {html}"
        );
        assert!(html.contains("Legit Title"));
    }

    #[test]
    fn render_max_recursion_depth_errors() {
        let tera = test_tera();
        let mut nested = json!({
            "type": "Hero",
            "props": { "title": "deepest", "variant": "minimal" }
        });
        for _ in 0..15 {
            nested = json!({
                "type": "Columns",
                "props": { "layout": "1/2+1/2" },
                "zones": { "zone-0": [nested] }
            });
        }
        let page: PuckPage = serde_json::from_value(json!({
            "content": [nested]
        }))
        .unwrap();

        let result = render_puck_page(
            &page,
            &tera,
            &ComponentRegistry::new(),
            &ResolvedReferences::default(),
            false,
        );
        assert!(result.is_err());
    }

    #[test]
    fn accessibility_blocks_missing_alt() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "ContentFeature",
                "props": {
                    "title": "Feature",
                    "imageUrl": "https://example.com/photo.jpg"
                }
            }]
        }))
        .unwrap();

        // Blocked: nothing for a visitor, the placeholder for an editor.
        let html = render(&page, &tera);
        assert_eq!(html.trim(), "", "should block: {html}");
        let editor = render_puck_page(
            &page,
            &tera,
            &ComponentRegistry::new(),
            &ResolvedReferences::default(),
            true,
        )
        .unwrap()
        .html;
        assert!(editor.contains("pb-render-error"), "should block: {editor}");
        assert!(editor.contains("Content Feature"), "names it: {editor}");
        assert!(!editor.contains("pb-feature"));
    }

    #[test]
    fn accessibility_allows_decorative_images() {
        let result = validate_accessibility(
            "ContentFeature",
            &json!({
                "imageUrl": "https://example.com/bg.jpg",
                "isDecorative": true
            }),
            None,
        );
        assert!(result.is_ok());
    }

    #[test]
    fn accessibility_blocks_h1_heading() {
        let result = validate_accessibility("Hero", &json!({ "headingLevel": 1 }), None);
        assert!(result.is_err());
    }

    #[test]
    fn accessibility_allows_h2_heading() {
        let result = validate_accessibility("Hero", &json!({ "headingLevel": 2 }), None);
        assert!(result.is_ok());
    }

    fn render_json(page: serde_json::Value, may_edit: bool) -> RenderedPage {
        let registry = ComponentRegistry::new();
        let page: PuckPage = serde_json::from_value(page).unwrap();
        render_puck_page(
            &page,
            engine().tera(),
            &registry,
            &ResolvedReferences::default(),
            may_edit,
        )
        .unwrap()
    }

    /// **B539.** A Hero at level 1 is the page heading, once.
    #[test]
    fn a_hero_at_level_one_is_the_page_heading() {
        let page = json!({ "content": [
            { "type": "Hero", "props": { "title": "Welcome", "headingLevel": 1 } },
            { "type": "TextBlock", "props": { "content": "Body" } }
        ] });
        let rendered = render_json(page, false);
        assert!(rendered.has_page_heading);
        assert_eq!(rendered.html.matches("<h1").count(), 1, "{}", rendered.html);

        let page = json!({ "content": [ { "type": "Hero", "props": { "title": "Welcome" } } ] });
        let rendered = render_json(page, false);
        assert!(!rendered.has_page_heading);
        assert!(!rendered.html.contains("<h1"));
    }

    /// **B539.** What `validate_page` refuses on save is refused at render
    /// too: a second level 1 component gives the placeholder, not a second h1.
    #[test]
    fn a_second_page_heading_is_not_drawn() {
        let page = json!({ "content": [
            { "type": "Hero", "props": { "title": "First", "headingLevel": 1 } },
            { "type": "Hero", "props": { "title": "Second", "headingLevel": 1 } }
        ] });
        let rendered = render_json(page.clone(), false);
        assert_eq!(rendered.html.matches("<h1").count(), 1, "{}", rendered.html);
        assert!(!rendered.html.contains("Second"));
        let rendered = render_json(page, true);
        assert_eq!(rendered.html.matches("<h1").count(), 1);
        assert!(
            rendered.html.contains("pb-render-error"),
            "{}",
            rendered.html
        );
    }

    /// **B539.** An accordion keeps its ids and ARIA, distinct per accordion.
    #[test]
    fn accordions_keep_prefixed_ids_and_references() {
        let accordion = json!({ "type": "Accordion", "props": { "items": [
            { "title": "One", "content": "A" }, { "title": "Two", "content": "B" }
        ] } });
        let rendered = render_json(json!({ "content": [accordion.clone(), accordion] }), false);
        let html = &rendered.html;
        for uid in ["1", "2"] {
            let panel = format!("pb-accordion-{uid}-content-1");
            assert!(html.contains(&format!(r#"id="{panel}""#)), "{html}");
            assert!(
                html.contains(&format!(r#"aria-controls="{panel}""#)),
                "{html}"
            );
            assert!(
                html.contains(&format!(
                    r#"aria-labelledby="pb-accordion-{uid}-summary-1""#
                )),
                "{html}"
            );
        }
        assert_eq!(html.matches(r#"id="pb-accordion-1-content-1""#).count(), 1);
    }

    /// **B539.** The Quote's avatar is decorative: it renders `alt=""`.
    #[test]
    fn a_quote_avatar_renders_with_empty_alt() {
        let page = json!({ "content": [ { "type": "BlockquoteExtended", "props": {
            "text": "Yes.", "attribution": "Ada", "imageUrl": "/files/ada.jpg"
        } } ] });
        let rendered = render_json(page, false);
        assert!(
            rendered
                .html
                .contains(r#"<img src="/files/ada.jpg" alt="""#),
            "{}",
            rendered.html
        );
    }

    #[test]
    fn accessibility_allows_h1_only_for_a_page_heading_component() {
        let registry = ComponentRegistry::new();
        let hero = registry.get("Hero");
        assert!(validate_accessibility("Hero", &json!({ "headingLevel": 1 }), hero).is_ok());
        let cta = registry.get("Cta");
        assert!(validate_accessibility("Cta", &json!({ "headingLevel": 1 }), cta).is_err());
    }

    // --- Heading hierarchy tests ---

    #[test]
    fn heading_hierarchy_skip_detected() {
        let html = r#"<h2>Title</h2><p>text</p><h5>Subtitle</h5>"#;
        let warnings = validate_heading_hierarchy(html);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("H2 → H5"), "got: {}", warnings[0]);
    }

    #[test]
    fn heading_hierarchy_valid() {
        let html = r#"<h2>Title</h2><h3>Sub</h3><h3>Sub2</h3><h2>Another</h2>"#;
        let warnings = validate_heading_hierarchy(html);
        assert!(warnings.is_empty());
    }

    #[test]
    fn heading_hierarchy_empty_page() {
        let warnings = validate_heading_hierarchy("<p>No headings here</p>");
        assert!(warnings.is_empty());
    }

    #[test]
    fn heading_hierarchy_going_up_is_fine() {
        // H4 → H2 (going up) is valid — only going deeper can skip
        let html = r#"<h2>A</h2><h3>B</h3><h4>C</h4><h2>D</h2>"#;
        let warnings = validate_heading_hierarchy(html);
        assert!(warnings.is_empty());
    }

    // --- Markdown heading rewrite tests ---

    #[test]
    fn markdown_heading_rewrite_promotes_h1_to_h2() {
        let result = rewrite_markdown_headings("# Title\n## Sub\n### Deep", 2);
        assert!(result.starts_with("## Title"), "got: {result}");
        assert!(result.contains("## Sub"));
        assert!(result.contains("### Deep"));
    }

    #[test]
    fn markdown_heading_rewrite_no_change_above_min() {
        let result = rewrite_markdown_headings("## Title\n### Sub", 2);
        assert_eq!(result, "## Title\n### Sub");
    }

    #[test]
    fn markdown_heading_rewrite_no_change_when_min_is_1() {
        let result = rewrite_markdown_headings("# Title", 1);
        assert_eq!(result, "# Title");
    }

    #[test]
    fn markdown_heading_rewrite_in_text_block() {
        let tera = test_tera();
        let page: PuckPage = serde_json::from_value(json!({
            "content": [{
                "type": "TextBlock",
                "props": { "content": "# This Should Be H2\n\nParagraph text." }
            }]
        }))
        .unwrap();

        let html = render(&page, &tera);
        // The template uses markdown(min_heading=2), so # becomes ##
        assert!(
            html.contains("<h2>") && !html.contains("<h1>"),
            "H1 should be rewritten to H2: {html}"
        );
    }

    // --- The registry-driven renderer ---

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/page_builder")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The kernel's real templates and filters, as a running server has them.
    fn engine() -> crate::theme::ThemeEngine {
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        crate::theme::ThemeEngine::new(&[templates], None, Default::default()).unwrap()
    }

    /// A page using every standard component, saved before components were
    /// declared in files, still validates and renders byte for byte the HTML
    /// it rendered then (`standard-page-pre-registry.html` was written by the
    /// renderer as it was before this change).
    #[test]
    fn a_page_saved_before_the_registry_validates_and_renders_the_same_html() {
        let json: serde_json::Value =
            serde_json::from_str(&fixture("standard-page-pre-registry.json")).unwrap();
        let registry = ComponentRegistry::new();
        let errors = registry.validate_page(&json);
        assert!(errors.is_empty(), "{errors:?}");

        let page: PuckPage = serde_json::from_value(json).unwrap();
        let rendered = render_puck_page(
            &page,
            engine().tera(),
            &registry,
            &ResolvedReferences::default(),
            false,
        )
        .unwrap();
        if std::env::var_os("TROVATO_UPDATE_FIXTURES").is_some() {
            std::fs::write(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/page_builder/standard-page-pre-registry.html"
                ),
                &rendered.html,
            )
            .unwrap();
        }
        assert_eq!(rendered.html, fixture("standard-page-pre-registry.html"));
        assert_eq!(rendered.stylesheets, vec![STANDARD_STYLESHEET]);
        // Its root is the title alone, and templates receive just that.
        assert_eq!(
            serde_json::Value::Object(rendered.root),
            json!({ "title": "A page saved before the component registry", "variant_classes": "" })
        );

        // With a plugin declaring page root fields enabled, the same page
        // still validates, renders the same HTML, and gets their defaults.
        let registry = root_registry();
        assert!(registry.validate_page(&json_fixture()).is_empty());
        let page: PuckPage = serde_json::from_value(json_fixture()).unwrap();
        let rendered = render_puck_page(
            &page,
            engine().tera(),
            &registry,
            &ResolvedReferences::default(),
            false,
        )
        .unwrap();
        assert_eq!(rendered.html, fixture("standard-page-pre-registry.html"));
        assert_eq!(rendered.root["footer_mode"], "default");
    }

    fn json_fixture() -> serde_json::Value {
        serde_json::from_str(&fixture("standard-page-pre-registry.json")).unwrap()
    }

    const ROOT: &str = r#"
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
[[fields]]
name = "footer_link"
type = "url"
"#;

    fn root_registry() -> ComponentRegistry {
        let dir = std::env::temp_dir().join(format!("trovato-pb-root-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::write(dir.join("components/page.root.toml"), ROOT).unwrap();
        let registry = ComponentRegistry::load(&[
            crate::content::page_builder_components::PluginComponentSource {
                name: "site".into(),
                dir: dir.clone(),
            },
        ])
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
        registry
    }

    fn root_of(page: serde_json::Value, registry: &ComponentRegistry) -> serde_json::Value {
        let page: PuckPage = serde_json::from_value(page).unwrap();
        serde_json::Value::Object(page_root_values(
            page.root.as_ref(),
            registry,
            &ResolvedReferences::default(),
        ))
    }

    #[test]
    fn page_root_values_are_normalized_with_defaults() {
        let registry = root_registry();
        // No value: the declared default.
        assert_eq!(
            root_of(
                json!({ "root": { "title": "T" }, "content": [] }),
                &registry
            ),
            json!({ "title": "T", "footer_mode": "default", "variant_classes": "" })
        );
        // A chosen option adds its declared class.
        assert_eq!(
            root_of(
                json!({ "root": { "footer_mode": "hide" }, "content": [] }),
                &registry
            ),
            json!({ "footer_mode": "hide", "variant_classes": "page--no-footer-cta" })
        );
        // Nested under props, as current Puck keeps it; rich text is rendered
        // and sanitized; an unsafe URL, an unknown option and an undeclared
        // key never reach a template.
        let root = root_of(
            json!({ "root": { "props": {
                "footer_mode": "custom",
                "footer_text": "# Call us\n\n<script>x</script>\n\nCall **now**",
                "footer_link": "javascript:alert(1)",
                "colour": "red"
            } }, "content": [] }),
            &registry,
        );
        assert_eq!(root["footer_mode"], "custom");
        let html = root["footer_text_html"].as_str().unwrap();
        assert!(html.contains("<h2>Call us</h2>"), "{html}");
        assert!(
            html.contains("<strong>now</strong>") && !html.contains("<script"),
            "{html}"
        );
        assert!(root.get("footer_link").is_none(), "{root}");
        assert!(root.get("colour").is_none(), "{root}");
        let root = root_of(
            json!({ "root": { "footer_mode": "blink" }, "content": [] }),
            &registry,
        );
        assert!(root.get("footer_mode").is_none(), "{root}");
        // No page builder content at all: the defaults.
        assert_eq!(
            page_root_defaults(&registry),
            json!({ "footer_mode": "default", "variant_classes": "" })
        );
        assert_eq!(
            page_root_defaults(&ComponentRegistry::new()),
            json!({ "variant_classes": "" })
        );
    }

    #[test]
    fn the_old_style_props_no_longer_reach_the_page() {
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "Hero", "props": {
                "title": "T", "variant": "standard", "backgroundImage": "/bg.jpg", "imageAlt": "x",
                "backgroundColor": "red;background:url(x)"
            } },
            { "type": "Columns", "props": { "layout": "1/2+1/2", "gap": "9rem" } },
            { "type": "SectionWrapper", "props": { "backgroundColor": "#000" } },
            { "type": "Cta", "props": { "heading": "x", "backgroundColor": "blue" } }
        ] }))
        .unwrap();
        let html = render(&page, engine().tera());
        assert!(!html.contains("style"), "{html}");
        assert!(!html.contains("9rem") && !html.contains("red"), "{html}");
        // The standard hero's background image is an <img> behind the text.
        assert!(
            html.contains(r#"<img class="pb-hero__background" src="/bg.jpg" alt="""#),
            "{html}"
        );
    }

    #[test]
    fn a_background_variant_adds_its_declared_class() {
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "Cta", "props": { "heading": "x", "background": "dark" } },
            { "type": "Columns", "props": { "layout": "1/2+1/2", "gapSize": "large" } },
            { "type": "SectionWrapper", "props": { "background": "brand" } },
            { "type": "Hero", "props": { "title": "T", "background": "light" } },
            { "type": "Cta", "props": { "heading": "y", "background": "neon" } }
        ] }))
        .unwrap();
        let html = render(&page, engine().tera());
        assert!(
            html.contains(r#"class="pb-cta pb-cta--inline pb-bg--dark""#),
            "{html}"
        );
        assert!(html.contains("pb-columns--gap-large"), "{html}");
        assert!(
            html.contains("pb-section--width-default pb-bg--brand"),
            "{html}"
        );
        assert!(html.contains("pb-hero--standard pb-bg--light"), "{html}");
        assert!(!html.contains("neon"), "{html}");
    }

    const TILES: &str = r#"
type = "Tiles"
label = "Tiles"
category = "marketing"
classes = ["tiles--dark"]
stylesheets = ["tiles.css"]
[[fields]]
name = "tone"
type = "select"
options = [{ value = "light" }, { value = "dark", class = "tiles--dark" }]
[[fields]]
name = "intro"
type = "rich_text"
[[fields]]
name = "hero"
type = "image"
[[fields]]
name = "tiles"
type = "list"
  [[fields.fields]]
  name = "link"
  type = "link"
"#;

    fn tiles_registry() -> ComponentRegistry {
        let dir = std::env::temp_dir().join(format!("trovato-pb-render-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::create_dir_all(dir.join("static")).unwrap();
        std::fs::write(dir.join("static/tiles.css"), "").unwrap();
        std::fs::write(dir.join("components/tiles.component.toml"), TILES).unwrap();
        let registry = ComponentRegistry::load(&[
            crate::content::page_builder_components::PluginComponentSource {
                name: "site".into(),
                dir: dir.clone(),
            },
        ])
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
        registry
    }

    fn tiles_tera() -> tera::Tera {
        let mut tera = engine().tera().clone();
        tera.add_raw_template(
            "pb/tiles.html",
            r#"<section class="tiles {{ variant_classes }}" style="color:red" onclick="x()">{{ intro_html | safe }}{% if hero %}<img src="{{ hero.src }}" alt="{{ hero.alt }}">{% endif %}{% for t in tiles %}{% if t.link %}<a href="{{ t.link.url }}"{% if t.link.new_tab %} target="_blank"{% endif %}>{{ t.link.label }}</a>{% endif %}{% endfor %}</section>"#,
        )
        .unwrap();
        tera
    }

    #[test]
    fn a_plugin_component_renders_its_declared_fields() {
        let registry = tiles_registry();
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "Tiles", "props": {
                "tone": "dark",
                "intro": "# Big\n\n<script>x()</script>\n\n*hi*",
                "hero": { "src": "/files/h.png", "alt": "A view", "decorative": false },
                "tiles": [
                    { "link": { "url": "/a", "label": "A", "new_tab": true } },
                    { "link": { "url": "javascript:alert(1)", "label": "B" } }
                ],
                "undeclared": "<b>never</b>"
            } }
        ] }))
        .unwrap();
        let rendered = render_puck_page(
            &page,
            &tiles_tera(),
            &registry,
            &ResolvedReferences::default(),
            false,
        )
        .unwrap();
        let html = rendered.html;
        assert!(html.contains(r#"class="tiles tiles--dark""#), "{html}");
        assert!(!html.contains("style="), "{html}");
        assert!(!html.contains("onclick"), "{html}");
        assert!(html.contains("<h2>Big</h2>"), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(html.contains("<em>hi</em>"), "{html}");
        assert!(
            html.contains(r#"<img src="/files/h.png" alt="A view">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/a" target="_blank" rel="noopener noreferrer">A</a>"#),
            "{html}"
        );
        assert!(!html.contains("javascript"), "{html}");
        assert!(!html.contains("never"), "{html}");
        assert_eq!(
            rendered.stylesheets,
            vec![STANDARD_STYLESHEET, "/static/plugins/site/tiles.css"]
        );
    }

    /// A declared image without alt text keeps its component off the page:
    /// a visitor sees nothing there, an editor the placeholder naming it, and
    /// neither the image.
    #[test]
    fn a_declared_image_without_alt_is_not_rendered() {
        let registry = tiles_registry();
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "Tiles", "props": { "hero": { "src": "/files/h.png", "alt": "" } } }
        ] }))
        .unwrap();
        let reason = validate_accessibility("Tiles", &page.content[0].props, registry.get("Tiles"))
            .unwrap_err();
        assert!(reason.contains("field 'hero'"), "{reason}");
        let draw = |may_edit| {
            render_puck_page(
                &page,
                &tiles_tera(),
                &registry,
                &ResolvedReferences::default(),
                may_edit,
            )
            .unwrap()
            .html
        };
        let visitor = draw(false);
        assert_eq!(visitor.trim(), "", "{visitor}");
        let editor = draw(true);
        assert!(
            editor.contains(
                r#"<div class="pb-render-error" role="note">The Tiles component could not be shown.</div>"#
            ),
            "{editor}"
        );
        assert!(!editor.contains("/files/h.png"), "{editor}");
    }

    const BROKEN: &str = r#"
type = "Broken"
label = "Broken banner"
category = "marketing"
[[fields]]
name = "title"
type = "text"
"#;

    /// The standard set and `Broken`, whose template fails at render.
    fn broken_registry() -> ComponentRegistry {
        let dir = std::env::temp_dir().join(format!("trovato-pb-broken-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::write(dir.join("components/broken.component.toml"), BROKEN).unwrap();
        let registry = ComponentRegistry::load(&[
            crate::content::page_builder_components::PluginComponentSource {
                name: "site".into(),
                dir: dir.clone(),
            },
        ])
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
        registry
    }

    fn broken_tera() -> tera::Tera {
        let mut tera = engine().tera().clone();
        // Parses, and fails when drawn: the variable does not exist.
        tera.add_raw_template(
            "pb/broken.html",
            r#"<div class="broken">{{ no_such_value.inner }}</div>"#,
        )
        .unwrap();
        tera
    }

    /// B538: a component whose template fails hides only itself, at the top
    /// level and inside a zone: the components around it render, a visitor
    /// sees nothing in its place, an editor the placeholder naming it.
    /// A parent that cannot be drawn takes off the sheets its children
    /// linked: the page links nothing for components it does not show.
    #[test]
    fn a_failing_parent_links_none_of_its_childrens_sheets() {
        let dir = std::env::temp_dir().join(format!("trovato-pb-styled-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::create_dir_all(dir.join("static")).unwrap();
        std::fs::write(dir.join("static/styled.css"), ".styled {}").unwrap();
        std::fs::write(dir.join("components/broken.component.toml"), BROKEN).unwrap();
        std::fs::write(
            dir.join("components/styled.component.toml"),
            "type = \"Styled\"\nlabel = \"Styled\"\ncategory = \"content\"\nstylesheets = [\"styled.css\"]\n",
        )
        .unwrap();
        let registry = ComponentRegistry::load(&[
            crate::content::page_builder_components::PluginComponentSource {
                name: "site".into(),
                dir: dir.clone(),
            },
        ])
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
        let mut tera = broken_tera();
        let template = registry.get("Styled").unwrap().template.clone();
        tera.add_raw_template(&template, r#"<p class="styled">Styled child</p>"#)
            .unwrap();
        let draw = |content: serde_json::Value| {
            let page: PuckPage = serde_json::from_value(json!({ "content": content })).unwrap();
            render_puck_page(
                &page,
                &tera,
                &registry,
                &ResolvedReferences::default(),
                true,
            )
            .unwrap()
        };
        let alone = draw(json!([{ "type": "Styled", "props": {} }]));
        assert!(alone.html.contains("Styled child"), "{}", alone.html);
        let sheet = alone
            .stylesheets
            .iter()
            .find(|s| s.ends_with("styled.css"))
            .expect("the child links its sheet when shown")
            .clone();
        let nested = draw(json!([{ "type": "Broken", "props": {}, "zones": {
            "content": [{ "type": "Styled", "props": {} }]
        } }]));
        assert!(nested.html.contains("pb-render-error"), "{}", nested.html);
        assert!(!nested.html.contains("Styled child"), "{}", nested.html);
        assert!(
            !nested.stylesheets.contains(&sheet),
            "{:?}",
            nested.stylesheets
        );
    }

    /// When even the note's template cannot be drawn, the note built in its
    /// place is translated as the template's words are.
    #[test]
    fn the_fallback_note_is_translated() {
        let registry = broken_registry();
        let mut tera = broken_tera();
        tera.add_raw_template(RENDER_ERROR_TEMPLATE, "{{ no_such_value.inner }}")
            .unwrap();
        let page: PuckPage =
            serde_json::from_value(json!({ "content": [ { "type": "Broken", "props": {} } ] }))
                .unwrap();
        let html = crate::i18n::scope(crate::i18n::PSEUDO_ACCENTED, || {
            render_puck_page(
                &page,
                &tera,
                &registry,
                &ResolvedReferences::default(),
                true,
            )
            .unwrap()
            .html
        });
        assert!(
            html.starts_with(r#"<div class="pb-render-error" role="note">["#),
            "{html}"
        );
        assert!(html.contains("Broken banner"), "{html}");
        assert!(!html.contains("could not be shown"), "{html}");
    }

    #[test]
    fn a_component_that_fails_to_render_hides_only_itself() {
        let registry = broken_registry();
        let tera = broken_tera();
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "TextBlock", "props": { "content": "First block" } },
            { "type": "Broken", "props": { "title": "never shown" } },
            { "type": "Columns", "props": { "layout": "1/2+1/2" }, "zones": {
                "zone-0": [
                    { "type": "TextBlock", "props": { "content": "Nested before" } },
                    { "type": "Broken", "props": { "title": "never shown" } },
                    { "type": "TextBlock", "props": { "content": "Nested after" } }
                ]
            } }
        ] }))
        .unwrap();
        let draw = |may_edit| {
            render_puck_page(
                &page,
                &tera,
                &registry,
                &ResolvedReferences::default(),
                may_edit,
            )
            .expect("one failing component does not fail the page")
            .html
        };
        let placeholder = r#"<div class="pb-render-error" role="note">The Broken banner component could not be shown.</div>"#;

        let visitor = draw(false);
        for shown in ["First block", "pb-columns", "Nested before", "Nested after"] {
            assert!(visitor.contains(shown), "{shown} missing: {visitor}");
        }
        assert!(!visitor.contains("pb-render-error"), "{visitor}");
        assert!(!visitor.contains("broken"), "{visitor}");

        let editor = draw(true);
        for shown in ["First block", "pb-columns", "Nested before", "Nested after"] {
            assert!(editor.contains(shown), "{shown} missing: {editor}");
        }
        assert_eq!(editor.matches(placeholder).count(), 2, "{editor}");
        let nested = editor.find("Nested before").unwrap();
        let nested_placeholder = editor.rfind(placeholder).unwrap();
        assert!(
            nested < nested_placeholder
                && nested_placeholder < editor.find("Nested after").unwrap(),
            "the nested placeholder stands where its component was: {editor}"
        );
        assert!(
            editor.find("First block").unwrap() < editor.find(placeholder).unwrap(),
            "{editor}"
        );
    }

    /// The canvas preview draws a component's zones as empty slots, one per
    /// zone it holds, and nothing of their children.
    #[test]
    fn the_canvas_preview_draws_zones_as_slots() {
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "Columns", "props": { "layout": "1/2+1/2" }, "zones": {
                "zone-0": [ { "type": "TextBlock", "props": { "content": "Child" } } ],
                "zone-1": [],
                "bad zone\"": []
            } }
        ] }))
        .unwrap();
        let html = render_puck_preview(
            &page,
            &engine().tera().clone(),
            &ComponentRegistry::new(),
            &ResolvedReferences::default(),
            true,
        )
        .unwrap()
        .html;
        assert!(
            html.contains(r#"<div class="pb-zone-slot pb-zone-slot--zone-0"></div>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<div class="pb-zone-slot pb-zone-slot--zone-1"></div>"#),
            "{html}"
        );
        assert!(!html.contains("Child"), "{html}");
        assert!(!html.contains("bad"), "{html}");
    }

    #[test]
    fn references_are_collected_once() {
        let registry = ComponentRegistry::load(&[]).unwrap();
        let page: PuckPage =
            serde_json::from_value(json!({ "content": [ { "type": "Hero", "props": {} } ] }))
                .unwrap();
        assert!(collect_references(&page, &registry).is_empty());
    }

    /// References in zones are collected in the order the zones are drawn,
    /// on every parse of the page, so the references a limit leaves out are
    /// the same ones, and the last drawn, on every render.
    #[test]
    fn references_in_zones_are_collected_in_drawn_order() {
        let registry = ComponentRegistry::load(&[]).unwrap();
        let zones: serde_json::Map<String, serde_json::Value> = (0..4)
            .map(|z| {
                let grids: Vec<serde_json::Value> = (0..6)
                    .map(|n| {
                        json!({ "type": "CardGrid",
                                "props": { "listing": format!("g_{z}_{n}") } })
                    })
                    .collect();
                (format!("zone-{z}"), json!(grids))
            })
            .collect();
        let value = json!({ "content": [
            { "type": "Columns", "props": { "layout": "1/4+1/4+1/4+1/4" }, "zones": zones }
        ] });
        let expected: Vec<String> = (0..4)
            .flat_map(|z| (0..6).map(move |n| format!("g_{z}_{n}")))
            .collect();
        for _ in 0..20 {
            let page: PuckPage = serde_json::from_value(value.clone()).unwrap();
            let keys = collect_references(&page, &registry);
            let ids: Vec<&str> = keys.iter().map(|k| k.id.as_str()).collect();
            assert_eq!(ids, expected);
            let (_, over) = within_limits(keys);
            let over: Vec<&str> = over.iter().map(|k| k.id.as_str()).collect();
            assert_eq!(over, ["g_3_2", "g_3_3", "g_3_4", "g_3_5"]);
        }
    }

    const PICKS: &str = r#"
type = "Picks"
label = "Picks"
category = "content"
template = "pb/picks.html"

[[fields]]
name = "story"
type = "reference"
target = "item"
item_type = "blog"

[[fields]]
name = "latest"
type = "reference"
target = "gather"
limit = 3
"#;

    #[test]
    fn a_reference_renders_what_it_resolved_to_if_its_type_matches() {
        let dir = std::env::temp_dir().join(format!("trovato-pb-refs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::write(dir.join("components/picks.component.toml"), PICKS).unwrap();
        let registry = ComponentRegistry::load(&[
            crate::content::page_builder_components::PluginComponentSource {
                name: "site".into(),
                dir: dir.clone(),
            },
        ])
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
        let mut tera = engine().tera().clone();
        tera.add_raw_template(
            "pb/picks.html",
            r#"<div>{% if story %}<a href="{{ story.url }}">{{ story.title }}</a>{% endif %}{% if latest %}<p>{{ latest.label }}</p>{% endif %}</div>"#,
        )
        .unwrap();

        let blog = "0190a000-0000-7000-8000-000000000001";
        let page_item = "0190a000-0000-7000-8000-000000000002";
        let page: PuckPage = serde_json::from_value(json!({ "content": [
            { "type": "Picks", "props": { "story": blog, "latest": "recent" } },
            { "type": "Picks", "props": { "story": page_item, "latest": "recent" } }
        ] }))
        .unwrap();
        let keys = collect_references(&page, &registry);
        assert_eq!(keys.len(), 3, "the gather is collected once: {keys:?}");
        assert!(
            keys.iter()
                .any(|k| k.target == ReferenceTarget::Gather && k.limit == 3)
        );

        let mut resolved = ResolvedReferences::default();
        for key in &keys {
            let value = match (key.target, key.id.as_str()) {
                (ReferenceTarget::Gather, _) => json!({ "label": "Recent posts" }),
                (_, id) if id == blog => {
                    json!({ "title": "A blog post", "type": "blog", "url": "/b" })
                }
                _ => json!({ "title": "A plain page", "type": "page", "url": "/p" }),
            };
            resolved.insert(key, value);
        }
        let html = render_puck_page(&page, &tera, &registry, &resolved, false)
            .unwrap()
            .html;
        assert!(html.contains(">A blog post</a>"), "{html}");
        assert!(!html.contains("A plain page"), "{html}");
        assert_eq!(html.matches("Recent posts").count(), 2, "{html}");
    }

    /// Every shipped component file (the kernel's and every in tree
    /// plugin's) parses, normalises and validates exactly as the fixture
    /// recorded before the settings schema took over the field kinds (B478b).
    /// Each field of each component and page root file is given a fixed set
    /// of probe values; the definitions as the API serves them, the
    /// template's view of each probe and the save's errors for it are all
    /// compared. Regenerate (only for an intended change) with
    /// `TROVATO_UPDATE_FIXTURES=1 cargo test -p trovato-kernel --lib component_round_trip`.
    #[test]
    fn component_round_trip_is_unchanged() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut plugins = Vec::new();
        for entry in std::fs::read_dir(root.join("plugins")).unwrap() {
            let dir = entry.unwrap().path();
            if dir.join("components").is_dir() {
                plugins.push(
                    crate::content::page_builder_components::PluginComponentSource {
                        name: dir.file_name().unwrap().to_string_lossy().into_owned(),
                        dir,
                    },
                );
            }
        }
        let registry = ComponentRegistry::load(&plugins).unwrap();

        let item_id = "6f1c2a52-8a4e-4f53-9a43-0d5c1c3f6a10";
        let mut references = ResolvedReferences::default();
        // Resolved whatever row limit or lens the field declares, as the
        // fixture recorded before the key held them (B540).
        for lens in crate::display::lens::KERNEL_LENSES {
            references.insert(
                &ReferenceKey {
                    target: ReferenceTarget::Item,
                    id: item_id.into(),
                    limit: 10,
                    lens: Some((*lens).to_string()),
                    args: BTreeMap::new(),
                },
                json!({ "type": "page", "title": "Resolved" }),
            );
        }
        for limit in 1..=crate::settings_schema::kind::MAX_GATHER_LIMIT {
            references.insert(
                &ReferenceKey {
                    target: ReferenceTarget::Gather,
                    id: "recent_posts".into(),
                    limit,
                    lens: None,
                    args: BTreeMap::new(),
                },
                json!({ "rows": [] }),
            );
        }

        let long = "x".repeat(300);
        let mut probes = vec![
            json!(null),
            json!(""),
            json!("text"),
            json!(long),
            json!(0),
            json!(1),
            json!(2),
            json!(3),
            json!(7),
            json!(-1),
            json!(2.5),
            json!(1000000),
            json!(true),
            json!(false),
            json!("/about"),
            json!("https://example.com/a"),
            json!("javascript:alert(1)"),
            json!("# Heading\n\nSome *text*."),
            json!({ "src": "/files/a.jpg", "alt": "A" }),
            json!({ "src": "/files/a.jpg", "alt": "", "decorative": true }),
            json!({ "src": "/files/a.jpg", "alt": "" }),
            json!({ "src": "javascript:x", "alt": "A" }),
            json!({ "url": "/x", "label": "X" }),
            json!({ "url": "/x", "label": "", "new_tab": true }),
            json!({ "url": "/x", "label": "X", "new_tab": "yes" }),
            json!({ "url": "data:x", "label": "X" }),
            json!([]),
            json!([{}]),
            json!([{ "title": "A", "text": "B", "label": "C", "url": "/u" }, "x"]),
            json!(item_id),
            json!("recent_posts"),
            json!("Not An Id"),
            json!({ "anything": 1 }),
        ];
        let mut options = Vec::new();
        let defs: Vec<&FieldDefinition> = registry
            .all()
            .into_iter()
            .flat_map(|d| d.fields.iter())
            .chain(registry.root_field_definitions().iter())
            .collect();
        for field in &defs {
            if let FieldKind::Select { options: opts } = &field.kind {
                for o in opts {
                    options.push(json!(o.value));
                }
            }
        }
        probes.extend(options);

        // Each run below is the probe at the same position in this list.
        let mut out = serde_json::Map::new();
        out.insert("(probes)".into(), json!(probes));
        out.insert("registry".into(), registry.api_response());
        for def in registry.all() {
            let mut per_field = serde_json::Map::new();
            for field in &def.fields {
                let mut runs = Vec::new();
                for probe in &probes {
                    let props = json!({ field.name.clone(): probe });
                    let page = json!({ "content": [{ "type": def.type_name, "props": props }] });
                    let errors: Vec<String> = registry
                        .validate_page(&page)
                        .iter()
                        .map(ToString::to_string)
                        .collect();
                    runs.push(json!({
                        "normalised": normalize_props(&def.fields, &props, &references, component_lens(&def.fields, &props), None),
                        "classes": variant_classes(def, &props),
                        "errors": errors,
                    }));
                }
                per_field.insert(field.name.clone(), serde_json::Value::Array(runs));
            }
            out.insert(def.type_name.clone(), serde_json::Value::Object(per_field));
        }
        let mut root_runs = serde_json::Map::new();
        for field in registry.root_field_definitions() {
            let mut runs = Vec::new();
            for probe in &probes {
                let page = json!({ "content": [], "root": { field.name.clone(): probe } });
                let parsed: PuckPage = serde_json::from_value(page.clone()).unwrap();
                let errors: Vec<String> = registry
                    .validate_page(&page)
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                runs.push(json!({
                    "values": page_root_values(parsed.root.as_ref(), &registry, &references),
                    "errors": errors,
                }));
            }
            root_runs.insert(field.name.clone(), serde_json::Value::Array(runs));
        }
        out.insert("(root)".into(), serde_json::Value::Object(root_runs));

        // One line per component, compact, so a change shows as the lines
        // of the components it touches.
        let mut current = String::new();
        for (key, value) in &out {
            current.push_str(&serde_json::to_string(&json!({ key.clone(): value })).unwrap());
            current.push('\n');
        }
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/page_builder/component-round-trip.json");
        if std::env::var_os("TROVATO_UPDATE_FIXTURES").is_some() {
            std::fs::write(&path, &current).unwrap();
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            committed == current,
            "{} differs from what the component files now give",
            path.display()
        );
    }

    // =========================================================================
    // BG194: the kernel's drawn markup is kept out of the page builder's
    // cleaning, and nothing else is.
    // =========================================================================

    const DRAWN: &str = r#"
type = "Drawn"
label = "Drawn"
category = "content"
template = "pb/drawn.html"
zones = ["inner"]

[[fields]]
name = "listing"
type = "reference"
target = "gather"
limit = 3

[[fields]]
name = "story"
type = "reference"
target = "item"

[[fields]]
name = "note"
type = "text"
"#;

    /// What the kernel drew for the gather: a behaviour, its data, a button
    /// and ids that name each other.
    const LISTING_HTML: &str = r##"<div class="spread" id="rows-ref-3"><div class="map-list" data-map-list=""><div class="map" data-behaviour="map" role="region" aria-label="Map" hidden=""></div><ol data-rows-list=""><li data-map-card="" data-lat="45.1" data-lon="9.2"><button type="button" class="map-list__show" data-map-show="" hidden="" aria-controls="rows-ref-3">Show on map</button><a href="#rows-ref-3">Top</a></li></ol></div></div>"##;

    /// What the kernel drew for the item: a lens whose picture opens in the
    /// photo viewer.
    const CARD_HTML: &str = r#"<article class="lens lens--card"><a href="/files/p.png" data-behaviour="lightbox" data-label-close="Close"><img src="/files/p.png" alt="P"></a></article>"#;

    const STORY: &str = "0190a000-0000-7000-8000-0000000000aa";

    /// A registry with the `Drawn` component, the standard engine with its
    /// template `template`, and its two references resolved.
    fn drawn_fixture(template: &str) -> (ComponentRegistry, tera::Tera, ResolvedReferences) {
        let dir = std::env::temp_dir().join(format!("trovato-pb-drawn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("components")).unwrap();
        std::fs::write(dir.join("components/drawn.component.toml"), DRAWN).unwrap();
        let registry = ComponentRegistry::load(&[
            crate::content::page_builder_components::PluginComponentSource {
                name: "site".into(),
                dir: dir.clone(),
            },
        ])
        .unwrap();
        std::fs::remove_dir_all(dir).ok();
        let mut tera = engine().tera().clone();
        tera.add_raw_template("pb/drawn.html", template).unwrap();
        let page = drawn_page(json!({}));
        let mut resolved = ResolvedReferences::default();
        for key in collect_references(&page, &registry) {
            let value = match key.target {
                ReferenceTarget::Gather => {
                    json!({ "label": "Places", "rows": [], "html": LISTING_HTML })
                }
                ReferenceTarget::Item => {
                    json!({ "title": "P", "url": "/p", "rendered": CARD_HTML })
                }
            };
            resolved.insert(&key, value);
        }
        (registry, tera, resolved)
    }

    /// A page of one `Drawn` component naming both references, `zones` its
    /// zones.
    fn drawn_page(zones: serde_json::Value) -> PuckPage {
        serde_json::from_value(json!({ "content": [
            { "type": "Drawn", "props": { "listing": "places", "story": STORY,
                                          "note": "a note" },
              "zones": zones }
        ] }))
        .unwrap()
    }

    fn draw(
        page: &PuckPage,
        fixture: &(ComponentRegistry, tera::Tera, ResolvedReferences),
    ) -> String {
        render_puck_page(page, &fixture.1, &fixture.0, &fixture.2, false)
            .unwrap()
            .html
    }

    /// [`LISTING_HTML`] with its ids given `prefix`, as a page builder page
    /// names them.
    fn listing_with_prefix(prefix: &str) -> String {
        LISTING_HTML
            .replace("id=\"rows-ref-3\"", &format!("id=\"{prefix}rows-ref-3\""))
            .replace(
                "aria-controls=\"rows-ref-3\"",
                &format!("aria-controls=\"{prefix}rows-ref-3\""),
            )
            .replace(
                "href=\"#rows-ref-3\"",
                &format!("href=\"#{prefix}rows-ref-3\""),
            )
    }

    #[test]
    fn a_drawn_listing_and_card_reach_the_page_as_drawn() {
        let fixture = drawn_fixture(
            r#"<div class="pb-drawn"><div class="pb-drawn__listing">{{ listing.html | safe }}</div>
<div class="pb-drawn__card">
  {{ story.rendered | safe }}
</div></div>"#,
        );
        let html = draw(&drawn_page(json!({})), &fixture);
        assert!(html.contains(&listing_with_prefix("pb-")), "{html}");
        assert!(html.contains(CARD_HTML), "{html}");
        assert!(!html.contains('\u{E001}'), "{html}");
    }

    #[test]
    fn a_drawn_listing_in_a_zone_reaches_the_page_as_drawn() {
        let fixture = drawn_fixture(
            r#"<section class="pb-drawn">{% if zones %}{% for key, children in zones %}<div class="pb-drawn__zone">{% for child in children %}{{ child | safe }}{% endfor %}</div>{% endfor %}{% endif %}<div>{{ listing.html | safe }}</div></section>"#,
        );
        let inner = json!({ "type": "Drawn", "props": { "listing": "places", "story": STORY } });
        let deeper = json!({ "type": "Drawn", "props": { "listing": "places" },
                             "zones": { "inner": [inner.clone()] } });
        let html = draw(&drawn_page(json!({ "inner": [inner, deeper] })), &fixture);
        // The outer component's, its two children's and the grandchild's.
        assert_eq!(html.matches("data-behaviour=\"map\"").count(), 4, "{html}");
        assert!(html.contains(&listing_with_prefix("pb-")), "{html}");
        // One listing drawn four times: every id given once, and each
        // control still names its own list.
        let ids: Vec<&str> = html
            .match_indices(" id=\"")
            .map(|(at, _)| {
                let from = at + 5;
                &html[from..from + html[from..].find('"').unwrap()]
            })
            .collect();
        let unique: std::collections::HashSet<&&str> = ids.iter().collect();
        assert_eq!(ids.len(), 4, "{html}");
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
        for id in &ids {
            assert!(
                html.contains(&format!("aria-controls=\"{id}\"")),
                "{id}: {html}"
            );
            assert!(html.contains(&format!("href=\"#{id}\"")), "{id}: {html}");
        }
    }

    /// A plugin's template that writes markup of its own, or puts the
    /// marker anywhere but as content of its own, gets nothing for it.
    #[test]
    fn a_template_cannot_use_the_marker_or_write_what_the_cleaning_removes() {
        let fixture = drawn_fixture(
            r#"<div class="pb-drawn" title="{{ listing.html }}">t</div>
<p lang="{{ listing.html }}">l</p>
<a href="/{{ listing.html }}">h</a>
<!-- {{ listing.html | safe }} -->
<iframe src="https://www.youtube-nocookie.com/embed/x" title="v">{{ listing.html | safe }}</iframe>
<p>before {{ listing.html | safe }} after</p>
<p>{{ listing.html | truncate(length=5) }}</p>
<{{ listing.html }}>
<script>{{ listing.html | safe }}</script>
<textarea>x {{ story.rendered | safe }}</textarea>
<a href="/o" onclick="go()">o</a><div data-behaviour="map" data-lat="1"><button type="button">b</button></div>
<p>{{ note }}</p>"#,
        );
        let mut page = drawn_page(json!({}));
        page.content[0].props["note"] =
            json!("\u{E001}00000000000000000000000000000000-0\u{E001} \u{E001}forged\u{E001}");
        let html = draw(&page, &fixture);
        assert!(!html.contains("data-behaviour"), "{html}");
        assert!(!html.contains("data-map-show"), "{html}");
        assert!(!html.contains("data-lat"), "{html}");
        assert!(!html.contains("<button"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("lens--card"), "{html}");
        assert!(!html.contains('\u{E001}'), "{html}");
        assert!(
            html.contains("forged"),
            "a forged marker's text stays text: {html}"
        );
    }

    /// What an editor types is cleaned as before, whether or not a listing
    /// is drawn beside it.
    #[test]
    fn what_an_editor_types_is_cleaned_beside_a_drawn_listing() {
        let fixture = drawn_fixture(
            r#"<div class="pb-drawn"><p>{{ note | safe }}</p><div>{{ listing.html | safe }}</div></div>"#,
        );
        let mut page = drawn_page(json!({}));
        page.content[0].props["note"] = json!(
            "<script>x()</script><a onclick=\"go()\">a</a><div data-behaviour=\"map\">m</div><button>b</button>"
        );
        let html = draw(&page, &fixture);
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
        assert_eq!(
            html.matches("data-behaviour").count(),
            1,
            "the listing's own: {html}"
        );
        assert_eq!(
            html.matches("<button").count(),
            1,
            "the listing's own: {html}"
        );
    }

    /// A reference the viewer may not see leaves neither its drawing nor a
    /// marker.
    #[test]
    fn an_unresolved_reference_leaves_nothing() {
        let mut fixture = drawn_fixture(
            r#"<div class="pb-drawn">{% if listing %}{{ listing.html | safe }}{% endif %}{% if story_unavailable %}<p>gone</p>{% endif %}</div>"#,
        );
        fixture.2 = ResolvedReferences::default();
        let html = draw(&drawn_page(json!({})), &fixture);
        assert_eq!(html, r#"<div class="pb-drawn"><p>gone</p></div>"#);
    }

    /// Each render's markers are its own: another render's marker, or one
    /// with a slot number past the last, is not one of them.
    #[test]
    fn a_marker_names_only_a_slot_of_its_own_render() {
        let (one, two) = (Drawn::new(), Drawn::new());
        let marker = one.slot("<b>one</b>".into());
        let theirs = two.slot("<b>two</b>".into());
        assert_ne!(marker, theirs);
        assert_eq!(one.place(&format!("<p>{marker}</p>")), "<p><b>one</b></p>");
        assert_eq!(
            one.place(&format!("<p>{theirs}</p>")),
            format!("<p>{}</p>", theirs.replace(MARK, ""))
        );
        let past = marker.replace("-0\u{E001}", "-1\u{E001}");
        assert_eq!(
            one.place(&format!("<p>{past}</p>")),
            format!("<p>{}</p>", past.replace(MARK, ""))
        );
        // Placed twice, the markup keeps ids of its own each time.
        let ids = Drawn::new();
        let list = ids.slot(r##"<ol id="rows"><li><a href="#rows">x</a></li></ol>"##.into());
        assert_eq!(
            ids.place(&format!("<div>{list}</div>\n<div> {list} </div>")),
            r##"<div><ol id="pb-rows"><li><a href="#pb-rows">x</a></li></ol></div>
<div> <ol id="pb-2-rows"><li><a href="#pb-2-rows">x</a></li></ol> </div>"##
        );
    }
}
