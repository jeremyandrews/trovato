//! [`plan_display`]: one item, its lens configuration, what the viewer may
//! see and the data loaded for it, in; the [`DisplayTree`] a template
//! draws, out.
//!
//! Pure: no database, no cache, no Tera, no plugin, no clock. Everything it
//! reads is in [`DisplayInput`], loaded first (`super::load`), and the same
//! input always plans the same tree. `tap_item_view` is not dispatched here,
//! nor by anything this module calls: the item page dispatches it once,
//! before the plan runs, and nothing else ever does.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::lens::{LabelPosition, LensField, ResolvedLens};
use super::looks;
use super::prepare::{self, values_of};
use super::tree::{
    DisplayTree, FieldNode, GroupNode, LensNode, LinkValue, Part, Prepared, RegionNode, Section,
    Target, TelephoneValue,
};
use crate::content::FilterPipeline;
use crate::settings_schema::{ValidationContext, resolve_heading_level};

/// How deep lenses nest: the item a page draws is at depth 0, and a
/// reference drawn through a lens at depth 3 draws its own references as
/// linked labels.
pub const MAX_DEPTH: usize = 3;

/// The fields of an item the viewer may see: what the item's field access
/// filter left. A value reaches the tree only when its field is here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FieldVisibility {
    allowed: std::collections::BTreeSet<String>,
}

impl FieldVisibility {
    /// The fields `names` allows.
    pub fn allow<I: IntoIterator<Item = S>, S: Into<String>>(names: I) -> Self {
        Self {
            allowed: names.into_iter().map(Into::into).collect(),
        }
    }

    /// The keys of `fields`, an item's fields after its field access filter
    /// ran: the item page's rule, where a field the viewer may not see is
    /// not in the item at all.
    pub fn of_filtered(fields: &Value) -> Self {
        Self::allow(
            fields
                .as_object()
                .into_iter()
                .flat_map(|o| o.keys().cloned()),
        )
    }

    /// Whether `field` may be shown.
    pub fn allows(&self, field: &str) -> bool {
        self.allowed.contains(field)
    }
}

/// One step of the traversal path: an item, or a gather a page builder
/// field draws.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Step {
    /// An item.
    Item(Uuid),
    /// A gather, by query id.
    Gather(String),
    /// The page's own item when it has no id yet (the form preview): the
    /// root of the path, so what it references starts at depth one.
    Unsaved,
}

/// The items and gathers between the page and the thing being drawn: one
/// budget, shared by references drawn through a lens and page builder
/// gather references (`docs/design/display.md`, "One traversal budget").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TraversalPath {
    steps: Vec<Step>,
}

impl TraversalPath {
    /// The path of a page drawing `item`.
    pub fn starting_at(item: Option<Uuid>) -> Self {
        Self {
            steps: vec![item.map_or(Step::Unsaved, Step::Item)],
        }
    }

    /// How many steps below the page the end of the path is.
    pub fn depth(&self) -> usize {
        self.steps.len().saturating_sub(1)
    }

    /// Whether a step to `next` may be taken: under the depth limit and not
    /// already on the path (a cycle).
    pub fn may_enter(&self, next: &Step) -> bool {
        self.depth() < MAX_DEPTH && !self.steps.contains(next)
    }

    /// The path one step further.
    pub fn enter(&self, next: Step) -> Self {
        let mut steps = self.steps.clone();
        steps.push(next);
        Self { steps }
    }
}

/// One item as the plan reads it.
#[derive(Debug, Clone, Serialize)]
pub struct ItemData {
    /// Its id, `None` for an item not saved yet (the form preview).
    pub id: Option<Uuid>,
    /// Its type.
    pub item_type: String,
    /// Its title.
    pub title: String,
    /// Its fields, already cut by its field access filter.
    pub fields: Value,
    /// Its type's field definitions, in the type's order.
    pub definitions: Vec<FieldDefinition>,
    /// What the pseudo fields show: its address, dates, author, type label
    /// and search excerpt, as the page loaded them.
    pub meta: ItemMeta,
}

/// What an item's pseudo fields (`title`, `created`, `changed`, `author`,
/// `type`, `read_more`, `excerpt`) show beyond its title.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ItemMeta {
    /// Its address, its alias when the page resolved one; `None` is
    /// `/item/<id>`; empty for an item with no page of its own.
    pub url: Option<String>,
    /// When it was created, Unix seconds.
    pub created: Option<i64>,
    /// When it last changed, Unix seconds.
    pub changed: Option<i64>,
    /// Its author, when the page shows one.
    pub author: Option<Author>,
    /// Its type's label.
    pub type_label: Option<String>,
    /// The search excerpt with the matches highlighted: markup the snippet
    /// renderer built from text it escaped once (`crate::search::snippet`).
    pub excerpt: Option<String>,
    /// Whether it is a comment, for one a field points at: drawn as
    /// [`Context::every_value`] says.
    pub comment: bool,
}

/// An item's author as a byline shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Author {
    /// The name shown.
    pub name: String,
    /// Their page, when they have one.
    pub url: Option<String>,
}

/// A category term as the category looks draw it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Term {
    /// Its label.
    pub label: String,
    /// Its page, when the site serves one.
    pub url: Option<String>,
    /// Its ancestors from the root, then itself, for `category_trail`.
    pub trail: Vec<TrailStep>,
}

/// One step of a term's hierarchy trail.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrailStep {
    /// The term's label.
    pub label: String,
    /// Its page, when the site serves one.
    pub url: Option<String>,
}

