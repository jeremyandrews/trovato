//! The typed tree [`super::plan_display`] returns and a template draws.
//!
//! Every node is data: names, normalised settings and values already
//! filtered for the viewer. Raw HTML appears in exactly two places, both
//! produced by the kernel: a field's `html` (a look's output, or a text
//! field's output from its own text format) and a group's `html` (its
//! fields' HTML inside the group's wrapper). The template lint
//! ([`super::lint`]) lets a lens template print those, and nothing else,
//! unescaped.

use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::behaviour::Behaviour;
use super::lens::{GroupKind, Join, LabelPosition, Layout};

/// What [`super::plan_display`] returns: one item seen through one lens.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DisplayTree {
    /// The lens node.
    pub lens: LensNode,
    /// The edge cache tags of every lens configuration the tree was drawn
    /// with (`lens:<type>.<lens>`), nested lenses included, sorted: a
    /// change to any of them changes what this response shows.
    pub cache_tags: Vec<String>,
    /// The kernel behaviours its looks and groups need, nested lenses
    /// included: what the page attaches, each once.
    pub behaviours: std::collections::BTreeSet<Behaviour>,
    /// The stylesheets its plugin looks and layout declare, nested lenses
    /// included: what the page links, each once, only where used.
    pub stylesheets: std::collections::BTreeSet<String>,
    /// The item's page builder content holds the page's `<h1>` (a Hero at
    /// level 1): a lens leaves out its own title heading when it is set.
    pub page_heading: bool,
    /// The plan marked one of its images the page's first (eager, fetched
    /// first): a listing asked to mark the first image stops asking once a
    /// row has one, and asks the next row while none has.
    pub eager_image: bool,
}

/// One item seen through one lens.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LensNode {
    /// The lens name (`full`).
    pub lens: String,
    /// The item's id, when it has one (a form preview has none yet).
    pub item_id: Option<Uuid>,
    /// The item's type.
    pub item_type: String,
    /// The item's title, as a referenced item's linked label shows it.
    pub title: String,
    /// The item's address: its alias when the page resolved one, else
    /// `/item/<id>`; empty for an unsaved item.
    pub url: String,
    /// The lens layout.
    pub layout: Layout,
    /// The layout's regions in drawing order; `stack` has one, `body`.
    pub regions: Vec<RegionNode>,
    /// A plugin layout's drawing of the regions, through its template and
    /// cleaned ([`super::draw`]); `lens/_regions.html` prints it in place
    /// of the kernel's region wrappers. `None` for a kernel layout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout_html: Option<String>,
}

impl LensNode {
    /// Every field node of the lens, in drawing order, those inside groups
    /// included.
    pub fn fields(&self) -> impl Iterator<Item = &FieldNode> {
        self.regions
            .iter()
            .flat_map(|r| r.items.iter())
            .flat_map(|part| match part {
                Part::Field { field } => std::slice::from_ref(field).iter(),
                Part::Group { group } => group.fields.iter(),
            })
    }

    /// Every field node, mutably.
    pub fn fields_mut(&mut self) -> impl Iterator<Item = &mut FieldNode> {
        self.regions
            .iter_mut()
            .flat_map(|r| r.items.iter_mut())
            .flat_map(|part| match part {
                Part::Field { field } => std::slice::from_mut(field).iter_mut(),
                Part::Group { group } => group.fields.iter_mut(),
            })
    }

    /// The drawn HTML of the whole lens body, region by region, as the
    /// stock `lens/full.html` prints it for a `stack` layout: every part's
    /// HTML, concatenated. What the revision preview, the latest version
    /// view and the form preview print as the item's fields.
    pub fn html(&self) -> String {
        self.regions
            .iter()
            .flat_map(|r| r.items.iter())
            .map(Part::html)
            .collect()
    }
}

/// One region of a lens layout.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RegionNode {
    /// The region's name (`media`, `header`, `body`, `aside`, `footer`).
    pub name: String,
    /// Its fields and groups, in order.
    pub items: Vec<Part>,
}

/// A field or a group, as a region holds them.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Part {
    /// A field on its own.
    Field {
        /// The field.
        field: FieldNode,
    },
    /// A group of fields.
    Group {
        /// The group.
        group: GroupNode,
    },
}

impl Part {
    /// The part's drawn HTML.
    pub fn html(&self) -> &str {
        match self {
            Part::Field { field } => &field.html,
            Part::Group { group } => &group.html,
        }
    }
}

/// A named group of fields.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupNode {
    /// The group's name in the lens configuration.
    pub name: String,
    /// How it is drawn.
    pub kind: GroupKind,
    /// Its label, in the page's language when the configuration has one.
    pub label: String,
    /// The heading level a `section` draws its label at, resolved against
    /// the place it is drawn and clamped at 6.
    pub heading_level: u8,
    /// Whether a `details` group starts open.
    pub open: bool,
    /// Its fields, in order.
    pub fields: Vec<FieldNode>,
    /// The group drawn: its fields' HTML inside its wrapper. Filled by
    /// [`super::draw`].
    pub html: String,
}

/// One field, as a look draws it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldNode {
    /// The field's machine name.
    pub field: String,
    /// The look that draws it.
    pub look: String,
    /// The look's settings, normalised by its schema: no key the schema
    /// does not declare.
    pub settings: Map<String, Value>,
    /// The field's label.
    pub label: String,
    /// Where the label goes.
    pub label_position: LabelPosition,
    /// The values the look draws, prepared from the item and the data
    /// loaded for it, already cut to what the viewer may see.
    pub values: Prepared,
    /// How several values are joined.
    pub join: Join,
    /// The separator a `separator` join puts between values; `None` is the
    /// look's own.
    pub separator: Option<String>,
    /// Whether it draws nothing at all when it has nothing to show.
    pub hide_empty: bool,
    /// A class from the look's declared classes.
    pub class: Option<String>,
    /// The field drawn. Filled by [`super::draw`].
    pub html: String,
}

