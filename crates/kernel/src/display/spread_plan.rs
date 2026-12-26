//! [`plan_spread`]: a gather's drawn rows, its spread, settings and wrapper
//! configuration in; the [`SpreadTree`] a spread template draws, out
//! (`docs/design/display.md`, sections 4 and 6).
//!
//! Pure, like [`super::plan_display`]: no database, no cache, no Tera, no
//! plugin, no clock. Each row arrives already planned and drawn through its
//! lens or its looks (`super::spread_render`); this step decides everything
//! the kernel wrapper does around them, so no spread implements it:
//!
//! - the spread's settings, read leniently against its schema (a stored
//!   value that stopped being valid is read as its default, logged once,
//!   never an error page), turned into a finite set of classes;
//! - grouping by up to three row keys, each with a transform (`none`,
//!   `first_letter`, `year`, `month`, `day`), an order and a limit, a heading
//!   per group at a level relative to where the spread is drawn;
//! - the title, the header and footer (already through the site's text
//!   format), the result summary, the empty text or a hidden spread;
//! - the pager: `none`, `full`, `mini`, `load_more`, `show_more`.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::behaviour::Behaviour;
use super::cell_width::{CellSizes, ContentRegion, Fraction};
use super::spread::Spread;
use crate::gather::types::{GroupOrder, GroupTransform, GroupingLevel, PagerKind, WrapperConfig};
use crate::settings_schema::{ValidationContext, resolve_heading_level, resolve_responsive};
use crate::theme::tokens::{Breakpoint, ThemeTokens};

/// One cell of a `fields` row: a value drawn through its look.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cell {
    /// The row key.
    pub field: String,
    /// Its label (the column heading).
    pub label: String,
    /// The value drawn by its look: escaped, or sanitised by the look.
    pub html: String,
}

/// A row's image as an interactive spread shows it: the gallery's
/// thumbnail, linked to the full image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RowImage {
    /// The full image's address, which the thumbnail links to.
    pub href: String,
    /// The address the thumbnail draws.
    pub src: String,
    /// Its text alternative; never empty, since the image is a link's only
    /// content.
    pub alt: String,
    /// The thumbnail through the `thumbnail` image set, read with the cell's
    /// `sizes`, while the image styles plugin serves derivatives; `None`
    /// draws `src`, the original.
    pub picture: Option<crate::services::image_set::Picture>,
    /// The page's first image: eager and fetched first.
    pub eager: bool,
}

/// One row, planned and drawn before the spread is planned.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct PlannedRow {
    /// The item's id, when the row is an item.
    pub id: Option<Uuid>,
    /// The lens it was drawn through; `None` for a `fields` row.
    pub lens: Option<String>,
    /// The row drawn: its lens template's output, or its cells.
    pub html: String,
    /// A `fields` row's cells, in column order.
    pub cells: Vec<Cell>,
    /// The raw value of each grouping level's key, in level order.
    pub group_values: Vec<Value>,
    /// The row's label as plain text, for a spread that names each row
    /// (an accordion heading, a tab, a gallery caption): the chosen field's
    /// value, else the item's title.
    pub label: Option<String>,
    /// The row's image, for a spread that shows one (the gallery).
    pub image: Option<RowImage>,
    /// Where the row is, for the `map` spread: `None` when it has no place
    /// or the viewer may not see it.
    pub place: Option<RowPlace>,
}

/// A row's place as the `map` spread shows it: the pin, and the values its
/// card's directions menu (`looks/_maps_menu.html`) reads.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RowPlace {
    /// The place's name.
    pub label: String,
    /// Degrees north, to six decimals.
    pub lat: String,
    /// Degrees east, to six decimals.
    pub lon: String,
    /// The menu's button reads "Directions".
    pub directions: bool,
    /// The place's name follows the button's words for screen readers.
    pub numbered: bool,
    /// The name of the builder's start for directions.
    pub origin_label: Option<String>,
    /// The menu's links, `[{kind, href}]`; none draws no menu.
    pub links: Vec<Value>,
    /// The drive to it from the map's start, when the row stores one.
    pub drive: Option<super::route::Drive>,
}

/// One column of a `fields` spread.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Column {
    /// The row key.
    pub field: String,
    /// Its heading.
    pub label: String,
    /// The address that sorts by it, when it is an exposed sort and the
    /// spread sorts by its headings.
    pub sort_url: Option<String>,
    /// `ascending` or `descending` when the rows are sorted by it.
    pub aria_sort: Option<String>,
    /// Hidden first on narrow screens.
    pub low_priority: bool,
}

/// What the pager reads.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct PagerInput {
    /// The pager; `None` is no pager.
    pub kind: Option<PagerKind>,
    /// The page shown, from 1.
    pub page: u32,
    /// How many pages there are.
    pub total_pages: u32,
    /// How many rows there are in all.
    pub total: u64,
    /// `total` is a lower bound: an access checked gather's scan stopped at
    /// its cap before it saw every candidate (B399).
    pub total_is_lower_bound: bool,
    /// Rows a page.
    pub per_page: u32,
    /// The page links (`pages`, `links`, `prev_url`, `next_url`, …), as
    /// `templates/gather/pager.html` reads them; `Null` with one page.
    pub links: Value,
    /// The gather's own page, for `show_more`.
    pub more_url: Option<String>,
    /// How many rows `show_more` shows first.
    pub show_more_count: u32,
    /// The page was read by cursor (a tag page, BG11 part 7): "previous" and
    /// "next" only, and no total, so no summary.
    pub by_cursor: bool,
}

/// Everything [`plan_spread`] reads.
#[derive(Debug, Clone)]
pub struct SpreadInput<'a> {
    /// The spread.
    pub spread: &'a Spread,
    /// Its stored settings.
    pub settings: &'a Value,
    /// The gather's own `cell_width`, when it stores one.
    pub cell_width: Option<&'a Value>,
    /// The theme's breakpoints and tokens.
    pub tokens: &'a ThemeTokens,
    /// The gather's id.
    pub gather: &'a str,
    /// What tells this drawing apart from the same gather drawn elsewhere
    /// on the page; none for the gather's own page.
    pub instance: Option<&'a str>,
    /// The rows, in order.
    pub rows: Vec<PlannedRow>,
    /// Whether the rows are `fields` rows.
    pub fields_rows: bool,
    /// A `fields` spread's columns.
    pub columns: Vec<Column>,
    /// Grouping by row keys, outermost first.
    pub grouping: &'a [GroupingLevel],
    /// Groups decided before the plan (the theme's `post_list` shapes:
    /// years, or up to four categories): `(label, row indices)`. Used
    /// instead of `grouping` when given.
    pub preset_groups: Option<Vec<(Option<String>, Vec<usize>)>>,
    /// The wrapper's configuration.
    pub wrapper: &'a WrapperConfig,
    /// The title, its tokens already replaced; `None` draws none.
    pub title: Option<String>,
    /// The header, through the site's text format.
    pub header_html: Option<String>,
    /// The footer, through the site's text format.
    pub footer_html: Option<String>,
    /// The text of an empty result, through the site's text format: the one
    /// for no content, or for no matches when `filtered`. `None` is the
    /// template's translated default for either.
    pub empty_html: Option<String>,
    /// Whether a visitor's filter is what the rows were cut by.
    pub filtered: bool,
    /// The pager.
    pub pager: PagerInput,
    /// The heading level of the place the spread is drawn (1 under a
    /// page's `h1`, 3 in a tile under an `h3` title).
    pub heading_level: u8,
    /// Classes the caller adds (the theme's `post_list` shape).
    pub extra_classes: Vec<String>,
    /// The gather's label: what an interactive spread is named for screen
    /// readers when neither its `label` setting nor a title names it.
    pub gather_label: &'a str,
}