/// What the page loaded for the plan to read: files, referenced items,
/// aliases, page builder output. All of it already cut to what the viewer
/// may see.
#[derive(Debug, Clone, Default)]
pub struct Support {
    /// Every file the page may show the viewer, by id, each
    /// `{id, url, filename, mime, size, alt}`.
    /// A media item of a `Media` field is here by its own id, with its current
    /// file's address, type and size (`content::media_load`).
    pub files: HashMap<Uuid, Value>,
    /// For the `record_reference_template` look: each RecordReference field
    /// of the page's item, its viewable targets as the template reads them.
    pub references: HashMap<String, Vec<Value>>,
    /// For the reference looks: every referenced item the viewer may view,
    /// with its fields cut by its field access filter, to the depth the
    /// lenses in use reach.
    pub items: HashMap<Uuid, ItemData>,
    /// The lens configurations a nested item may be drawn with, by
    /// `(item_type, lens)`.
    pub lenses: HashMap<(String, String), ResolvedLens>,
    /// The alias of each `/item/<uuid>` a Link field names.
    pub link_aliases: HashMap<String, String>,
    /// Each page builder field of the page's item, drawn.
    pub page_builder: HashMap<String, String>,
    /// A page builder field of the page's item holds the page's level 1
    /// heading, so the `full` lens leaves out its own title heading.
    pub page_heading: bool,
    /// The field kinds the loaded plugins declare, for the `plugin_kind` look.
    pub field_kinds: crate::content::field_kinds::FieldKinds,
    /// What the plugins' render taps answered, sanitised, by `(field, delta)`.
    pub plugin_html: HashMap<(String, usize), String>,
    /// Every category term a category look names, by id.
    pub terms: HashMap<Uuid, Term>,
    /// Whether the image styles plugin serves derivatives: without it an
    /// image look draws the original file whatever style it names.
    pub image_styles: bool,
    /// The media the page has read, so nested items' media not read yet are
    /// read once.
    pub(crate) media: crate::content::media_load::PageMedia,
}

/// What the response is drawn for, beyond the item: the parts of a
/// fragment cache key the plan does not read itself.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Context {
    /// The tenant the page is served for.
    pub tenant: Uuid,
    /// The theme drawing it.
    pub theme: String,
    /// The theme's resolved settings, shared, not copied: read only when a
    /// fragment cache key is asked for ([`cache_key`]).
    #[serde(skip)]
    pub theme_settings: Option<Arc<crate::theme::settings::ThemeSettings>>,
    /// The stage the item is read from.
    pub stage: Option<Uuid>,
    /// The heading level of the place the lens is drawn (1 on an item page,
    /// under its `h1`).
    pub heading_level: u8,
    /// The request time, Unix seconds, for relative dates: the plan reads
    /// no clock. In a fragment cache key only when a field draws a relative
    /// date ([`cache_key`]), so every other key holds across requests.
    #[serde(skip)]
    pub now: i64,
    /// The width its images are read with: the enclosing spread's cell
    /// ([`super::cell_width`]), `None` outside any spread, which is the
    /// whole viewport. In a fragment cache key.
    pub image_sizes: Option<super::cell_width::CellSizes>,
    /// Whether the item's first image is the page's first: the first image
    /// of the first spread, drawn eager and fetched first. In a fragment
    /// cache key.
    pub eager_first_image: bool,
    /// Whether the lens is one link to its item ([`DisplayInput::card_link`]).
    /// In a fragment cache key.
    pub card_link: bool,
    /// Whether every value of a list of plain values or texts is drawn, and
    /// nothing, its label included, of a field that holds only spaces: a
    /// comment's fields are drawn so. Content draws nothing of such a list, and
    /// the label of such a text, as it always has. In a fragment cache key.
    pub every_value: bool,
}

impl Context {
    /// The `sizes` its images are read with.
    pub fn image_sizes(&self) -> &str {
        self.image_sizes
            .as_ref()
            .map_or("100vw", super::cell_width::CellSizes::text)
    }
}

/// Everything [`plan_display`] reads.
#[derive(Debug, Clone)]
pub struct DisplayInput<'a> {
    /// The item.
    pub item: &'a ItemData,
    /// The lens and its configuration for the item's type.
    pub lens: &'a ResolvedLens,
    /// The fields the viewer may see.
    pub visibility: &'a FieldVisibility,
    /// The language the page is drawn in.
    pub locale: &'a str,
    /// The data loaded for the plan.
    pub support: &'a Support,
    /// What the response is drawn for.
    pub context: &'a Context,
    /// The items above this one, when it is a referenced item.
    pub path: TraversalPath,
}

impl DisplayInput<'_> {
    /// Whether this lens is drawn as one link: the title's, stretched over
    /// it. Only the row's own lens, not one nested in it, and only a lens
    /// that draws the item's title: without one nothing could carry the
    /// link, so its other links stay.
    pub fn card_link(&self) -> bool {
        self.card_link_look().is_some()
    }

    /// The look of the title that carries the card's link: `title`, or
    /// `text_linked` in a lens that draws its title no other way (`compact`).
    fn card_link_look(&self) -> Option<&'static str> {
        if !self.context.card_link || self.path.depth() > 0 {
            return None;
        }
        let drawn_as = |look: &str| {
            self.lens
                .config
                .fields
                .iter()
                .any(|f| f.field == "title" && f.look.as_deref().unwrap_or("title") == look)
        };
        ["title", "text_linked"]
            .into_iter()
            .find(|look| drawn_as(look))
    }
}