/// A field's values as its look receives them, never the stored JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum Prepared {
    /// Text already through its own text format (`text_formatted`).
    Formatted {
        /// The filtered HTML.
        html: String,
    },
    /// A plain value already escaped as text (`text_plain`).
    Plain {
        /// The escaped text.
        text: String,
    },
    /// Link values (`link`).
    Links {
        /// Each value.
        links: Vec<LinkValue>,
    },
    /// The labels of a List field's keys (`list_label`).
    ListLabels {
        /// The escaped, joined labels.
        text: String,
    },
    /// Telephone values (`contact_link`).
    Telephones {
        /// Each value.
        numbers: Vec<TelephoneValue>,
    },
    /// The files a File field names that the viewer may be served
    /// (`file_link`), each `{id, url, filename, mime, size, alt}`.
    Files {
        /// The files.
        files: Vec<Value>,
        /// The alt text of an image whose file has none: the item's title.
        fallback_alt: String,
    },
    /// The files of a File field as one media figure (`media_figure`): each
    /// file's `alt` already the item's own alt text when it has one.
    MediaFigure {
        /// The files the viewer may be served.
        files: Vec<Value>,
        /// The caption, through its own text format.
        caption: Option<String>,
        /// The credit, plain text.
        credit: Option<String>,
    },
    /// The viewable targets of a `RecordReference` field, as the
    /// `record_reference_template` look's template reads them.
    References {
        /// Each target, `{id, title, type, url, files, image}`.
        refs: Vec<Value>,
        /// The image style the look's settings, else the field's legacy
        /// `settings.image_style`, name.
        image_style: String,
    },
    /// The viewable targets of a `RecordReference` field, each drawn
    /// through a lens or, past the traversal budget, as its linked label
    /// (`reference_lens`, `reference_label`).
    Targets {
        /// Each target.
        targets: Vec<Target>,
    },
    /// Content blocks (`blocks`).
    Blocks {
        /// The stored blocks.
        blocks: Vec<Value>,
    },
    /// A page builder field, drawn while the item's data was loaded, since
    /// it runs gathers (`page_builder`).
    PageBuilder {
        /// The rendered page builder HTML.
        html: String,
    },
    /// Compound sections in weight order (`compound`).
    Sections {
        /// Each section.
        sections: Vec<Section>,
    },
    /// Email addresses (`contact_link` on an Email field).
    Emails {
        /// Each address as stored.
        addresses: Vec<String>,
    },
    /// The values a template look draws, one object per value, each
    /// already formatted ([`super::prepare`]).
    Values {
        /// Each value.
        values: Vec<Value>,
    },
    /// Nothing the look can draw.
    Empty,
}

impl FieldNode {
    /// What the field says as plain text, values joined with `, `, for a
    /// reader that is not a page (the static search index): the text its
    /// look draws, without the markup. Telephone numbers, files and other
    /// items say nothing here.
    pub fn plain_text(&self) -> String {
        let text = crate::content::page_meta::plain_text;
        let separator = self
            .settings
            .get("separator")
            .and_then(Value::as_str)
            .unwrap_or(" – ");
        let parts: Vec<String> = match &self.values {
            Prepared::Formatted { html } | Prepared::PageBuilder { html } => vec![text(html)],
            Prepared::Plain { text: t } | Prepared::ListLabels { text: t } => vec![text(t)],
            Prepared::Links { links } => links.iter().map(|l| text(&l.title)).collect(),
            Prepared::Emails { addresses } => addresses.clone(),
            Prepared::Values { values } => values
                .iter()
                .filter_map(|v| value_text(v, separator))
                .collect(),
            _ => Vec::new(),
        };
        parts
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One prepared value's text: its `text`, a range's start and end joined
/// by `separator`, or its markup's text.
fn value_text(value: &Value, separator: &str) -> Option<String> {
    if let Some(start) = value.get("start_text").and_then(Value::as_str) {
        return Some(match value.get("end_text").and_then(Value::as_str) {
            Some(end) => format!("{start}{separator}{end}"),
            None => start.to_string(),
        });
    }
    // A value's `text` is the text itself, not markup.
    if let Some(t) = value.get("text").and_then(Value::as_str) {
        return Some(t.to_string());
    }
    value
        .get("html")
        .and_then(Value::as_str)
        .map(crate::content::page_meta::plain_text)
}

/// One stored Link value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkValue {
    /// The address to link to, an item link at its alias; `None` when the
    /// stored address is not a link the kernel allows, which draws as text.
    pub href: Option<String>,
    /// The text.
    pub title: String,
    /// Whether it opens in a new tab.
    pub new_tab: bool,
}

/// One stored Telephone value.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TelephoneValue {
    /// The number as entered.
    pub entered: String,
    /// What a `tel:` link dials.
    pub dial: String,
}

/// One compound section.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Section {
    /// The section type, cut to the characters a template name allows.
    pub section_type: String,
    /// Its data fields drawn as text, each through its text format.
    pub body: String,
    /// Its data with every string escaped, for a section template.
    pub data: Value,
}

/// One referenced item as a reference look draws it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "as", rename_all = "snake_case")]
pub enum Target {
    /// Drawn through a lens.
    Lens {
        /// The referenced item, seen through the lens.
        node: Box<LensNode>,
    },
    /// Its title linked to its page: past the depth limit, or already on the
    /// path (a cycle).
    Label {
        /// The item.
        id: Uuid,
        /// Its title.
        title: String,
        /// Its address.
        url: String,
    },
}