/// A heading over a group, or the spread's title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Heading {
    /// The text.
    pub label: String,
    /// `h2` to `h6`.
    pub level: u8,
}

/// One drawn row in the tree.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpreadRow {
    /// The item's id, when the row is an item.
    pub id: Option<Uuid>,
    /// The lens it was drawn through.
    pub lens: Option<String>,
    /// The row drawn; raw HTML made by the plan's looks and lens templates.
    pub html: String,
    /// A `fields` row's cells.
    pub cells: Vec<Cell>,
    /// Beyond the rows `show_more` shows first.
    pub more: bool,
    /// Its label as plain text (an accordion heading, a tab, a caption).
    pub label: Option<String>,
    /// Its image (a gallery's thumbnail).
    pub image: Option<RowImage>,
    /// Its place (the `map` spread's pin).
    pub place: Option<RowPlace>,
    /// Its number, card and pin alike, when the `map` spread numbers them:
    /// from 1 in its group, or on from the pages before in one list.
    pub number: Option<u64>,
}

/// A run of rows under the headings that open before it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpreadSection {
    /// The group headings that open here, outermost first.
    pub headings: Vec<Heading>,
    /// The group the rows are in, as a JSON list of its headings' text from
    /// the outermost level (`null` for the rows no heading holds): what a
    /// later page's rows of the same group are matched by.
    pub group: String,
    /// The group's name, its headings' text joined; empty with no group.
    pub name: String,
    /// The rows.
    pub rows: Vec<SpreadRow>,
}

/// The result summary: "Showing 1 to 10 of 42".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Summary {
    /// The first row's position, from 1.
    pub from: u64,
    /// The last row's position.
    pub to: u64,
    /// How many rows there are.
    pub total: u64,
    /// `total` is only what an access checked gather's scan counted before
    /// its cap (B399): there may be more.
    pub total_is_lower_bound: bool,
}

/// The pager as the wrapper draws it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PagerNode {
    /// `none`, `full`, `mini`, `load_more` or `show_more`.
    pub kind: String,
    /// The page links, for `full` and `mini`.
    pub links: Value,
    /// The next page, for `load_more`.
    pub next_url: Option<String>,
    /// The gather's own page, for `show_more` when there are more pages.
    pub more_url: Option<String>,
    /// How many rows `show_more` shows first.
    pub show: u32,
}

/// What [`plan_spread`] returns: one gather's page, laid out.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpreadTree {
    /// The spread's name.
    pub spread: String,
    /// The gather's id.
    pub gather: String,
    /// The settings, normalised by the spread's schema.
    pub settings: Map<String, Value>,
    /// The classes of the spread's container.
    pub classes: Vec<String>,
    /// The id of the element holding the rows (what `load_more` appends to).
    pub rows_id: String,
    /// `lens` or `fields`.
    pub row_mode: String,
    /// A `fields` spread's columns.
    pub columns: Vec<Column>,
    /// The rows, in sections under their group headings.
    pub sections: Vec<SpreadSection>,
    /// How many rows the page holds.
    pub row_count: usize,
    /// The title.
    pub title: Option<Heading>,
    /// The header, through the site's text format.
    pub header_html: Option<String>,
    /// The footer, through the site's text format.
    pub footer_html: Option<String>,
    /// The result summary, when asked for and there are rows.
    pub summary: Option<Summary>,
    /// Whether the result is empty.
    pub empty: bool,
    /// The empty text for this case, through the site's text format; `None`
    /// is the template's translated default.
    pub empty_html: Option<String>,
    /// Whether a visitor's filter is what the rows were cut by, so an empty
    /// result is "no matches" and not "no content".
    pub filtered: bool,
    /// Whether the whole spread is hidden (empty, and set to hide).
    pub hidden: bool,
    /// The pager.
    pub pager: PagerNode,
    /// One cell's part of the content region from each viewport width up, in
    /// pixels, for image `sizes`.
    pub cell_widths: Vec<(u32, Fraction)>,
    /// The kernel behaviours the wrapper and the spread need.
    pub behaviours: BTreeSet<Behaviour>,
    /// What an interactive spread's template reads beyond its settings
    /// (`widget`): its name for screen readers, heading levels, the most
    /// slides in view, the width below which tabs are an accordion, whether
    /// the `map` spread draws maps. Empty for the other spreads.
    pub widget: Map<String, Value>,
    /// The edge cache tags of the display configuration drawn with.
    pub cache_tags: Vec<String>,
}

/// The most slides a carousel shows at once.
pub const MAX_PER_VIEW: u64 = 4;

/// The aspect ratio token as a class suffix: `16:9` is `16-9`.
fn ratio_class(ratio: &str) -> String {
    ratio.replace(':', "-")
}

/// The container classes `spread` draws with under `settings`: a finite set,
/// one per setting value and breakpoint, never an inline style.
pub fn classes(
    spread: &Spread,
    settings: &Map<String, Value>,
    tokens: &ThemeTokens,
) -> Vec<String> {
    let name = spread.name();
    let mut out = vec!["spread".to_string(), format!("spread--{name}")];
    let text = |key: &str| settings.get(key).and_then(Value::as_str).unwrap_or("");
    let flag = |key: &str| settings.get(key).and_then(Value::as_bool).unwrap_or(false);
    match name {
        super::spread::LIST => {
            out.push(format!("spread-list--{}", text("style")));
            if flag("separator") {
                out.push("spread-list--separated".to_string());
            }
        }
        super::spread::GRID => {
            let columns = settings.get("columns").cloned().unwrap_or(Value::Null);
            for (bp, n) in resolve_responsive(&columns, tokens) {
                let n = n.as_u64().unwrap_or(1).clamp(1, 6);
                match bp {
                    Breakpoint::Base => out.push(format!("spread-grid--cols-{n}")),
                    bp => out.push(format!("spread-grid--{}-cols-{n}", bp.as_str())),
                }
            }
            out.push(format!("spread-grid--gap-{}", text("gap")));
            let ratio = text("aspect_ratio");
            if !ratio.is_empty() && ratio != "auto" {
                out.push(format!("spread-grid--ratio-{}", ratio_class(ratio)));
            }
            if flag("equal_heights") {
                out.push("spread-grid--equal".to_string());
            }
            out.push(format!("spread-grid--align-{}", text("align")));
        }
        super::spread::CAROUSEL => {
            let per_view = settings.get("per_view").cloned().unwrap_or(Value::Null);
            let fade = text("effect") == "fade";
            for (bp, n) in resolve_responsive(&per_view, tokens) {
                // A fade shows one slide at a time.
                let n = if fade {
                    1
                } else {
                    n.as_u64().unwrap_or(1).clamp(1, MAX_PER_VIEW)
                };
                match bp {
                    Breakpoint::Base => out.push(format!("spread-carousel--per-view-{n}")),
                    bp => out.push(format!("spread-carousel--{}-per-view-{n}", bp.as_str())),
                }
            }
            if flag("peek") && !fade {
                out.push("spread-carousel--peek".to_string());
            }
            if fade {
                out.push("spread-carousel--fade".to_string());
            }
        }
        super::spread::GALLERY => {
            let columns = settings.get("columns").cloned().unwrap_or(Value::Null);
            for (bp, n) in resolve_responsive(&columns, tokens) {
                let n = n.as_u64().unwrap_or(1).clamp(1, 6);
                match bp {
                    Breakpoint::Base => out.push(format!("spread-gallery--cols-{n}")),
                    bp => out.push(format!("spread-gallery--{}-cols-{n}", bp.as_str())),
                }
            }
            out.push(format!("spread-gallery--gap-{}", text("gap")));
            let ratio = text("aspect_ratio");
            if !ratio.is_empty() && ratio != "auto" {
                out.push(format!("spread-gallery--ratio-{}", ratio_class(ratio)));
            }
        }
        super::spread::TABS => {
            out.push(format!("spread-tabs--{}", text("orientation")));
        }
        super::spread::MAP => {
            out.push("map-lists".to_string());
            out.push(format!("map-lists--{}", text("side")));
        }
        super::spread::TABLE => {
            let stack = text("stack_below");
            if !stack.is_empty() && stack != "none" {
                out.push(format!("spread-table--stack-{stack}"));
            }
            if flag("sticky_header") {
                out.push("spread-table--sticky".to_string());
            }
        }
        _ => out.extend(declared_classes(spread, settings)),
    }
    out.retain(|c| !c.ends_with("--"));
    out
}