/// Plan one item's display: its fields in the lens's order, each with its
/// look, label and prepared values, grouped and placed in the layout's
/// regions. A field the viewer may not see is not in the tree; a field with
/// no value, or a value its look cannot draw, is in it with nothing to draw.
pub fn plan_display(input: &DisplayInput<'_>) -> DisplayTree {
    let mut lens = plan_lens(input);
    let eager_image = input.context.eager_first_image && mark_first_image_eager(&mut lens);
    let mut tags = BTreeSet::new();
    collect_tags(&lens, &mut tags);
    let mut behaviours = std::collections::BTreeSet::new();
    collect_behaviours(&lens, &mut behaviours);
    let mut stylesheets = std::collections::BTreeSet::new();
    collect_stylesheets(&lens, &mut stylesheets);
    DisplayTree {
        lens,
        cache_tags: tags.into_iter().collect(),
        behaviours,
        stylesheets,
        page_heading: input.support.page_heading,
        eager_image,
    }
}

/// The looks whose values are images the plan may mark eager.
const IMAGE_LOOKS: &[&str] = &["image", "image_background"];

/// The looks whose one value holds its images in `images`, the first drawn
/// first (a gallery's first thumbnail, a carousel's first slide).
const IMAGES_LOOKS: &[&str] = &["image_gallery", "image_carousel"];