/// The classes a spread with no rule of its own (a plugin's) draws with:
/// only classes it declares in `classes`, chosen by its settings. A
/// `select` option adds its `class`; a true `boolean` adds
/// `spread-<name>--<setting>`; a token setting (`spacing`, `color`,
/// `aspect_ratio`, or a `select` without classes) adds
/// `spread-<name>--<setting>-<value>`. A class the spread does not declare
/// is never drawn, so no setting value reaches a class list as written.
fn declared_classes(spread: &Spread, settings: &Map<String, Value>) -> Vec<String> {
    use crate::settings_schema::FieldKind;
    let name = spread.name();
    let declared = spread.classes();
    let mut out = Vec::new();
    for setting in spread.schema().settings() {
        let value = settings.get(&setting.name);
        let candidate = match (&setting.kind, value) {
            (FieldKind::Select { options }, Some(Value::String(chosen))) => options
                .iter()
                .find(|o| o.value == *chosen)
                .and_then(|o| o.class.clone())
                .or_else(|| Some(format!("spread-{name}--{}-{chosen}", setting.name))),
            (FieldKind::Boolean, Some(Value::Bool(true))) => {
                Some(format!("spread-{name}--{}", setting.name))
            }
            (
                FieldKind::Spacing | FieldKind::Color | FieldKind::AspectRatio,
                Some(Value::String(token)),
            ) => Some(format!(
                "spread-{name}--{}-{}",
                setting.name,
                ratio_class(token)
            )),
            _ => None,
        };
        if let Some(class) = candidate
            && declared.contains(&class)
            && !out.contains(&class)
        {
            out.push(class);
        }
    }
    out
}

/// A group key and its heading text for `value` under `transform`; `None`
/// for a row with no value, which is grouped under no heading.
pub fn group_key(value: &Value, transform: GroupTransform) -> Option<(String, String)> {
    let text = match value {
        Value::Null => return None,
        Value::String(s) if s.trim().is_empty() => return None,
        Value::String(s) => s.trim().to_string(),
        Value::Array(values) => return values.first().and_then(|v| group_key(v, transform)),
        Value::Object(obj) => {
            return obj
                .get("value")
                .or_else(|| obj.get("label"))
                .and_then(|v| group_key(v, transform));
        }
        other => other.to_string(),
    };
    let date = || -> Option<chrono::NaiveDate> {
        if let Some(seconds) = value.as_i64() {
            return chrono::DateTime::from_timestamp(seconds, 0).map(|d| d.date_naive());
        }
        if let Ok(d) = chrono::DateTime::parse_from_rfc3339(&text) {
            return Some(d.date_naive());
        }
        chrono::NaiveDate::parse_from_str(text.get(..10).unwrap_or(&text), "%Y-%m-%d").ok()
    };
    use chrono::Datelike;
    Some(match transform {
        GroupTransform::None => (text.clone(), text),
        GroupTransform::FirstLetter => {
            let first = text.chars().next()?;
            let letter = if first.is_alphabetic() {
                first.to_uppercase().collect::<String>()
            } else {
                "#".to_string()
            };
            (letter.clone(), letter)
        }
        GroupTransform::Year => {
            let d = date()?;
            let y = d.year().to_string();
            (y.clone(), y)
        }
        GroupTransform::Month => {
            let d = date()?;
            let key = format!("{:04}-{:02}", d.year(), d.month());
            (key.clone(), key)
        }
        GroupTransform::Day => {
            let d = date()?;
            let key = d.format("%Y-%m-%d").to_string();
            (key.clone(), key)
        }
    })
}

/// One level of grouping applied to `rows` (indices): `(heading, rows)` in
/// the level's order, limited to its `limit` groups, the rest after them
/// under no heading.
fn group_level(
    rows: &[usize],
    planned: &[PlannedRow],
    depth: usize,
    level: &GroupingLevel,
) -> Vec<(Option<String>, Vec<usize>)> {
    let mut groups: Vec<(Option<(String, String)>, Vec<usize>)> = Vec::new();
    for &i in rows {
        let key = planned[i]
            .group_values
            .get(depth)
            .and_then(|v| group_key(v, level.transform));
        match groups
            .iter_mut()
            .find(|(k, _)| k.as_ref().map(|k| &k.0) == key.as_ref().map(|k| &k.0))
        {
            Some((_, members)) => members.push(i),
            None => groups.push((key, vec![i])),
        }
    }
    if level.order == GroupOrder::Key {
        // Keyed groups by key; the rows with no key last.
        groups.sort_by(|a, b| match (&a.0, &b.0) {
            (Some(x), Some(y)) => x.0.cmp(&y.0),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
    }
    let limit = level.limit.map_or(usize::MAX, |l| l as usize);
    let mut out: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    let mut rest: Vec<usize> = Vec::new();
    let mut headed = 0;
    for (key, members) in groups {
        match key {
            Some((_, label)) if headed < limit => {
                headed += 1;
                out.push((Some(label), members));
            }
            _ => rest.extend(members),
        }
    }
    if !rest.is_empty() {
        rest.sort_unstable();
        out.push((None, rest));
    }
    out
}

/// One section before its rows are placed: the headings that open it, its
/// group's path (one entry per level) and its rows' indexes.
type Grouped = (Vec<Heading>, Vec<Option<String>>, Vec<usize>);

/// The sections of `rows` grouped by `levels` from `depth`, each heading at
/// the level its setting resolves to under `parent`.
#[allow(clippy::too_many_arguments)] // One recursion's state, passed down.
fn sections(
    rows: &[usize],
    planned: &[PlannedRow],
    levels: &[GroupingLevel],
    depth: usize,
    parent: u8,
    opened: Vec<Heading>,
    path: &[Option<String>],
    out: &mut Vec<Grouped>,
) {
    let Some(level) = levels.get(depth) else {
        out.push((opened, path.to_vec(), rows.to_vec()));
        return;
    };
    let heading_level = resolve_heading_level(u64::from(level.heading_level), parent);
    let mut first = true;
    for (label, members) in group_level(rows, planned, depth, level) {
        let mut headings = if first { opened.clone() } else { Vec::new() };
        first = false;
        let path = [path, std::slice::from_ref(&label)].concat();
        let child_parent = match &label {
            Some(label) => {
                headings.push(Heading {
                    label: label.clone(),
                    level: heading_level,
                });
                heading_level
            }
            None => parent,
        };
        sections(
            &members,
            planned,
            levels,
            depth + 1,
            child_parent,
            headings,
            &path,
            out,
        );
    }
}

/// The heading level rows are drawn under in a spread grouped by `levels`
/// at `context`: below the deepest group heading.
pub fn row_heading_level(levels: &[GroupingLevel], context: u8) -> u8 {
    levels.iter().fold(context, |parent, level| {
        resolve_heading_level(u64::from(level.heading_level), parent)
    })
}

/// The width of one cell of `spread` with the stored `settings`, drawn in
/// `region`: the gather's own `cell_width` when it stores one, else the
/// spread's, at each breakpoint (`docs/design/display.md`, section 5). What
/// the rows' images are read with, decided before they are drawn.
pub fn cell_sizes(
    spread: &Spread,
    settings: &Value,
    cell_width: Option<&Value>,
    tokens: &ThemeTokens,
    gather: &str,
    region: ContentRegion,
) -> CellSizes {
    let ctx = ValidationContext::new(tokens);
    let owner = format!("gather_display:{gather}");
    let settings = spread.schema().read(settings, &ctx, &owner);
    let width = super::spread::stored_cell_width(spread, cell_width, gather);
    CellSizes::new(
        region,
        width.resolve(&cell_settings(spread.name(), &settings), tokens),
    )
}

/// Plan one gather page's spread.
pub fn plan_spread(input: SpreadInput<'_>) -> SpreadTree {
    let spread = input.spread;
    let ctx = ValidationContext::new(input.tokens);
    let owner = format!("gather_display:{}", input.gather);
    let settings = spread.schema().read(input.settings, &ctx, &owner);
    let mut classes = classes(spread, &settings, input.tokens);
    classes.extend(input.extra_classes.iter().cloned());

    // Headings below the wrapper's title when it has one, else below the
    // place the spread is drawn in (`heading_level`).
    let titled = input.title.as_ref().is_some_and(|t| !t.trim().is_empty());
    let title_level = resolve_heading_level(2, input.heading_level);
    let base = if titled {
        title_level
    } else {
        input.heading_level
    };
    let total_rows = input.rows.len();
    let indices: Vec<usize> = (0..total_rows).collect();
    let mut grouped: Vec<Grouped> = Vec::new();
    match &input.preset_groups {
        Some(groups) => {
            let level = resolve_heading_level(2, base);
            for (label, rows) in groups {
                let headings = label
                    .iter()
                    .map(|l| Heading {
                        label: l.clone(),
                        level,
                    })
                    .collect();
                grouped.push((headings, vec![label.clone()], rows.clone()));
            }
        }
        None => sections(
            &indices,
            &input.rows,
            &input.grouping[..input
                .grouping
                .len()
                .min(crate::gather::types::MAX_GROUPING_LEVELS)],
            0,
            base,
            Vec::new(),
            &[],
            &mut grouped,
        ),
    }

    // A carousel or tabs is its rows as one widget: rows trimmed by
    // `show_more` or appended by `load_more` would sit outside it (a
    // carousel's loop, a tab list built once). They show every row of the
    // page, and `load_more` is the previous and next links instead.
    let whole = matches!(spread.name(), super::spread::CAROUSEL | super::spread::TABS);
    let pager_kind = match input.pager.kind.unwrap_or(PagerKind::None) {
        PagerKind::LoadMore if whole => PagerKind::Mini,
        kind => kind,
    };
    let show = if whole {
        u32::try_from(total_rows).unwrap_or(u32::MAX).max(1)
    } else {
        input.pager.show_more_count.max(1)
    };
    let mut behaviours = BTreeSet::new();
    let mut position = 0usize;
    let is_map = spread.name() == super::spread::MAP;
    let numbered = is_map && settings.get("numbered").and_then(Value::as_bool) == Some(true);
    // One list numbers on from the pages before it; a group starts from 1,
    // and `load-more.js` numbers what it joins to a group already there.
    let in_groups = input.preset_groups.is_some() || !input.grouping.is_empty();
    let first_number = if in_groups || input.pager.by_cursor {
        1
    } else {
        u64::from(input.pager.page.max(1) - 1) * u64::from(input.pager.per_page) + 1
    };
    let any_place = input.rows.iter().any(|r| r.place.is_some());
    let mut rows: Vec<Option<PlannedRow>> = input.rows.into_iter().map(Some).collect();
    let sections: Vec<SpreadSection> = grouped
        .into_iter()
        .map(|(headings, path, members)| SpreadSection {
            headings,
            group: Value::from(
                path.iter()
                    .map(|l| l.clone().map_or(Value::Null, Value::String))
                    .collect::<Vec<_>>(),
            )
            .to_string(),
            name: path.into_iter().flatten().collect::<Vec<_>>().join(", "),
            rows: members
                .into_iter()
                .filter_map(|i| rows.get_mut(i).and_then(Option::take))
                .zip(first_number..)
                .map(|(row, number)| {
                    let more = pager_kind == PagerKind::ShowMore && position >= show as usize;
                    position += 1;
                    SpreadRow {
                        id: row.id,
                        lens: row.lens,
                        html: row.html,
                        cells: row.cells,
                        more,
                        label: row.label,
                        image: row.image,
                        place: row.place,
                        number: numbered.then_some(number),
                    }
                })
                .collect(),
        })
        .filter(|s| !s.rows.is_empty() || !s.headings.is_empty())
        .collect();

    let empty = total_rows == 0;
    let hidden = empty && input.wrapper.hide_empty;
    let pager = match pager_kind {
        PagerKind::None => PagerNode {
            kind: "none".to_string(),
            links: Value::Null,
            next_url: None,
            more_url: None,
            show: 0,
        },
        PagerKind::Full | PagerKind::Mini => PagerNode {
            kind: pager_kind.as_str().to_string(),
            links: if input.pager.total_pages > 1 || input.pager.by_cursor {
                input.pager.links.clone()
            } else {
                Value::Null
            },
            next_url: None,
            more_url: None,
            show: 0,
        },
        PagerKind::LoadMore => {
            let next_url = input
                .pager
                .links
                .get("next_url")
                .and_then(Value::as_str)
                .map(str::to_string);
            if next_url.is_some() {
                behaviours.insert(Behaviour::LoadMore);
            }
            PagerNode {
                kind: "load_more".to_string(),
                links: Value::Null,
                next_url,
                more_url: None,
                show: 0,
            }
        }
        PagerKind::ShowMore => {
            if total_rows > show as usize {
                behaviours.insert(Behaviour::ShowMore);
            }
            PagerNode {
                kind: "show_more".to_string(),
                links: Value::Null,
                next_url: None,
                more_url: (input.pager.total_pages > 1)
                    .then(|| input.pager.more_url.clone())
                    .flatten(),
                show,
            }
        }
    };
    let summary = (input.wrapper.summary && !empty && !input.pager.by_cursor).then(|| {
        let from = u64::from(input.pager.page.max(1) - 1) * u64::from(input.pager.per_page) + 1;
        Summary {
            from,
            to: from + total_rows as u64 - 1,
            total: input.pager.total.max(from + total_rows as u64 - 1),
            total_is_lower_bound: input.pager.total_is_lower_bound,
        }
    });
    if let Some(behaviour) = spread_behaviour(spread.name()) {
        behaviours.insert(behaviour);
    }
    let title_text = input.title.as_deref().filter(|t| !t.trim().is_empty());
    let mut widget = widget(
        spread.name(),
        &settings,
        input.tokens,
        title_text.unwrap_or(input.gather_label),
        row_heading_level(input.grouping, base),
    );
    if is_map {
        // A map for a page with a place on it, or whose later rows, loaded
        // in place, may have one; otherwise neither the module nor the tile
        // server is asked for.
        let maps = any_place || pager.next_url.is_some();
        if maps {
            behaviours.insert(Behaviour::Map);
        }
        widget.insert("maps".into(), Value::Bool(maps));
        widget.insert(
            "origin".into(),
            super::maps::start(&settings).unwrap_or_default(),
        );
        widget.insert(
            "label".into(),
            Value::from(title_text.unwrap_or(input.gather_label)),
        );
    }
    let cell_widths = super::spread::stored_cell_width(spread, input.cell_width, input.gather)
        .resolve(&cell_settings(spread.name(), &settings), input.tokens);
    SpreadTree {
        spread: spread.name().to_string(),
        gather: input.gather.to_string(),
        rows_id: match input.instance {
            Some(instance) => format!("spread-rows-{}-{}", dom_id(input.gather), dom_id(instance)),
            None => format!("spread-rows-{}", dom_id(input.gather)),
        },
        row_mode: if input.fields_rows { "fields" } else { "lens" }.to_string(),
        columns: input.columns,
        settings,
        classes,
        sections,
        row_count: total_rows,
        title: input
            .title
            .filter(|t| !t.trim().is_empty())
            .map(|label| Heading {
                label,
                level: title_level,
            }),
        header_html: input.header_html.filter(|h| !h.trim().is_empty()),
        footer_html: input.footer_html.filter(|h| !h.trim().is_empty()),
        summary,
        empty,
        empty_html: input.empty_html.filter(|t| !t.trim().is_empty()),
        filtered: input.filtered,
        hidden,
        pager,
        cell_widths,
        behaviours,
        widget,
        cache_tags: vec![
            format!("gather_display:{}", input.gather),
            format!("spread:{}", spread.name()),
        ],
    }
}

/// A key over every input [`plan_spread`] reads and the context its rows
/// were drawn in, for a fragment cache, as [`super::plan::cache_key`] is for
/// one item. Two pages of a gather that differ in how many rows a visitor
/// asked for (`pager.per_page`, and `all` with the total), in whether a
/// filter emptied them, or in the width of a cell have different keys, even
/// where their rows are the same. `query` is the gather as it is stored,
/// which the wrapper template reads whole: its description and its last save
/// are in the key with the rest of it. `language` is the page's, whose words the
/// wrapper's own texts (the empty ones, the pager's) are in. The exposed form
/// is no part of the fragment: it is drawn for each request. Computed only
/// when asked for.
pub fn cache_key(
    input: &SpreadInput<'_>,
    query: &crate::gather::GatherQuery,
    context: &super::plan::Context,
    language: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let material = serde_json::json!({
        "spread": input.spread.name(),
        "settings": input.settings,
        "cell_width": super::spread::stored_cell_width(input.spread, input.cell_width, input.gather),
        "tokens": input.tokens,
        "gather": input.gather,
        "query": query,
        "instance": input.instance,
        "rows": input.rows,
        "fields_rows": input.fields_rows,
        "columns": input.columns,
        "grouping": input.grouping,
        "preset_groups": input.preset_groups,
        "wrapper": input.wrapper,
        "title": input.title,
        "header": input.header_html,
        "footer": input.footer_html,
        "empty": input.empty_html,
        "filtered": input.filtered,
        "pager": input.pager,
        "heading_level": input.heading_level,
        "extra_classes": input.extra_classes,
        "gather_label": input.gather_label,
        "context": context,
        "language": language,
        "theme_settings": context.theme_settings.as_deref(),
    });
    let mut hasher = Sha256::new();
    hasher.update(material.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

/// The kernel behaviour an interactive spread is enhanced by: the same
/// closed set the looks name (`docs/design/display.md`, section 2), so a
/// carousel spread and an `image_carousel` look share one script.
pub fn spread_behaviour(spread: &str) -> Option<Behaviour> {
    match spread {
        super::spread::CAROUSEL => Some(Behaviour::Carousel),
        super::spread::GALLERY => Some(Behaviour::Lightbox),
        super::spread::ACCORDION => Some(Behaviour::Accordion),
        super::spread::TABS => Some(Behaviour::Tabs),
        _ => None,
    }
}

/// The heading level an accordion's or tabs' row headings take: their
/// `heading_level` setting, relative to `row_level`, the level the rows sit
/// under.
pub fn row_title_level(settings: &Map<String, Value>, row_level: u8) -> u8 {
    let setting = settings
        .get("heading_level")
        .and_then(Value::as_u64)
        .unwrap_or(2);
    resolve_heading_level(setting, row_level)
}

/// The settings a spread's cell widths are read from: a fading carousel
/// shows one slide at a time at every width, so its `per_view` is one
/// whatever was chosen; every other spread's settings as they are.
fn cell_settings<'s>(
    spread: &str,
    settings: &'s Map<String, Value>,
) -> std::borrow::Cow<'s, Map<String, Value>> {
    let fade = spread == super::spread::CAROUSEL
        && settings.get("effect").and_then(Value::as_str) == Some("fade");
    if !fade {
        return std::borrow::Cow::Borrowed(settings);
    }
    let mut one = settings.clone();
    one.insert("per_view".into(), serde_json::json!({ "base": 1 }));
    std::borrow::Cow::Owned(one)
}

/// What an interactive spread's template reads beyond its settings:
///
/// - `label`: its name for screen readers, the `label` setting, else `name`
///   (the title, else the gather's label);
/// - `heading_level`: an accordion's or tabs' row headings' level;
/// - `per_view_max`: the most slides a carousel shows at any width (its
///   loop clones that many slides at each end);
/// - `accordion_below`: the width in CSS pixels below which tabs are drawn
///   as an accordion, from the theme's breakpoints; 0 for never.
fn widget(
    spread: &str,
    settings: &Map<String, Value>,
    tokens: &ThemeTokens,
    name: &str,
    row_level: u8,
) -> Map<String, Value> {
    let mut out = Map::new();
    if spread_behaviour(spread).is_none() {
        return out;
    }
    let label = settings
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .unwrap_or(name);
    out.insert("label".into(), Value::String(label.to_string()));
    match spread {
        super::spread::CAROUSEL => {
            let fade = settings.get("effect").and_then(Value::as_str) == Some("fade");
            let per_view = settings.get("per_view").cloned().unwrap_or(Value::Null);
            let most = if fade {
                1
            } else {
                resolve_responsive(&per_view, tokens)
                    .into_iter()
                    .filter_map(|(_, n)| n.as_u64())
                    .max()
                    .unwrap_or(1)
                    .clamp(1, MAX_PER_VIEW)
            };
            let per_move = settings
                .get("per_move")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, MAX_PER_VIEW);
            out.insert("per_view_max".into(), Value::from(most));
            out.insert("per_move".into(), Value::from(per_move));
        }
        super::spread::ACCORDION | super::spread::TABS => {
            out.insert(
                "heading_level".into(),
                Value::from(row_title_level(settings, row_level)),
            );
            let below = settings
                .get("accordion_below")
                .and_then(Value::as_str)
                .and_then(Breakpoint::parse)
                .and_then(|bp| {
                    tokens
                        .breakpoints
                        .iter()
                        .find(|(b, _)| *b == bp)
                        .map(|(_, w)| *w)
                })
                .unwrap_or(0);
            if spread == super::spread::TABS {
                out.insert("accordion_below".into(), Value::from(below));
            }
        }
        _ => {}
    }
    out
}

/// `text` cut to the characters an HTML id keeps: letters, digits, `-`
/// and `_`, everything else `-`.
pub fn dom_id(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::display::spread::{GRID, LIST, find};

    fn row(n: usize, values: Vec<Value>) -> PlannedRow {
        PlannedRow {
            id: None,
            lens: Some("summary".into()),
            html: format!("<article>row {n}</article>"),
            cells: Vec::new(),
            group_values: values,
            ..PlannedRow::default()
        }
    }

    fn input<'a>(
        spread: &'a Spread,
        settings: &'a Value,
        tokens: &'a ThemeTokens,
        wrapper: &'a WrapperConfig,
        grouping: &'a [GroupingLevel],
        rows: Vec<PlannedRow>,
    ) -> SpreadInput<'a> {
        SpreadInput {
            spread,
            settings,
            cell_width: None,
            tokens,
            gather: "g.one",
            instance: None,
            rows,
            fields_rows: false,
            columns: Vec::new(),
            grouping,
            preset_groups: None,
            wrapper,
            title: Some("Posts".into()),
            header_html: Some("<p>Head</p>".into()),
            footer_html: None,
            empty_html: None,
            filtered: false,
            pager: PagerInput {
                kind: Some(PagerKind::Full),
                page: 2,
                total_pages: 5,
                total: 42,
                total_is_lower_bound: false,
                per_page: 10,
                links: serde_json::json!({ "next_url": "/x?page=3" }),
                more_url: Some("/x".into()),
                show_more_count: 3,
                by_cursor: false,
            },
            heading_level: 1,
            extra_classes: Vec::new(),
            gather_label: "Posts",
        }
    }

    fn level(field: &str, transform: GroupTransform) -> GroupingLevel {
        GroupingLevel {
            field: field.into(),
            transform,
            heading_level: 2,
            order: GroupOrder::Rows,
            limit: None,
        }
    }

    #[test]
    fn grid_settings_become_classes_and_invalid_ones_their_defaults() {
        let grid = find(GRID).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let settings = serde_json::json!({
            "columns": { "base": 2, "lg": 4 },
            "gap": "huge",
            "aspect_ratio": "16:9",
            "mystery": true,
        });
        let tree = plan_spread(input(
            grid,
            &settings,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert!(
            tree.classes.contains(&"spread-grid--cols-2".to_string()),
            "{:?}",
            tree.classes
        );
        assert!(tree.classes.contains(&"spread-grid--lg-cols-4".to_string()));
        // `huge` is no gap token: read as the default, never an error.
        assert!(tree.classes.contains(&"spread-grid--gap-md".to_string()));
        assert!(
            tree.classes
                .contains(&"spread-grid--ratio-16-9".to_string())
        );
        assert!(!tree.settings.contains_key("mystery"));
        assert!(
            tree.classes
                .iter()
                .all(|c| !c.contains(' ') && !c.contains('"'))
        );
    }

    #[test]
    fn the_map_spread_numbers_on_in_one_list_and_from_one_in_each_group() {
        use crate::display::spread::MAP;
        let map = find(MAP).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let settings = serde_json::json!({ "place_field": "field_geo" });
        let rows = || {
            ["b", "a", "b"]
                .iter()
                .enumerate()
                .map(|(n, key)| row(n, vec![serde_json::json!(key)]))
                .collect::<Vec<_>>()
        };
        let numbers = |tree: &SpreadTree| {
            tree.sections
                .iter()
                .map(|s| {
                    let numbers: Vec<u64> = s.rows.iter().filter_map(|r| r.number).collect();
                    (s.group.clone(), s.name.clone(), numbers)
                })
                .collect::<Vec<_>>()
        };
        // The second page of ten: 11, 12, 13.
        let tree = plan_spread(input(map, &settings, &tokens, &wrapper, &[], rows()));
        assert_eq!(
            numbers(&tree),
            [("[]".to_string(), String::new(), vec![11, 12, 13])]
        );
        // No row has a place and no page follows: no map, no module.
        assert_eq!(tree.widget["maps"], false);
        assert!(!tree.behaviours.contains(&Behaviour::Map));

        let levels = [level("k", GroupTransform::None)];
        let mut planned = rows();
        planned[1].place = Some(RowPlace {
            label: "A place".into(),
            lat: "43.1".into(),
            lon: "11.5".into(),
            directions: true,
            numbered: true,
            origin_label: None,
            links: Vec::new(),
            drive: None,
        });
        let tree = plan_spread(input(map, &settings, &tokens, &wrapper, &levels, planned));
        assert_eq!(
            numbers(&tree),
            [
                ("[\"b\"]".to_string(), "b".to_string(), vec![1, 2]),
                ("[\"a\"]".to_string(), "a".to_string(), vec![1]),
            ]
        );
        assert_eq!(tree.widget["maps"], true);
        assert!(tree.behaviours.contains(&Behaviour::Map));
    }

    #[test]
    fn a_carousel_reads_its_slides_per_view_as_classes_and_its_widget() {
        use crate::display::spread::CAROUSEL;
        let carousel = find(CAROUSEL).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let settings = serde_json::json!({
            "per_view": { "base": 1, "md": 2, "xl": 9 },
            "per_move": 2,
            "peek": true,
        });
        let tree = plan_spread(input(
            carousel,
            &settings,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![]), row(1, vec![])],
        ));
        // 9 slides in view is out of the setting's domain: the default.
        assert!(
            tree.classes
                .contains(&"spread-carousel--per-view-1".to_string()),
            "{:?}",
            tree.classes
        );
        assert!(
            tree.classes
                .contains(&"spread-carousel--md-per-view-2".to_string())
                && tree
                    .classes
                    .contains(&"spread-carousel--lg-per-view-3".to_string()),
            "the default per view: {:?}",
            tree.classes
        );
        assert!(tree.classes.contains(&"spread-carousel--peek".to_string()));
        assert_eq!(tree.widget["per_view_max"], 3);
        assert_eq!(tree.widget["per_move"], 2);
        assert_eq!(tree.widget["label"], "Posts", "named by the title");
        assert!(tree.behaviours.contains(&Behaviour::Carousel));
        assert_eq!(
            tree.cell_widths,
            [
                (0, Fraction::FULL),
                (768, Fraction::one_of(2)),
                (1024, Fraction::one_of(3))
            ]
        );

        // A fade shows one slide at a time at every width, with no peek.
        let fade = serde_json::json!({
            "effect": "fade", "per_view": { "base": 3 }, "peek": true, "label": "Lead stories",
        });
        let tree = plan_spread(input(
            carousel,
            &fade,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert!(
            tree.classes
                .contains(&"spread-carousel--per-view-1".to_string())
        );
        assert!(tree.classes.contains(&"spread-carousel--fade".to_string()));
        assert!(!tree.classes.contains(&"spread-carousel--peek".to_string()));
        assert_eq!(tree.widget["per_view_max"], 1);
        assert_eq!(tree.widget["label"], "Lead stories", "its own label wins");
        // Its one slide is the row's whole width, whatever `per_view` says.
        assert_eq!(
            tree.cell_widths,
            [(0, Fraction::FULL)],
            "a fade's cells are one per view"
        );
    }

    #[test]
    fn autoplay_forces_the_pause_button() {
        use crate::display::spread::CAROUSEL;
        let carousel = find(CAROUSEL).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let settings = serde_json::json!({ "autoplay": true, "pause_button": false });
        let tree = plan_spread(input(
            carousel,
            &settings,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert_eq!(tree.settings["autoplay"], true);
        assert_eq!(
            tree.settings["pause_button"], true,
            "WCAG 2.2.2: moving content can be stopped"
        );
        // Off by default: nothing moves unless asked.
        let tree = plan_spread(input(
            carousel,
            &serde_json::Value::Null,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert_eq!(tree.settings["autoplay"], false);
        assert_eq!(tree.settings["loop"], true);
    }

    #[test]
    fn gallery_accordion_and_tabs_name_their_behaviour_and_heading_level() {
        use crate::display::spread::{ACCORDION, GALLERY, TABS};
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let gallery = find(GALLERY).unwrap();
        let tree = plan_spread(input(
            gallery,
            &serde_json::json!({ "columns": { "base": 2, "lg": 5 }, "aspect_ratio": "4:3" }),
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert!(tree.behaviours.contains(&Behaviour::Lightbox));
        for class in [
            "spread-gallery--cols-2",
            "spread-gallery--lg-cols-5",
            "spread-gallery--gap-sm",
            "spread-gallery--ratio-4-3",
        ] {
            assert!(
                tree.classes.contains(&class.to_string()),
                "{class}: {:?}",
                tree.classes
            );
        }

        // Rows sit under the title (h2 below the page's h1), so a row
        // heading one level below is an h3; one grouping level puts it at h4.
        let accordion = find(ACCORDION).unwrap();
        let tree = plan_spread(input(
            accordion,
            &serde_json::Value::Null,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert!(tree.behaviours.contains(&Behaviour::Accordion));
        assert_eq!(tree.widget["heading_level"], 3);
        let grouping = [level("title", GroupTransform::FirstLetter)];
        let tree = plan_spread(input(
            accordion,
            &serde_json::json!({ "heading_level": 3 }),
            &tokens,
            &wrapper,
            &grouping,
            vec![row(0, vec!["a".into()])],
        ));
        assert_eq!(tree.widget["heading_level"], 5);

        let tabs = find(TABS).unwrap();
        let tree = plan_spread(input(
            tabs,
            &serde_json::json!({ "orientation": "vertical" }),
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert!(tree.behaviours.contains(&Behaviour::Tabs));
        assert!(tree.classes.contains(&"spread-tabs--vertical".to_string()));
        // The stock `md` breakpoint.
        assert_eq!(tree.widget["accordion_below"], 768);
        let tree = plan_spread(input(
            tabs,
            &serde_json::json!({ "accordion_below": "none" }),
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert_eq!(tree.widget["accordion_below"], 0);

        // The spreads before these have no widget and no behaviour of their own.
        let grid = find(GRID).unwrap();
        let tree = plan_spread(input(
            grid,
            &serde_json::Value::Null,
            &tokens,
            &wrapper,
            &[],
            vec![row(0, vec![])],
        ));
        assert!(tree.widget.is_empty());
        assert!(tree.behaviours.is_empty());
    }

    #[test]
    fn rows_group_by_year_then_first_letter_with_relative_headings() {
        let list = find(LIST).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let grouping = [
            level("created", GroupTransform::Year),
            level("title", GroupTransform::FirstLetter),
        ];
        // 2030-01-15, 2030-01-01, 2029-06-01
        let rows = vec![
            row(0, vec![1_894_708_800.into(), "apple".into()]),
            row(1, vec![1_893_456_000.into(), "avocado".into()]),
            row(2, vec![1_893_456_000.into(), "banana".into()]),
            row(3, vec![1_874_966_400.into(), "cherry".into()]),
        ];
        let tree = plan_spread(input(
            list,
            &Value::Null,
            &tokens,
            &wrapper,
            &grouping,
            rows,
        ));
        let shape: Vec<(Vec<(String, u8)>, usize)> = tree
            .sections
            .iter()
            .map(|s| {
                (
                    s.headings
                        .iter()
                        .map(|h| (h.label.clone(), h.level))
                        .collect(),
                    s.rows.len(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                (vec![("2030".into(), 3), ("A".into(), 4)], 2),
                (vec![("B".into(), 4)], 1),
                (vec![("2029".into(), 3), ("C".into(), 4)], 1),
            ]
        );
        // The title one below the page's `h1`, the groups below the title.
        assert_eq!(tree.title.map(|t| t.level), Some(2));
        assert_eq!(row_heading_level(&grouping, 1), 3);
    }

    #[test]
    fn a_group_limit_puts_the_rest_under_no_heading() {
        let list = find(LIST).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let mut by = level("t", GroupTransform::None);
        by.limit = Some(1);
        let grouping = [by];
        let rows = vec![
            row(0, vec!["a".into()]),
            row(1, vec!["b".into()]),
            row(2, vec!["a".into()]),
        ];
        let tree = plan_spread(input(
            list,
            &Value::Null,
            &tokens,
            &wrapper,
            &grouping,
            rows,
        ));
        assert_eq!(tree.sections.len(), 2);
        assert_eq!(tree.sections[0].rows.len(), 2);
        assert!(tree.sections[1].headings.is_empty());
    }

    #[test]
    fn the_page_size_the_filter_and_the_cell_are_in_the_fragment_key() {
        use crate::display::plan::Context;
        use crate::gather::GatherQuery;
        let query = GatherQuery::default();
        let grid = find(GRID).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let settings = serde_json::json!({});
        let own = serde_json::json!("1/2");
        let legacy = serde_json::json!("100vw / columns");
        let base = || {
            input(
                grid,
                &settings,
                &tokens,
                &wrapper,
                &[],
                vec![row(0, vec![])],
            )
        };
        let key = |input: &SpreadInput<'_>| cache_key(input, &query, &Context::default(), "en");
        let plain = key(&base());
        assert_eq!(plain, key(&base()));

        let mut larger = base();
        larger.pager.per_page = 50;
        assert_ne!(plain, key(&larger), "the same rows on a larger page");
        let mut filtered = base();
        filtered.filtered = true;
        assert_ne!(plain, key(&filtered));
        let mut narrow = base();
        narrow.cell_width = Some(&own);
        assert_ne!(plain, key(&narrow));
        // The free text the grammar replaced means what the grid's own does.
        let mut same = base();
        same.cell_width = Some(&legacy);
        assert_eq!(plain, key(&same));

        // The wrapper prints the gather's description, which is no input of
        // the plan.
        let described = GatherQuery {
            description: Some("Every talk of the year".into()),
            ..GatherQuery::default()
        };
        assert_ne!(
            plain,
            cache_key(&base(), &described, &Context::default(), "en")
        );

        // The region the cell is in reaches the key through the context.
        let sizes = |region| Some(cell_sizes(grid, &settings, None, &tokens, "g.one", region));
        let context = |region| Context {
            image_sizes: sizes(region),
            ..Context::default()
        };
        assert_ne!(
            cache_key(&base(), &query, &context(ContentRegion::viewport()), "en"),
            cache_key(
                &base(),
                &query,
                &context(ContentRegion::page(Some(1200), &[(769, 340)])),
                "en",
            ),
        );
        let card = Context {
            card_link: true,
            ..Context::default()
        };
        assert_ne!(plain, cache_key(&base(), &query, &card, "en"));
        assert_ne!(
            plain,
            cache_key(&base(), &query, &Context::default(), "it"),
            "the wrapper's own words are in the page's language"
        );
    }

    #[test]
    fn a_filtered_empty_spread_is_told_from_one_with_no_content() {
        let list = find(crate::display::spread::LIST).unwrap();
        let tokens = ThemeTokens::default();
        let wrapper = WrapperConfig::default();
        let settings = serde_json::json!({});
        let mut nothing = input(list, &settings, &tokens, &wrapper, &[], Vec::new());
        nothing.empty_html = Some(" ".into());
        let tree = plan_spread(nothing);
        assert!(tree.empty && !tree.filtered && tree.empty_html.is_none());
        let mut none_match = input(list, &settings, &tokens, &wrapper, &[], Vec::new());
        none_match.filtered = true;
        none_match.empty_html = Some("<p>Try fewer filters.</p>".into());
        let tree = plan_spread(none_match);
        assert!(tree.empty && tree.filtered);
        assert_eq!(
            tree.empty_html.as_deref(),
            Some("<p>Try fewer filters.</p>")
        );
    }

    #[test]
    fn the_wrapper_summary_empty_and_pagers() {
        let list = find(LIST).unwrap();
        let tokens = ThemeTokens::default();
        let mut wrapper = WrapperConfig {
            summary: true,
            ..WrapperConfig::default()
        };
        let rows: Vec<PlannedRow> = (0..10).map(|i| row(i, vec![])).collect();
        let tree = plan_spread(input(
            list,
            &Value::Null,
            &tokens,
            &wrapper,
            &[],
            rows.clone(),
        ));
        assert_eq!(
            tree.summary,
            Some(Summary {
                from: 11,
                to: 20,
                total: 42,
                total_is_lower_bound: false,
            })
        );
        assert_eq!(tree.pager.kind, "full");
        assert_eq!(tree.title.as_ref().map(|t| t.level), Some(2));
        assert_eq!(tree.header_html.as_deref(), Some("<p>Head</p>"));

        let mut load = input(list, &Value::Null, &tokens, &wrapper, &[], rows.clone());
        load.pager.kind = Some(PagerKind::LoadMore);
        let tree = plan_spread(load);
        assert_eq!(tree.pager.next_url.as_deref(), Some("/x?page=3"));
        assert!(tree.behaviours.contains(&Behaviour::LoadMore));

        let mut more = input(list, &Value::Null, &tokens, &wrapper, &[], rows);
        more.pager.kind = Some(PagerKind::ShowMore);
        let tree = plan_spread(more);
        let flags: Vec<bool> = tree.sections[0].rows.iter().map(|r| r.more).collect();
        assert_eq!(flags.iter().filter(|m| !**m).count(), 3);
        assert_eq!(tree.pager.more_url.as_deref(), Some("/x"));
        assert!(tree.behaviours.contains(&Behaviour::ShowMore));

        // A carousel and tabs are one widget over the page's rows: none is
        // trimmed by `show_more` (the link to every result stays), and
        // `load_more` is the previous and next links.
        for name in [
            crate::display::spread::CAROUSEL,
            crate::display::spread::TABS,
        ] {
            let spread = find(name).unwrap();
            let rows: Vec<PlannedRow> = (0..10).map(|i| row(i, vec![])).collect();
            let mut more = input(spread, &Value::Null, &tokens, &wrapper, &[], rows.clone());
            more.pager.kind = Some(PagerKind::ShowMore);
            let tree = plan_spread(more);
            assert!(
                tree.sections.iter().flat_map(|s| &s.rows).all(|r| !r.more),
                "{name}: every row shown"
            );
            assert!(!tree.behaviours.contains(&Behaviour::ShowMore), "{name}");
            assert_eq!(tree.pager.show, 10, "{name}");
            assert_eq!(tree.pager.more_url.as_deref(), Some("/x"), "{name}");
            let mut load = input(spread, &Value::Null, &tokens, &wrapper, &[], rows);
            load.pager.kind = Some(PagerKind::LoadMore);
            let tree = plan_spread(load);
            assert_eq!(tree.pager.kind, "mini", "{name}");
            assert!(!tree.behaviours.contains(&Behaviour::LoadMore), "{name}");
        }

        let tree = plan_spread(input(
            list,
            &Value::Null,
            &tokens,
            &wrapper,
            &[],
            Vec::new(),
        ));
        assert!(tree.empty && !tree.hidden && tree.summary.is_none());
        wrapper.hide_empty = true;
        let tree = plan_spread(input(
            list,
            &Value::Null,
            &tokens,
            &wrapper,
            &[],
            Vec::new(),
        ));
        assert!(tree.hidden);
    }

    #[test]
    fn group_keys_read_dates_letters_and_nothing() {
        assert_eq!(
            group_key(&"2026-12-08T10:00:00Z".into(), GroupTransform::Month)
                .unwrap()
                .0,
            "2026-12"
        );
        assert_eq!(
            group_key(&"2026-12-08".into(), GroupTransform::Day)
                .unwrap()
                .0,
            "2026-12-08"
        );
        assert_eq!(
            group_key(&"éclair".into(), GroupTransform::FirstLetter)
                .unwrap()
                .0,
            "É"
        );
        assert_eq!(
            group_key(&"42 things".into(), GroupTransform::FirstLetter)
                .unwrap()
                .0,
            "#"
        );
        assert!(group_key(&Value::Null, GroupTransform::None).is_none());
        assert!(group_key(&"".into(), GroupTransform::Year).is_none());
    }
}