/// Mark the first image `node` draws, in drawing order and through the lenses
/// nested in it, as the page's first (`docs/design/display.md`, section 5):
/// eager, fetched first. Only that one; a gallery's or carousel's later
/// images stay lazy. Whether it found one to mark.
fn mark_first_image_eager(node: &mut LensNode) -> bool {
    fn mark(image: &mut Value) -> bool {
        let Some(image) = image.as_object_mut() else {
            return false;
        };
        image.insert("eager".to_string(), Value::Bool(true));
        image.insert("high_priority".to_string(), Value::Bool(true));
        true
    }
    for field in node.fields_mut() {
        match &mut field.values {
            Prepared::Values { values } if IMAGE_LOOKS.contains(&field.look.as_str()) => {
                if values.first_mut().is_some_and(mark) {
                    return true;
                }
            }
            Prepared::Values { values } if IMAGES_LOOKS.contains(&field.look.as_str()) => {
                if values
                    .first_mut()
                    .and_then(|v| v.get_mut("images"))
                    .and_then(Value::as_array_mut)
                    .and_then(|images| images.first_mut())
                    .is_some_and(mark)
                {
                    return true;
                }
            }
            Prepared::Targets { targets } => {
                for target in targets.iter_mut() {
                    if let Target::Lens { node } = target
                        && mark_first_image_eager(node)
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// The stylesheets the looks and the layout of `node`, and of every lens
/// nested in it, declare: a plugin look's or layout's, linked only on a
/// page it draws on.
fn collect_stylesheets(node: &LensNode, out: &mut std::collections::BTreeSet<String>) {
    if let Some(layout) = node.layout.plugin_layout() {
        for url in layout.stylesheet_urls() {
            if !out.contains(url) {
                out.insert(url.clone());
            }
        }
    }
    for field in node.fields() {
        if let Some(look) = looks::find(&field.look)
            && !look.stylesheets().is_empty()
            && !matches!(field.values, Prepared::Empty)
        {
            for url in look.stylesheet_urls() {
                if !out.contains(url) {
                    out.insert(url.clone());
                }
            }
        }
        if let Prepared::Targets { targets } = &field.values {
            for target in targets {
                if let super::tree::Target::Lens { node } = target {
                    collect_stylesheets(node, out);
                }
            }
        }
    }
}

/// The behaviours the looks and groups of `node`, and of every lens nested
/// in it, need.
fn collect_behaviours(
    node: &LensNode,
    out: &mut std::collections::BTreeSet<super::behaviour::Behaviour>,
) {
    use super::behaviour::Behaviour;
    for region in &node.regions {
        for part in &region.items {
            if let Part::Group { group } = part {
                match group.kind {
                    super::lens::GroupKind::Tabs => {
                        out.insert(Behaviour::Tabs);
                    }
                    super::lens::GroupKind::Accordion => {
                        out.insert(Behaviour::Accordion);
                    }
                    _ => {}
                }
            }
        }
    }
    for field in node.fields() {
        let has_values = match &field.values {
            Prepared::Values { values } => !values.is_empty(),
            Prepared::Empty => false,
            _ => true,
        };
        if !has_values {
            continue;
        }
        if let Some(behaviour) = looks::find(&field.look).and_then(looks::Look::behaviour) {
            out.insert(behaviour);
        }
        if let Prepared::Values { values } = &field.values {
            if values
                .iter()
                .any(|v| v.get("full").is_some_and(|f| !f.is_null()))
            {
                out.insert(Behaviour::ShowMore);
            }
            // A carousel or gallery holds its images in one value.
            let lightbox = |v: &Value| v.get("lightbox").and_then(Value::as_bool) == Some(true);
            if values.iter().any(|v| {
                lightbox(v)
                    || v.get("images")
                        .and_then(Value::as_array)
                        .is_some_and(|images| images.iter().any(lightbox))
            }) {
                out.insert(Behaviour::Lightbox);
            }
        }
        if let Prepared::Targets { targets } = &field.values {
            for target in targets {
                if let Target::Lens { node } = target {
                    collect_behaviours(node, out);
                }
            }
        }
    }
}

/// The lens tag of `node` and of every lens nested in it.
fn collect_tags(node: &LensNode, tags: &mut BTreeSet<String>) {
    tags.insert(lens_tag(&node.item_type, &node.lens));
    for field in node.fields() {
        // The image sets its pictures are drawn with: saving one purges only
        // the pages that drew with it.
        if let Prepared::Values { values } = &field.values {
            for value in values {
                let sets = std::iter::once(value).chain(
                    value
                        .get("images")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten(),
                );
                for image in sets {
                    if let Some(set) = image
                        .get("set")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        tags.insert(format!("image_set:{set}"));
                    }
                }
            }
        }
        if let Prepared::Targets { targets } = &field.values {
            for target in targets {
                if let Target::Lens { node } = target {
                    collect_tags(node, tags);
                }
            }
        }
    }
}

/// The edge cache tag of the request's site's lens: each site draws through its
/// own, so a change of one purges no other site's page.
pub fn lens_tag(item_type: &str, lens: &str) -> String {
    lens_tag_of(crate::tenant_scope::write_tenant(), item_type, lens)
}

/// [`lens_tag`] of the site `site`.
pub(crate) fn lens_tag_of(site: uuid::Uuid, item_type: &str, lens: &str) -> String {
    match site {
        crate::models::tenant::DEFAULT_TENANT_ID => format!("lens:{item_type}.{lens}"),
        site => format!("lens:{site}/{item_type}.{lens}"),
    }
}

/// Whether `key` is `<name>_format` for a field `<name>` the item type
/// declares as text, which makes it that field's text format rather than a
/// field.
pub fn is_text_format_key(definitions: &[FieldDefinition], key: &str) -> bool {
    key.strip_suffix("_format").is_some_and(|name| {
        definitions.iter().any(|f| {
            f.field_name == name
                && matches!(f.field_type, FieldType::Text { .. } | FieldType::TextLong)
        })
    })
}

/// A summary entry (`text_summary_or_trimmed` naming a `summary_field`)
/// whose own field the item does not hold or the viewer may not see, moved
/// onto that summary field, so the summary still shows.
fn summary_fallback(input: &DisplayInput<'_>, entry: &LensField) -> Option<LensField> {
    if entry.look.as_deref() != Some("text_summary_or_trimmed") {
        return None;
    }
    let summary = entry
        .settings
        .get("summary_field")
        .and_then(Value::as_str)?;
    let own_shown = input.visibility.allows(&entry.field)
        && input
            .item
            .fields
            .get(&entry.field)
            .is_some_and(|v| !v.is_null());
    if own_shown {
        return None;
    }
    let mut moved = entry.clone();
    moved.field = summary.to_string();
    moved.settings.remove("summary_field");
    Some(moved)
}

/// The lens node for `input.item`.
fn plan_lens(input: &DisplayInput<'_>) -> LensNode {
    let item = input.item;
    let config = &input.lens.config;
    let definitions = &item.definitions;

    // The entries drawn, in order: the configuration's, and for the generated
    // default of `full` the stored values no field declares, in key order,
    // after them. A teaser lens draws only what it names.
    let mut entries: Vec<LensField> = config.fields.clone();
    if input.lens.generated
        && input.lens.lens == super::lens::FULL
        && let Some(fields) = item.fields.as_object()
    {
        for name in fields.keys() {
            if !definitions.iter().any(|d| &d.field_name == name) {
                entries.push(LensField::new(
                    name,
                    None,
                    Map::new(),
                    LabelPosition::Inline,
                ));
            }
        }
    }

    let mut regions: Vec<RegionNode> = config
        .layout
        .regions()
        .iter()
        .map(|name| RegionNode {
            name: (*name).to_string(),
            items: Vec::new(),
        })
        .collect();
    let mut group_at: HashMap<String, (usize, usize)> = HashMap::new();
    // Each region that is a column of the layout reads its images at the
    // column's width, and so does every lens nested in it.
    let narrowed: Vec<Option<Context>> = regions
        .iter()
        .map(|region| {
            config.layout.column(&region.name).map(|(from, part)| {
                let cell = input.context.image_sizes.clone().unwrap_or_default();
                Context {
                    image_sizes: Some(cell.column(from, part)),
                    ..input.context.clone()
                }
            })
        })
        .collect();
    let columns: Vec<Option<DisplayInput<'_>>> = narrowed
        .iter()
        .map(|context| {
            context.as_ref().map(|context| DisplayInput {
                context,
                ..input.clone()
            })
        })
        .collect();

    for entry in &entries {
        let fallback;
        let entry = match summary_fallback(input, entry) {
            Some(f) => {
                fallback = f;
                &fallback
            }
            None => entry,
        };
        let pseudo = super::lens::pseudo_type(&entry.field, definitions);
        // A field the viewer may not see is not in the tree; a pseudo field
        // is the item's own (its title, dates, author), not a field.
        if is_text_format_key(definitions, &entry.field)
            || (pseudo.is_none() && !input.visibility.allows(&entry.field))
        {
            continue;
        }
        let pseudo_value;
        let value = match pseudo {
            Some(_) => match prepare::pseudo_value(item, &entry.field) {
                Some(v) => {
                    pseudo_value = v;
                    &pseudo_value
                }
                None => continue,
            },
            None => match item.fields.get(&entry.field) {
                Some(v) => v,
                None => continue,
            },
        };
        let definition = definitions.iter().find(|d| d.field_name == entry.field);
        let group = entry
            .group
            .as_ref()
            .and_then(|name| config.groups.iter().find(|g| &g.name == name));
        let region_name = group
            .and_then(|g| g.region.as_deref())
            .or(entry.region.as_deref())
            .unwrap_or(config.layout.default_region());
        let region = regions
            .iter()
            .position(|r| r.name == region_name)
            .unwrap_or(0);
        let in_region = columns[region].as_ref().unwrap_or(input);
        let Some(node) = plan_field(in_region, entry, definition, pseudo, value) else {
            continue;
        };
        match group {
            None => regions[region].items.push(Part::Field { field: node }),
            Some(group) => {
                if let Some(&(r, i)) = group_at.get(&group.name) {
                    if let Part::Group { group } = &mut regions[r].items[i] {
                        group.fields.push(node);
                    }
                } else {
                    let label = group
                        .translations
                        .get(input.locale)
                        .cloned()
                        .unwrap_or_else(|| group.label.clone());
                    regions[region].items.push(Part::Group {
                        group: GroupNode {
                            name: group.name.clone(),
                            kind: group.kind,
                            label,
                            heading_level: resolve_heading_level(
                                u64::from(group.heading_level),
                                input.context.heading_level.max(1)
                                    + u8::try_from(input.path.depth()).unwrap_or(5),
                            ),
                            open: group.open,
                            fields: vec![node],
                            html: String::new(),
                        },
                    });
                    group_at.insert(
                        group.name.clone(),
                        (region, regions[region].items.len() - 1),
                    );
                }
            }
        }
    }

    LensNode {
        lens: input.lens.lens.clone(),
        item_id: item.id,
        item_type: item.item_type.clone(),
        title: item.title.clone(),
        url: prepare::item_url(item),
        layout: config.layout.clone(),
        regions,
        layout_html: None,
    }
}

/// One field's node, `None` when no look draws its value.
fn plan_field(
    input: &DisplayInput<'_>,
    entry: &LensField,
    definition: Option<&FieldDefinition>,
    pseudo: Option<&str>,
    value: &Value,
) -> Option<FieldNode> {
    let field_type = definition.map(|d| &d.field_type);
    let type_name = field_type.map(super::lens::field_type_name).or(pseudo);
    let lens = input.lens.lens.as_str();
    let every_value = input.context.every_value && pseudo.is_none();
    // Nothing is in it, and the lens keeps its label.
    let kept_empty = every_value && looks::is_blank(value);
    if kept_empty && entry.hide_empty {
        return None;
    }
    let look_name = match &entry.look {
        Some(look) => look.clone(),
        None => match (field_type, pseudo) {
            (_, Some(pseudo)) => super::lens::pseudo_default_look(pseudo)?.to_string(),
            (Some(field_type), None) if kept_empty => {
                looks::default_look(lens, field_type).to_string()
            }
            _ if every_value && lens == super::lens::FULL => {
                looks::look_for_every_value(field_type, value)?.to_string()
            }
            // `full` draws what the item page drew, by value shape.
            _ if lens == super::lens::FULL => looks::look_for_value(field_type, value)?.to_string(),
            (Some(field_type), None) => looks::default_look(lens, field_type).to_string(),
            (None, None) => looks::look_for_value(None, value)?.to_string(),
        },
    };
    let look = looks::find(&look_name)?;
    if let Some(type_name) = type_name
        && entry.look.is_some()
        && !look.accepts_name(type_name)
    {
        return None;
    }
    let mut ctx = ValidationContext::default();
    // The lens names are read from the registry only for a look with a
    // lens setting (`reference_lens`), not for every field drawn.
    let lenses;
    if look
        .schema()
        .settings()
        .iter()
        .any(|s| matches!(s.kind, crate::settings_schema::FieldKind::Lens))
    {
        lenses = super::lens::lens_names();
        ctx.lenses = Some(&lenses);
    }
    let owner = format!(
        "lens.{}.{} field {}",
        input.item.item_type, input.lens.lens, entry.field
    );
    let mut settings = look
        .schema()
        .read(&Value::Object(entry.settings.clone()), &ctx, &owner);
    // A heading level is relative to where the lens is drawn: one below the
    // place's heading, nested lenses one further down, never past h6.
    if let Some(level) = settings.get("heading_level").and_then(Value::as_u64)
        && look
            .schema()
            .setting("heading_level")
            .is_some_and(|s| matches!(s.kind, crate::settings_schema::FieldKind::HeadingLevel))
    {
        let context =
            input.context.heading_level.max(1) + u8::try_from(input.path.depth()).unwrap_or(5);
        settings.insert(
            "heading_level".into(),
            Value::from(resolve_heading_level(level, context)),
        );
    }
    // Display strings in the page's language: a look's text settings.
    let translated = entry.translations.get(input.locale);
    if let Some(strings) = translated {
        for (key, text) in strings {
            if key != "label" && settings.get(key).is_some_and(Value::is_string) {
                settings.insert(key.clone(), Value::String(text.clone()));
            }
        }
    }
    let label = translated
        .and_then(|t| t.get("label").cloned())
        .or_else(|| entry.label_text.clone())
        .unwrap_or_else(|| match pseudo {
            Some(_) => prepare::pseudo_label(&entry.field),
            None => {
                crate::content::revision_compare::field_label(&input.item.definitions, &entry.field)
            }
        });
    // The field's `values` setting: which of several values are shown.
    let cut;
    let value = if entry.values.first.is_some() || entry.values.offset > 0 {
        match value {
            Value::Array(list) => {
                cut = Value::Array(entry.values.cut(list));
                &cut
            }
            single if entry.values.offset == 0 => single,
            _ => &Value::Null,
        }
    } else {
        value
    };
    let mut values =
        match prepare::prepare(input, &look_name, &settings, definition, &values_of(value)) {
            Some(prepared) => prepared,
            None => prepare(
                input,
                &look_name,
                &settings,
                &entry.field,
                definition,
                value,
            ),
        };
    // The `title` look knows it is the card's link; a title drawn as linked
    // text is told here, where the field's name is known.
    if entry.field == "title"
        && look_name == "text_linked"
        && input.card_link_look() == Some("text_linked")
        && let Prepared::Values { values } = &mut values
    {
        for value in values {
            value["href"] = Value::from(prepare::item_url(input.item));
            value["card_link"] = Value::Bool(true);
        }
    }
    let mut node = FieldNode {
        field: entry.field.clone(),
        look: look_name,
        settings,
        label,
        label_position: entry.label,
        values,
        join: entry.values.join,
        separator: entry.values.separator.clone(),
        hide_empty: entry.hide_empty,
        class: entry.class.clone(),
        html: String::new(),
    };
    if kept_empty {
        node.values = Prepared::Empty;
    } else if every_value && let Value::Array(list) = value {
        several_texts(input, &mut node, definition, list);
    }
    Some(node)
}

/// Give `node`, whose look draws one text, each text of `list`, joined as its lens
/// says: plain ones by a comma where it names no separator, long ones each in a
/// block of its own. Any other look draws a list itself.
fn several_texts(
    input: &DisplayInput<'_>,
    node: &mut FieldNode,
    definition: Option<&FieldDefinition>,
    list: &[Value],
) {
    if !matches!(node.look.as_str(), "text_plain" | "text_formatted") {
        return;
    }
    let texts: Vec<String> = list
        .iter()
        .filter(|one| !looks::is_blank(one))
        .filter_map(|one| {
            let (look, settings) = (&node.look, &node.settings);
            match prepare(input, look, settings, &node.field, definition, one) {
                Prepared::Plain { text } => Some(text),
                Prepared::Formatted { html } => Some(html),
                _ => None,
            }
        })
        .collect();
    if texts.is_empty() {
        return;
    }
    node.values = if node.look == "text_plain" {
        Prepared::Plain {
            text: looks::join(node, &texts, ", "),
        }
    } else {
        Prepared::Formatted {
            html: looks::join_blocks(node, &texts),
        }
    };
}

/// The text of a plain value: a string as it is, anything else as JSON.
fn plain_text(value: &Value) -> String {
    match value.as_str() {
        Some(s) => s.to_string(),
        None => value.to_string(),
    }
}

/// A stored formatted text's source and format: `{ "value", "format" }`,
/// `plain_text` when it names none, or a bare string, which is plain text.
pub(super) fn stored_text(value: &Value) -> Option<(&str, &str)> {
    match value.get("value").and_then(Value::as_str) {
        Some(text) => Some((
            text,
            value
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("plain_text"),
        )),
        None => value.as_str().map(|text| (text, "plain_text")),
    }
}

/// The values `look` draws, from the stored `value` and the loaded data.
fn prepare(
    input: &DisplayInput<'_>,
    look: &str,
    settings: &Map<String, Value>,
    field: &str,
    definition: Option<&FieldDefinition>,
    value: &Value,
) -> Prepared {
    use crate::content::field_value::form_values;
    let support = input.support;
    match look {
        "text_formatted" => {
            let Some((text, format)) = stored_text(value) else {
                return Prepared::Empty;
            };
            Prepared::Formatted {
                html: super::format::scroll_tables(FilterPipeline::for_format(format).process(text)),
            }
        }
        "text_plain" => {
            let inner = value.get("value").unwrap_or(value);
            if inner.is_object() || inner.is_array() || inner.is_null() {
                return Prepared::Empty;
            }
            Prepared::Plain {
                text: FilterPipeline::for_format("plain_text").process(&plain_text(inner)),
            }
        }
        "link" => Prepared::Links {
            links: form_values(Some(value))
                .into_iter()
                .filter_map(|v| {
                    let uri = v.get("uri").and_then(Value::as_str)?;
                    let title = v.get("title").and_then(Value::as_str).unwrap_or(uri);
                    let href = crate::content::field_value::is_valid_link_uri(uri).then(|| {
                        support
                            .link_aliases
                            .get(uri)
                            .cloned()
                            .unwrap_or_else(|| uri.to_string())
                    });
                    Some(LinkValue {
                        href,
                        title: title.to_string(),
                        new_tab: v.get("new_tab").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect(),
        },
        "list_label" => {
            let text = form_values(Some(value))
                .into_iter()
                .filter_map(Value::as_str)
                .map(|key| {
                    definition
                        .and_then(|d| crate::content::field_value::list_label_for(d, key))
                        .unwrap_or(key)
                })
                .collect::<Vec<_>>()
                .join(", ");
            Prepared::ListLabels {
                text: if text.is_empty() {
                    text
                } else {
                    FilterPipeline::for_format("plain_text").process(&text)
                },
            }
        }
        "plugin_kind" => {
            let registered = match definition.map(|d| &d.field_type) {
                Some(FieldType::Plugin { kind }) => support.field_kinds.get(kind),
                _ => None,
            };
            let html: Vec<String> = form_values(Some(value))
                .into_iter()
                .enumerate()
                .map(|(delta, v)| match support.plugin_html.get(&(field.to_string(), delta)) {
                    Some(html) => html.clone(),
                    None => match registered {
                        Some(r) => crate::content::field_kinds::default_html(&r.kind, v),
                        None => crate::content::field_kinds::stored_html(v),
                    },
                })
                .collect();
            Prepared::Formatted {
                html: html.join(" "),
            }
        }
        "contact_link" if matches!(definition.map(|d| &d.field_type), Some(FieldType::Email)) => {
            Prepared::Emails {
                addresses: form_values(Some(value))
                    .into_iter()
                    .filter_map(|v| v.get("value").unwrap_or(v).as_str())
                    .filter(|a| crate::routes::helpers::is_valid_email(a))
                    .map(str::to_string)
                    .collect(),
            }
        }
        "contact_link" => Prepared::Telephones {
            numbers: form_values(Some(value))
                .into_iter()
                .filter_map(|v| {
                    let entered = v.get("value").and_then(Value::as_str)?;
                    let dial = v
                        .get("e164")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            let plus = if entered.trim_start().starts_with('+') {
                                "+"
                            } else {
                                ""
                            };
                            let digits: String =
                                entered.chars().filter(char::is_ascii_digit).collect();
                            format!("{plus}{digits}")
                        });
                    Some(TelephoneValue {
                        entered: entered.to_string(),
                        dial,
                    })
                })
                .collect(),
        },
        "file_link" => Prepared::Files {
            files: crate::content::file_refs::file_field_values(Some(value))
                .into_iter()
                .filter_map(|id| {
                    let file = support.files.get(&id);
                    if file.is_none() {
                        tracing::debug!(field = %field, file_id = %id, "file left out: no record, or not servable to this viewer");
                    }
                    file.cloned()
                })
                .collect(),
            fallback_alt: input.item.title.clone(),
        },
        "media_figure" => {
            let text = |key: &str| {
                prepare::sibling(input, settings, key)
                    .and_then(prepare::stored_text)
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
            };
            let alt = text("alt_field");
            Prepared::MediaFigure {
                files: crate::content::file_refs::file_field_values(Some(value))
                    .into_iter()
                    .filter_map(|id| support.files.get(&id).cloned())
                    .map(|mut file| {
                        if let (Some(alt), Some(obj)) = (&alt, file.as_object_mut()) {
                            obj.insert("alt".into(), Value::String(alt.clone()));
                        }
                        file
                    })
                    .collect(),
                caption: prepare::sibling(input, settings, "caption_field")
                    .and_then(prepare::caption),
                credit: text("credit_field"),
            }
        }
        "record_reference_template" => {
            let configured = settings
                .get("image_style")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            // The field's own `settings.image_style`, read for one release
            // after it moved to the look (display.md, "Migrating field
            // settings").
            let legacy = definition
                .and_then(|d| d.settings.get("image_style"))
                .and_then(Value::as_str);
            Prepared::References {
                refs: if input.path.depth() == 0 {
                    support.references.get(field).cloned().unwrap_or_default()
                } else {
                    // Below the page only the nested items are loaded, as
                    // labels are what a template could otherwise draw.
                    Vec::new()
                },
                image_style: configured.or(legacy).unwrap_or("").to_string(),
            }
        }
        "reference_label" | "reference_lens" => {
            let link = settings.get("link").and_then(Value::as_bool).unwrap_or(true);
            let lens = settings
                .get("lens")
                .and_then(Value::as_str)
                .unwrap_or(super::lens::FULL);
            Prepared::Targets {
                targets: crate::content::file_refs::uuid_values(Some(value))
                    .into_iter()
                    // Only a target the viewer may view was loaded: one that
                    // was not contributes nothing, not even its label.
                    .filter_map(|id| support.items.get(&id))
                    .map(|target| plan_target(input, look == "reference_lens", lens, target))
                    .map(|target| match target {
                        Target::Label { id, title, .. } if !link => Target::Label {
                            id,
                            title,
                            url: String::new(),
                        },
                        other => other,
                    })
                    .collect(),
            }
        }
        "blocks" => match value.as_array() {
            Some(blocks) => Prepared::Blocks {
                blocks: blocks.clone(),
            },
            None => Prepared::Empty,
        },
        "page_builder" => match support.page_builder.get(field) {
            Some(html) if input.path.depth() == 0 => Prepared::PageBuilder { html: html.clone() },
            _ => Prepared::Empty,
        },
        "compound" => match value.get("sections").and_then(Value::as_array) {
            Some(sections) => Prepared::Sections {
                sections: prepare_sections(sections),
            },
            None => Prepared::Empty,
        },
        _ => Prepared::Empty,
    }
}

/// One referenced item: through `lens` when `through_lens` and the budget
/// allows another step, else its linked label.
fn plan_target(
    input: &DisplayInput<'_>,
    through_lens: bool,
    lens: &str,
    target: &ItemData,
) -> Target {
    let label = || Target::Label {
        id: target.id.unwrap_or_default(),
        title: target.title.clone(),
        url: prepare::item_url(target),
    };
    let Some(id) = target.id else {
        return label();
    };
    let step = Step::Item(id);
    if !through_lens || !input.path.may_enter(&step) {
        return label();
    }
    let generated;
    let resolved = match input
        .support
        .lenses
        .get(&(target.item_type.clone(), lens.to_string()))
    {
        Some(resolved) => resolved,
        None => {
            generated = ResolvedLens::generated(lens, &target.definitions);
            &generated
        }
    };
    let visibility = FieldVisibility::of_filtered(&target.fields);
    // By the rules of its own kind, whatever kind it is drawn in.
    let own;
    let context = if input.context.every_value == target.meta.comment {
        input.context
    } else {
        own = Context {
            every_value: target.meta.comment,
            ..input.context.clone()
        };
        &own
    };
    let nested = DisplayInput {
        item: target,
        lens: resolved,
        visibility: &visibility,
        locale: input.locale,
        support: input.support,
        context,
        path: input.path.enter(step),
    };
    Target::Lens {
        node: Box::new(plan_lens(&nested)),
    }
}

/// Compound sections in the order their editor shows them, each drawn as text and its
/// data escaped for a section template.
fn prepare_sections(sections: &[Value]) -> Vec<Section> {
    crate::content::compound::in_order(sections)
        .into_iter()
        .map(|section| {
            let section_type = section
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            // Only alphanumerics, hyphens and underscores: the type names a
            // template.
            let safe_type: String = section_type
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            let mut body = String::new();
            if let Some(data) = section.get("data").and_then(Value::as_object) {
                for val in data.values() {
                    if let (Some(text), Some(fmt)) = (
                        val.get("value").and_then(Value::as_str),
                        val.get("format").and_then(Value::as_str),
                    ) {
                        body.push_str(&FilterPipeline::for_format(fmt).process(text));
                    } else if let Some(text) = val.as_str() {
                        body.push_str(&FilterPipeline::for_format("plain_text").process(text));
                    } else if !val.is_object() && !val.is_array() && !val.is_null() {
                        // Numbers and booleans as escaped text, not dropped.
                        body.push_str(
                            &FilterPipeline::for_format("plain_text").process(&val.to_string()),
                        );
                    }
                }
            }
            let escape = looks::escape;
            let data = match section.get("data").and_then(Value::as_object) {
                Some(data) => {
                    let mut clean = Map::new();
                    for (k, v) in data {
                        if let Some(s) = v.as_str() {
                            clean.insert(k.clone(), Value::String(escape(s)));
                        } else if let Some(obj) = v.as_object() {
                            let mut inner = Map::new();
                            for (ik, iv) in obj {
                                if let Some(s) = iv.as_str() {
                                    inner.insert(ik.clone(), Value::String(escape(s)));
                                } else {
                                    inner.insert(ik.clone(), iv.clone());
                                }
                            }
                            clean.insert(k.clone(), Value::Object(inner));
                        } else {
                            clean.insert(k.clone(), v.clone());
                        }
                    }
                    Value::Object(clean)
                }
                None => Value::Object(Map::new()),
            };
            Section {
                section_type: safe_type,
                body,
                data,
            }
        })
        .collect()
}

/// A key over every input the plan reads, for a fragment cache: the item
/// and its fields, the lens configuration and its version, the visibility,
/// the locale, the loaded data the item's fields name, the path, the
/// context (tenant, theme, theme settings, stage, heading level) and the
/// text formats the plan filters text through. Two inputs that agree on all
/// of it plan the same tree. Computed only when asked for: the plan itself
/// never builds it.
pub fn cache_key(input: &DisplayInput<'_>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(cache_key_material(input).to_string().as_bytes());
    hex::encode(hasher.finalize())
}

/// What [`cache_key`] hashes.
pub(crate) fn cache_key_material(input: &DisplayInput<'_>) -> Value {
    fn sorted<K: Ord + Serialize + Clone, V: Serialize + Clone>(
        map: impl Iterator<Item = (K, V)>,
    ) -> BTreeMap<K, V> {
        map.collect()
    }
    let support = input.support;
    serde_json::json!({
        "item": input.item,
        "lens": {
            "name": input.lens.lens,
            "version": input.lens.version,
            "generated": input.lens.generated,
            "config": input.lens.config,
        },
        "visibility": input.visibility,
        "locale": input.locale,
        "path": input.path,
        "context": input.context,
        "now": input
            .lens
            .config
            .fields
            .iter()
            .any(|f| f.look.as_deref() == Some("date_relative"))
            .then_some(input.context.now),
        "theme_settings": input.context.theme_settings.as_deref(),
        "text_formats": &*crate::content::text_format::all(),
        "files": sorted(support.files.iter().map(|(k, v)| (*k, v.clone()))),
        "references": sorted(support.references.iter().map(|(k, v)| (k.clone(), v.clone()))),
        "items": sorted(support.items.iter().map(|(k, v)| (*k, v.clone()))),
        "lenses": sorted(support.lenses.iter().map(|((t, l), v)| (format!("{t}.{l}"), (v.version, v.config.clone())))),
        "link_aliases": sorted(support.link_aliases.iter().map(|(k, v)| (k.clone(), v.clone()))),
        "page_builder": sorted(support.page_builder.iter().map(|(k, v)| (k.clone(), v.clone()))),
        "terms": sorted(support.terms.iter().map(|(k, v)| (*k, v.clone()))),
        // The image sets its images may draw with, at their versions.
        "image_sets": support.image_styles.then(|| sorted(
            crate::services::image_style::image_sets()
                .into_iter()
                .map(|s| (s.name.clone(), s.cache_version())),
        )),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// As a form orders them: `compound`'s `sections_are_kept_in_the_order_of_their_weights`.
    #[test]
    fn sections_are_drawn_in_the_order_the_editor_shows_them() {
        for (weights, order) in [
            ([json!(5), json!(2), json!(9)], "BAC"),
            ([json!(1), json!(1), json!(0)], "CAB"),
            ([json!(3), Value::Null, json!(-1)], "CBA"),
            ([json!(2.5), json!("2"), json!(1e12)], "BAC"),
            ([json!("10"), json!("9"), json!(9.5)], "BCA"),
        ] {
            let all: Vec<Value> = ["A", "B", "C"]
                .into_iter()
                .zip(&weights)
                .map(|(name, weight)| json!({ "type": name, "weight": weight }))
                .collect();
            let drawn: String = prepare_sections(&all)
                .into_iter()
                .map(|section| section.section_type)
                .collect();
            assert_eq!(drawn, order, "{weights:?}");
        }
    }
}
