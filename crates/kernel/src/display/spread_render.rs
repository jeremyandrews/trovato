//! A gather's page drawn through its spread: the rows loaded and drawn
//! through their lens or looks, the spread planned ([`super::spread_plan`]),
//! then its template and the one wrapper template drawn
//! (`docs/design/display.md`, section 4).
//!
//! A page of N rows costs what the rows' lenses cost in
//! [`super::listing`] (one batch per kind of supporting data), plus, for the
//! theme's `sections` shape, one batch of category labels: never a statement
//! or a plugin call per row. A `fields` row reads only the gather's own row,
//! already cut by its field access pass, so it costs nothing more at all.
//!
//! Templates: the spread draws through the first of
//! `spreads/<name>--<gather id>.html` and its declared template
//! (`spreads/<name>.html` unless it names another) the theme has, linted like every display template, inside `gather/spread.html`,
//! the wrapper (title, exposed form, header, summary, empty text, footer,
//! pager).

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use uuid::Uuid;

use super::behaviour::Behaviour;
use super::cell_width::{CellSizes, ContentRegion};
use super::lens::{LabelPosition, LensConfig, LensField, ResolvedLens};
use super::listing::{self, Options, Row};
use super::plan::{
    Context, DisplayInput, FieldVisibility, ItemData, ItemMeta, Support, TraversalPath,
};
use super::spread::{self, Effective, RowPlan};
use super::spread_plan::{self, Cell, Column, PagerInput, PlannedRow, SpreadInput, SpreadTree};
use crate::gather::types::{GatherQuery, GatherResult, PagerKind, RowField, SortDirection};
use crate::state::AppState;
use crate::tap::UserContext;

/// The sort a page was asked for with `?sort=` and `?order=`, already
/// checked against the gather's exposed sorts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenSort {
    /// The field.
    pub field: String,
    /// The direction.
    pub direction: SortDirection,
}

/// Where a spread's links point.
#[derive(Debug, Clone, Default)]
pub struct Links {
    /// The page links as `templates/gather/pager.html` reads them; `Null`
    /// with one page.
    pub pager: Value,
    /// The gather's own page.
    pub more_url: Option<String>,
    /// The address a sort link adds `sort=` and `order=` to (ending in `?`
    /// or `&`), keeping the page's filters; empty for no sort links.
    pub sort_prefix: String,
    /// The sort the page shows, when the visitor chose one.
    pub sort: Option<ChosenSort>,
}

/// One gather page to draw.
#[derive(Debug, Clone)]
pub struct Page<'a> {
    /// The gather, its display already overridden by a tile or reference.
    pub query: &'a GatherQuery,
    /// The page of results.
    pub result: &'a GatherResult,
    /// Who it is drawn for.
    pub viewer: &'a UserContext,
    /// The page's language.
    pub language: &'a str,
    /// The stages read.
    pub stage_ids: &'a [Uuid],
    /// The heading level of the place it is drawn (1 under a page's `h1`).
    pub heading_level: u8,
    /// Its links.
    pub links: Links,
    /// The term a term page is about.
    pub term: Option<&'a Value>,
    /// The gather route argument the page was reached with, for `{argument}`.
    pub argument: Option<String>,
    /// The exposed filter form, already drawn; empty for none.
    pub exposed_form: String,
    /// Whether a visitor's exposed filter cut the rows: an empty result is
    /// then "no matches", not "no content".
    pub filtered: bool,
    /// Whether the visitor may choose the page's size: every row must then be
    /// within reach of a page link, whatever pager the wrapper names.
    pub page_sizes: bool,
    /// The place it is drawn in, for the `sizes` of its images.
    pub region: ContentRegion,
    /// Whether the wrapper draws a title (a gather page does; a tile, under
    /// its own title, does not unless one is configured).
    pub default_title: bool,
    /// What tells this drawing apart from the same gather drawn elsewhere on
    /// the page (a tile's machine name, a page builder reference); none for
    /// the gather's own page. It makes the rows' element id unique.
    pub instance: Option<String>,
    /// Whether this is the page's first spread (a gather's own page): its
    /// first row's first image is drawn eager and fetched first. A tile or a
    /// page builder reference is not.
    pub eager_first_image: bool,
}

/// A spread drawn, with what its page attaches.
#[derive(Debug, Clone, Default)]
pub struct Rendered {
    /// The wrapper and the spread.
    pub html: String,
    /// The spread's stylesheets and its rows' looks' and layouts', each once.
    pub stylesheets: Vec<String>,
    /// The ES modules the page attaches: the behaviours the rows and the
    /// wrapper need, then the spread's own module.
    pub scripts: Vec<String>,
    /// Whether nothing is drawn: an empty result set to hide.
    pub hidden: bool,
}

/// The value at `key` of a gather row: a top level key, else a key of its
/// `fields` (`fields.<name>` or a bare field name).
pub fn row_value(row: &Value, key: &str) -> Value {
    if let Some(v) = row.get(key) {
        return v.clone();
    }
    let name = key.strip_prefix("fields.").unwrap_or(key);
    let name = name.split('.').next().unwrap_or(name);
    row.get("fields")
        .and_then(|f| f.get(name))
        .or_else(|| row.get(name))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Replace the wrapper tokens in `text`: `{term.label}`,
/// `{term.description}`, `{argument}`, `{total}`. `escape` is applied to
/// each value (HTML escaping for text that goes through a text format).
fn tokens(text: &str, page: &Page<'_>, escape: &dyn Fn(&str) -> String) -> String {
    let term = |key: &str| {
        page.term
            .and_then(|t| t.get(key))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    text.replace("{term.label}", &escape(&term("label")))
        .replace("{term.description}", &escape(&term("description")))
        .replace(
            "{argument}",
            &escape(page.argument.as_deref().unwrap_or("")),
        )
        // A page read by cursor has no total to show.
        .replace(
            "{total}",
            &if page.result.cursor.is_some() {
                String::new()
            } else {
                page.result.total.to_string()
            },
        )
}

/// The context every row of a page is planned in.
fn context(state: &AppState, page: &Page<'_>, heading_level: u8) -> Context {
    Context {
        tenant: crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID),
        theme: state.theme().current_theme_name(),
        theme_settings: Some(state.theme().current_settings()),
        stage: page.stage_ids.first().copied(),
        heading_level,
        now: chrono::Utc::now().timestamp(),
        image_sizes: None,
        eager_first_image: false,
        card_link: false,
        every_value: false,
    }
}

/// The text an empty `query` shows where no spread draws it (a theme's own
/// gather template, a tile's list), in `language` and through the
/// `filtered_html` text format: the one for no matches when a visitor's
/// filter cut the rows (`filtered`), else the one for no content. `None` when
/// the gather has none of its own for the case, which is the template's
/// translated default.
pub fn empty_html(query: &GatherQuery, filtered: bool, language: &str) -> Option<String> {
    empty_source(query, filtered, language)
        .map(|text| crate::content::FilterPipeline::for_format("filtered_html").process(&text))
}

/// The source of [`empty_html`]: the display's own translation, else the
/// site's for that text, else the text as stored.
fn empty_source(query: &GatherQuery, filtered: bool, language: &str) -> Option<String> {
    let layout = &query.display.layout;
    let (key, stored) = if filtered {
        ("no_matches_text", &layout.no_matches_text)
    } else {
        ("empty_text", &query.display.empty_text)
    };
    let stored = stored.as_deref().filter(|t| !t.trim().is_empty())?;
    let own = layout
        .translations
        .get(language)
        .and_then(|texts| texts.get(key))
        .filter(|t| !t.trim().is_empty());
    Some(own.map_or_else(|| crate::i18n::text(stored, &[]), Clone::clone))
}

/// The theme `post_list` shape a legacy list took: its preset groups (each a
/// label and the indexes of its rows), when the shape groups, and its classes.
type ThemeShape = (Option<Vec<(Option<String>, Vec<usize>)>>, Vec<String>);

/// The rows of a lens spread drawn, in order, with the groups the theme's
/// `post_list` shape decided (when the shape decides them) and its class.
/// `None` when a row is not an item a lens can draw (a gather whose fields
/// leave out `id`): the caller draws fields rows instead.
#[allow(clippy::too_many_arguments)] // The page's parts, each needed by the lens listing.
async fn lens_rows(
    state: &AppState,
    page: &Page<'_>,
    lens: &str,
    first: Option<&(u32, String)>,
    theme_shape: bool,
    row_level: u8,
    image_sizes: &CellSizes,
    card_link: bool,
    behaviours: &mut BTreeSet<Behaviour>,
    sheets: &mut BTreeSet<String>,
    shape_out: &mut ThemeShape,
) -> Option<Vec<PlannedRow>> {
    let item_type = page.query.definition.item_type.as_deref();
    let rows: Vec<Row> = page
        .result
        .items
        .iter()
        .map(|r| Row::from_gather(r, item_type))
        .collect::<Option<Vec<_>>>()?;
    let mut lens = lens.to_string();
    let mut image = None;
    let mut level = row_level;
    let mut categories = std::collections::HashMap::new();
    if theme_shape {
        let settings = state.theme().current_settings();
        let shape = super::post_list::Shape::of(settings.post_list, settings.featured_images);
        lens = shape.lens().to_string();
        image = Some(shape.image);
        let groups;
        (groups, categories) =
            super::post_list::shape_groups(state, page.viewer, shape, &rows).await;
        if groups.iter().any(|g| g.label.is_some()) {
            level = crate::settings_schema::resolve_heading_level(2, row_level);
            shape_out.0 = Some(groups.into_iter().map(|g| (g.label, g.rows)).collect());
        }
        shape_out.1 = vec![shape.class()];
    }
    // The lead rows lead the gather, not each page: later pages are drawn
    // through the row lens alone.
    let first = first.filter(|_| page.result.page <= 1);
    let (lead, rest): (Vec<Row>, Vec<Row>) = match first {
        Some((count, _)) => {
            let mut rows = rows;
            let rest = rows.split_off((*count as usize).min(rows.len()));
            (rows, rest)
        }
        None => (Vec::new(), rows),
    };
    let mut planned = Vec::new();
    let mut eager_pending = page.eager_first_image;
    for (rows, lens) in [
        (
            lead,
            first.map(|(_, l)| l.as_str()).unwrap_or(lens.as_str()),
        ),
        (rest, lens.as_str()),
    ] {
        if rows.is_empty() {
            continue;
        }
        let mut options = Options::new(lens, page.language, page.stage_ids);
        options.heading_level = level;
        options.image = image;
        options.categories = Some(&categories);
        options.image_sizes = Some(image_sizes);
        options.card_link = card_link;
        // The page's first image is the first a batch draws: lead rows that
        // draw none leave it to the rows after them.
        options.eager_first_image = eager_pending;
        let drawn = listing::render(state, page.viewer, rows, options).await;
        eager_pending &= !drawn.rows.iter().any(|row| row.tree.eager_image);
        behaviours.extend(drawn.behaviours.iter().copied());
        sheets.extend(drawn.stylesheets.iter().cloned());
        planned.extend(drawn.rows.into_iter().map(|row| PlannedRow {
            id: row.id,
            lens: Some(row.tree.lens.lens.clone()),
            html: row.html,
            ..PlannedRow::default()
        }));
    }
    Some(planned)
}

/// The columns of a `fields` spread: the configured fields, else the
/// gather's, else the first row's keys (a gather that names none).
fn field_list(effective_fields: &[RowField], result: &GatherResult) -> Vec<RowField> {
    if !effective_fields.is_empty() {
        return effective_fields.to_vec();
    }
    result
        .items
        .first()
        .and_then(Value::as_object)
        .map(|row| {
            row.keys()
                .filter(|k| !matches!(k.as_str(), "url" | "author" | "files"))
                .map(|k| RowField {
                    field: k.clone(),
                    look: None,
                    settings: Map::new(),
                    label: None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The rows of a `fields` spread, each value through its look: the row
/// read as an item of the gather's typed columns
/// ([`super::columns::row_schema`]), drawn through a lens of those
/// columns. Nothing is loaded: the row is the gather's, already cut by its
/// field access pass.
fn field_rows(
    state: &AppState,
    page: &Page<'_>,
    fields: &[RowField],
    heading_level: u8,
    image_sizes: &CellSizes,
    behaviours: &mut BTreeSet<Behaviour>,
    sheets: &mut BTreeSet<String>,
) -> Vec<PlannedRow> {
    let item_fields = page
        .query
        .definition
        .item_type
        .as_deref()
        .and_then(|t| state.content_types().get(t))
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    let mut schema = super::columns::row_schema(&page.query.definition, &item_fields);
    for field in fields {
        schema
            .entry(field.field.clone())
            .or_insert_with(|| super::columns::kernel_column(&field.field));
    }
    let definitions = super::columns::definitions(&schema);
    let config = LensConfig {
        fields: fields
            .iter()
            .map(|f| {
                let kind = schema.get(&f.field).cloned().flatten();
                if let Some(named) = f.look.as_deref()
                    && !super::columns::allows(&kind, named)
                {
                    super::plugin_defs::warn_once(
                        &format!("look:gather.{}:{}:{named}", page.query.query_id, f.field),
                        &format!(
                            "gather {}, field {}, names the look '{named}', which is missing, disabled or cannot draw the field; its default look is used",
                            page.query.query_id, f.field
                        ),
                    );
                }
                let look = f
                    .look
                    .as_deref()
                    .filter(|l| super::columns::allows(&kind, l))
                    .map(str::to_string)
                    .unwrap_or_else(|| match &kind {
                        Some(kind) => super::looks::default_look_for_type(kind).to_string(),
                        None => "text_plain".to_string(),
                    });
                let mut entry = LensField::new(
                    &f.field,
                    Some(&look),
                    if f.look.as_deref() == Some(look.as_str()) {
                        f.settings.clone()
                    } else {
                        Map::new()
                    },
                    LabelPosition::Hidden,
                );
                entry.label_text = f.label.clone();
                entry
            })
            .collect(),
        ..LensConfig::default()
    };
    let resolved = ResolvedLens {
        lens: "fields".to_string(),
        config,
        generated: false,
        version: 0,
    };
    let mut ctx = context(state, page, heading_level);
    // The rows' images are read with the cell's width, as a lens row's are.
    ctx.image_sizes = Some(image_sizes.clone());
    let first_ctx = Context {
        eager_first_image: page.eager_first_image,
        ..ctx.clone()
    };
    let mut support = Support {
        image_styles: state.image_styles().is_some(),
        field_kinds: state.field_kinds().clone(),
        ..Support::default()
    };
    for row in &page.result.items {
        for file in row
            .get("files")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|by_field| by_field.values())
            .filter_map(Value::as_array)
            .flatten()
        {
            if let Some(id) = file
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                support.files.insert(id, file.clone());
            }
        }
    }
    let theme = state.theme();
    let mut eager_pending = page.eager_first_image;
    page.result
        .items
        .iter()
        .map(|row| {
            let values: Map<String, Value> = fields
                .iter()
                .map(|f| (f.field.clone(), row_value(row, &f.field)))
                .filter(|(_, v)| !v.is_null())
                .collect();
            let id = row
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            let item = ItemData {
                id,
                item_type: row
                    .get("type")
                    .and_then(Value::as_str)
                    .or(page.query.definition.item_type.as_deref())
                    .unwrap_or("")
                    .to_string(),
                title: row
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                fields: Value::Object(values),
                definitions: definitions.clone(),
                meta: ItemMeta {
                    url: row.get("url").and_then(Value::as_str).map(str::to_string),
                    ..ItemMeta::default()
                },
            };
            let visibility = FieldVisibility::of_filtered(&item.fields);
            let input = DisplayInput {
                item: &item,
                lens: &resolved,
                visibility: &visibility,
                locale: page.language,
                support: &support,
                // The page's first image is the first a row draws.
                context: if eager_pending { &first_ctx } else { &ctx },
                path: TraversalPath::starting_at(item.id),
            };
            let mut tree = super::plan_display(&input);
            eager_pending &= !tree.eager_image;
            super::draw::draw(&mut tree, theme);
            behaviours.extend(tree.behaviours.iter().copied());
            sheets.extend(tree.stylesheets.iter().cloned());
            let drawn: Vec<&super::tree::FieldNode> = tree.lens.fields().collect();
            let cells: Vec<Cell> = fields
                .iter()
                .map(|f| Cell {
                    field: f.field.clone(),
                    label: f.label.clone().unwrap_or_else(|| f.field.clone()),
                    html: drawn
                        .iter()
                        .find(|n| n.field == f.field)
                        .map(|n| n.html.clone())
                        .unwrap_or_default(),
                })
                .collect();
            let mut html = String::from("<div class=\"spread-row\">");
            for cell in cells.iter().filter(|c| !c.html.trim().is_empty()) {
                html.push_str(&format!(
                    "<div class=\"spread-row__value spread-row__value--{}\">{}</div>",
                    spread_plan::dom_id(&cell.field),
                    cell.html
                ));
            }
            html.push_str("</div>");
            PlannedRow {
                id,
                lens: None,
                html,
                cells,
                ..PlannedRow::default()
            }
        })
        .collect()
}

/// The columns of a `fields` spread, each with its sort link when it is an
/// exposed sort.
fn columns(fields: &[RowField], page: &Page<'_>) -> Vec<Column> {
    let sorts = &page.query.display.layout.exposed_sorts;
    let first_sort = page.query.definition.sorts.first();
    fields
        .iter()
        .map(|f| {
            let exposed = sorts.iter().find(|s| {
                s.field == f.field || s.field.strip_prefix("fields.") == Some(f.field.as_str())
            });
            let (current, direction) = match &page.links.sort {
                Some(chosen) => (
                    exposed.is_some_and(|s| s.field == chosen.field),
                    chosen.direction.clone(),
                ),
                None => (
                    first_sort.is_some_and(|s| {
                        s.field == f.field
                            || s.field.strip_prefix("fields.") == Some(f.field.as_str())
                    }),
                    first_sort.map(|s| s.direction.clone()).unwrap_or_default(),
                ),
            };
            // No sort links where nothing says where they lead.
            let exposed = exposed.filter(|_| !page.links.sort_prefix.is_empty());
            let sort_url = exposed.map(|s| {
                // Asking again reverses a sorted column.
                let next = if current && direction == SortDirection::Asc {
                    SortDirection::Desc
                } else {
                    SortDirection::Asc
                };
                let next = if s.allows(&next) {
                    next
                } else {
                    s.directions.first().cloned().unwrap_or_default()
                };
                format!(
                    "{}sort={}&order={}",
                    page.links.sort_prefix,
                    urlencoding::encode(&s.field),
                    match next {
                        SortDirection::Asc => "asc",
                        SortDirection::Desc => "desc",
                    }
                )
            });
            Column {
                field: f.field.clone(),
                label: f.label.clone().unwrap_or_else(|| f.field.clone()),
                sort_url,
                aria_sort: current.then(|| match direction {
                    SortDirection::Asc => "ascending".to_string(),
                    SortDirection::Desc => "descending".to_string(),
                }),
                low_priority: false,
            }
        })
        .collect()
}

/// Draw `page` through its spread. `effective` is what [`spread::effective`]
/// read from the gather's display (with a tile's or reference's override).
pub async fn render(state: &AppState, page: Page<'_>, effective: &Effective) -> Rendered {
    let display = &page.query.display;
    let wrapper = &display.layout.wrapper;
    let mut behaviours = BTreeSet::new();
    let mut sheets: BTreeSet<String> = BTreeSet::new();
    // Rows sit below the title when the wrapper draws one (as `plan_spread`
    // places the group headings), else below the place they are drawn in.
    let titled = wrapper.title.as_ref().is_some_and(|t| !t.trim().is_empty()) || page.default_title;
    let base = if titled {
        crate::settings_schema::resolve_heading_level(2, page.heading_level)
    } else {
        page.heading_level
    };
    let mut row_level = spread_plan::row_heading_level(&wrapper.grouping, base);
    let tokens_theme = state.theme().current_tokens();
    let named = named_rows(effective, &tokens_theme, &page.query.query_id);
    // An accordion's or tabs' rows sit under their own row headings.
    if let Some(named) = &named
        && named.titled
    {
        row_level = spread_plan::row_title_level(&named.settings, row_level);
    }
    let mut shape: ThemeShape = (None, Vec::new());
    // The `sizes` every row's images are read with, from the cell width.
    let image_sizes = spread_plan::cell_sizes(
        effective.spread,
        &effective.settings,
        display.layout.cell_width.as_ref(),
        &tokens_theme,
        &page.query.query_id,
        page.region.clone(),
    );
    let card_link = matches!(effective.row, RowPlan::Lens { .. })
        && display.layout.row.as_ref().is_some_and(|row| row.card_link);

    let (mut rows, fields_used) = match &effective.row {
        RowPlan::Lens {
            lens,
            first,
            theme_shape,
        } => match lens_rows(
            state,
            &page,
            lens,
            first.as_ref(),
            *theme_shape,
            row_level,
            &image_sizes,
            card_link,
            &mut behaviours,
            &mut sheets,
            &mut shape,
        )
        .await
        {
            Some(rows) => (rows, None),
            None => {
                let fields = field_list(&spread::gather_fields(page.query), page.result);
                (
                    field_rows(
                        state,
                        &page,
                        &fields,
                        row_level,
                        &image_sizes,
                        &mut behaviours,
                        &mut sheets,
                    ),
                    Some(fields),
                )
            }
        },
        RowPlan::Fields(fields) => {
            let fields = field_list(fields, page.result);
            (
                field_rows(
                    state,
                    &page,
                    &fields,
                    row_level,
                    &image_sizes,
                    &mut behaviours,
                    &mut sheets,
                ),
                Some(fields),
            )
        }
    };
    // Each row's grouping keys, from the gather's own row.
    for (row, raw) in rows.iter_mut().zip(&page.result.items) {
        row.group_values = wrapper
            .grouping
            .iter()
            .map(|level| row_value(raw, &level.field))
            .collect();
    }
    if let Some(named) = &named {
        name_rows(state, &page, named, image_sizes.text(), &mut rows);
    }

    if effective.spread.name() == spread::MAP {
        place_rows(&page, effective, &tokens_theme, &mut rows);
    }

    let escape_text = |s: &str| s.to_string();
    let escape_html = |s: &str| crate::routes::helpers::html_escape(s);
    let title = match &wrapper.title {
        Some(title) => Some(tokens(title, &page, &escape_text)),
        None if page.default_title => Some(
            page.term
                .and_then(|t| t.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(&page.query.label)
                .to_string(),
        ),
        None => None,
    };
    let filtered = |text: &Option<String>| {
        text.as_ref().map(|t| {
            crate::content::FilterPipeline::for_format("filtered_html").process(&tokens(
                t,
                &page,
                &escape_html,
            ))
        })
    };
    let columns = fields_used
        .as_ref()
        .map(|f| columns(f, &page))
        .unwrap_or_default();
    let pager_kind = match wrapper
        .pager
        .unwrap_or_else(|| PagerKind::from_config(&display.pager))
    {
        // Rows past the page a visitor sized must stay within reach.
        PagerKind::None | PagerKind::ShowMore if page.page_sizes => PagerKind::Full,
        kind => kind,
    };
    if card_link {
        shape.1.push("spread--card-links".to_string());
    }
    let input = SpreadInput {
        spread: effective.spread,
        settings: &effective.settings,
        cell_width: display.layout.cell_width.as_ref(),
        tokens: &tokens_theme,
        gather: &page.query.query_id,
        instance: page.instance.as_deref(),
        rows,
        fields_rows: fields_used.is_some(),
        columns,
        grouping: &wrapper.grouping,
        preset_groups: shape.0,
        wrapper,
        title,
        header_html: filtered(&display.header),
        footer_html: filtered(&display.footer),
        empty_html: filtered(&empty_source(page.query, page.filtered, page.language)),
        filtered: page.filtered,
        pager: PagerInput {
            kind: Some(pager_kind),
            page: page.result.page,
            total_pages: page.result.total_pages,
            total: page.result.total,
            total_is_lower_bound: page.result.total_is_lower_bound,
            per_page: page.result.per_page,
            links: page.links.pager.clone(),
            more_url: page.links.more_url.clone(),
            show_more_count: wrapper.show_more_count.unwrap_or(5),
            by_cursor: page.result.cursor.is_some(),
        },
        heading_level: page.heading_level,
        extra_classes: shape.1,
        gather_label: &page.query.label,
    };
    let mut tree = spread_plan::plan_spread(input);
    finish_columns(&mut tree);
    behaviours.extend(tree.behaviours.iter().copied());
    for tag in &tree.cache_tags {
        crate::edge_cache::tags::record_tag(tag);
    }
    // A visitor who filtered down to nothing keeps the form to widen the
    // filter (and its Clear link): an exposed form is never hidden.
    if tree.hidden && !page.exposed_form.trim().is_empty() {
        tree.hidden = false;
    }
    if tree.hidden {
        return Rendered {
            hidden: true,
            ..Rendered::default()
        };
    }
    let (html, drawn) = draw(state, effective.spread, &tree, &page);
    let mut scripts = super::behaviour::scripts(&behaviours);
    // A spread's own module and stylesheets, only on a page its template
    // drew rows on (not for an empty result, which the wrapper draws as its
    // empty text, nor when the template failed and the rows were drawn
    // bare); a plugin's from its own `/static/plugins/<name>/`, same origin
    // (`docs/design/display.md`, section 8).
    let own_assets = drawn && !tree.empty;
    if own_assets {
        scripts.extend(effective.spread.module_url());
    }
    Rendered {
        html,
        // The spread's own stylesheets (only when its template drew rows),
        // the one link card's whatever the spread, then those its rows'
        // plugin looks and layouts declare.
        stylesheets: {
            let mut all = if own_assets {
                effective.spread.stylesheet_urls()
            } else {
                Vec::new()
            };
            if card_link {
                all.push(CARD_LINKS_CSS.to_string());
            }
            all.extend(
                sheets
                    .into_iter()
                    .filter(|s| !all.contains(s))
                    .collect::<Vec<_>>(),
            );
            all
        },
        scripts,
        hidden: false,
    }
}

/// The rules that stretch a title's link over its card (the row's
/// `card_link`).
const CARD_LINKS_CSS: &str = "/static/css/spreads/card-links.css";

/// What an interactive spread reads from each row beyond its drawing.
struct Named {
    /// The spread's settings, normalised.
    settings: Map<String, Value>,
    /// The setting naming the field a row's label comes from.
    label_field: &'static str,
    /// Whether each row is drawn under its own heading (accordion, tabs).
    titled: bool,
    /// Whether each row shows its image (gallery).
    image: bool,
}

/// What `effective`'s spread reads from each row, `None` for a spread that
/// names no row (list, grid, table, carousel).
fn named_rows(
    effective: &Effective,
    tokens: &crate::theme::tokens::ThemeTokens,
    gather: &str,
) -> Option<Named> {
    let (label_field, titled, image) = match effective.spread.name() {
        spread::ACCORDION => ("heading_field", true, false),
        spread::TABS => ("label_field", true, false),
        spread::GALLERY => ("caption_field", false, true),
        _ => return None,
    };
    let ctx = crate::settings_schema::ValidationContext::new(tokens);
    let settings = effective.spread.schema().read(
        &effective.settings,
        &ctx,
        &format!("gather_display:{gather}"),
    );
    Some(Named {
        settings,
        label_field,
        titled,
        image,
    })
}

/// `value` as one line of plain text: a string with its tags taken out, a
/// number, the first of a list, an object's `value` (or `label`, `title`);
/// `None` when that is empty.
pub fn plain_text(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(s) if s.contains('<') || s.contains('&') => {
            crate::content::page_meta::text_of(s)
        }
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Array(values) => return values.iter().find_map(plain_text),
        Value::Object(obj) => {
            return ["value", "label", "title"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(plain_text));
        }
        _ => return None,
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// Give each row its label and, for a gallery, its image, read from the
/// gather's own row: its fields already cut by the field access pass, its
/// files already resolved by the gather (`files`), so nothing is loaded.
fn name_rows(
    state: &AppState,
    page: &Page<'_>,
    named: &Named,
    image_sizes: &str,
    rows: &mut [PlannedRow],
) {
    let chosen = |key: &str| {
        named
            .settings
            .get(key)
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty())
            .map(str::to_string)
    };
    let label_field = chosen(named.label_field);
    let image_field = chosen("image_field");
    // The thumbnails' set, while derivatives are served.
    let thumbnails = state
        .image_styles()
        .map(|_| crate::services::image_set::resolve(Some("thumbnail")));
    // The page's first image is the first a row shows: its thumbnail, or
    // the first its lens drew for a row without one.
    let mut eager_pending = page.eager_first_image;
    // The image field of each item type, found once per type.
    let mut type_image: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    for (row, raw) in rows.iter_mut().zip(&page.result.items) {
        let title = raw.get("title").and_then(plain_text);
        row.label = label_field
            .as_deref()
            .and_then(|f| plain_text(&row_value(raw, f)))
            .or(title);
        if !named.image {
            continue;
        }
        let item_type = raw
            .get("type")
            .and_then(Value::as_str)
            .or(page.query.definition.item_type.as_deref())
            .unwrap_or("")
            .to_string();
        let field = match &image_field {
            Some(f) => Some(f.clone()),
            None => type_image
                .entry(item_type.clone())
                .or_insert_with(|| {
                    state.content_types().get(&item_type).and_then(|ct| {
                        super::lens::image_field(&ct.fields).map(|f| f.field_name.clone())
                    })
                })
                .clone(),
        };
        row.image = field.and_then(|f| {
            row_image(
                raw,
                &f,
                row.label.as_deref(),
                thumbnails.as_ref().map(|set| (set, image_sizes)),
            )
        });
        match &mut row.image {
            Some(image) => {
                image.eager = eager_pending;
                eager_pending = false;
            }
            None if row.html.contains("loading=\"eager\"") => eager_pending = false,
            None => {}
        }
    }
}

/// Give each row its place for the `map` spread, read as the `map` look
/// reads one ([`super::maps::located_by`]) from the gather's own row: a
/// field the viewer may not see is already gone from it, so neither the
/// place, its links nor its stored route ([`super::route`]) is ever written,
/// and nothing is loaded. A row has
/// one pin: the first place of a field that holds several.
fn place_rows(
    page: &Page<'_>,
    effective: &Effective,
    tokens: &crate::theme::tokens::ThemeTokens,
    rows: &mut [PlannedRow],
) {
    let settings = effective.spread.schema().read(
        &effective.settings,
        &crate::settings_schema::ValidationContext::new(tokens),
        &format!("gather_display:{}", page.query.query_id),
    );
    let named = |key: &str| {
        settings
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty())
    };
    let Some(place_field) = named("place_field") else {
        return;
    };
    let menu = settings.get("menu").and_then(Value::as_bool) != Some(false);
    let origin_label = super::maps::origin_label(&settings);
    for (row, raw) in rows.iter_mut().zip(&page.result.items) {
        let sibling = |key: &str| {
            named(key)
                .map(|field| row_value(raw, field))
                .filter(|v| !v.is_null())
        };
        let values = match row_value(raw, place_field) {
            Value::Null => continue,
            value => super::prepare::values_of(&value),
        };
        let title = raw.get("title").and_then(plain_text).unwrap_or_default();
        row.place = super::maps::located_by(&sibling, &title, &settings, &values)
            .into_iter()
            .next()
            .map(|(point, label)| spread_plan::RowPlace {
                label,
                lat: super::maps::degrees(point.lat()),
                lon: super::maps::degrees(point.lon()),
                directions: true,
                numbered: true,
                origin_label: origin_label.clone(),
                links: if menu {
                    super::maps::links(point, &settings)
                } else {
                    Vec::new()
                },
                drive: super::route::drive(
                    raw.get("id").and_then(Value::as_str).unwrap_or_default(),
                    &settings,
                    &sibling,
                ),
            });
    }
}

/// The first image of `field` in a gather row, from the files the gather
/// resolved for it (only those the viewer may be served). Its text
/// alternative is the file's, else `label`: the thumbnail is a link's only
/// content and needs a name.
fn row_image(
    raw: &Value,
    field: &str,
    label: Option<&str>,
    thumbnail: Option<(&crate::services::image_set::ImageSet, &str)>,
) -> Option<spread_plan::RowImage> {
    let name = field.strip_prefix("fields.").unwrap_or(field);
    // The field itself must have survived the field access pass.
    let allowed = raw
        .get("fields")
        .and_then(|f| f.get(name))
        .or_else(|| raw.get(name))
        .is_some_and(|v| !v.is_null());
    if !allowed {
        return None;
    }
    let file = raw
        .get("files")
        .and_then(|f| f.get(name))
        .and_then(Value::as_array)?
        .iter()
        .find(|f| {
            f.get("mime")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("image/"))
        })?;
    let url = file.get("url").and_then(Value::as_str)?.to_string();
    let alt = file
        .get("alt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .or(label)
        .unwrap_or(name)
        .to_string();
    let picture = thumbnail.and_then(|(set, sizes)| {
        crate::services::image_set::PictureFile::of_entry(file)
            .filter(|f| crate::routes::file::is_original_upload_path(f.path))
            .map(|f| crate::services::image_set::picture(set, &f, sizes))
    });
    Some(spread_plan::RowImage {
        href: url.clone(),
        src: url,
        alt,
        picture,
        eager: false,
    })
}

/// The table's column settings applied: sort links only when its headings
/// sort, low priority columns marked.
fn finish_columns(tree: &mut SpreadTree) {
    let sortable = tree
        .settings
        .get("sortable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let low: Vec<String> = tree
        .settings
        .get("low_priority")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for column in &mut tree.columns {
        if !sortable {
            column.sort_url = None;
        }
        column.low_priority = low.contains(&column.field);
    }
}

/// `tree` with each row's and cell's drawn markup put in `slots` and a
/// marker in its place ([`super::walls`]).
fn slotted(tree: &SpreadTree, slots: &mut super::walls::Slots) -> SpreadTree {
    let mut out = tree.clone();
    for section in &mut out.sections {
        for row in &mut section.rows {
            row.html = slots.slot(std::mem::take(&mut row.html));
            for cell in &mut row.cells {
                cell.html = slots.slot(std::mem::take(&mut cell.html));
            }
        }
    }
    out
}

/// The spread through its template, inside the wrapper, and whether its
/// template drew it (`false` when none was found or it failed, and its
/// rows were drawn bare). What the spread's
/// template writes, kernel or plugin, passes the display policy before the
/// page sees it; the rows and cells it places are the plan's drawing and
/// come back untouched ([`super::walls`]).
fn draw(
    state: &AppState,
    spread: &spread::Spread,
    tree: &SpreadTree,
    page: &Page<'_>,
) -> (String, bool) {
    let theme = state.theme();
    let tera = theme.tera();
    let suggestions = spread.template_suggestions(&page.query.query_id);
    let mut slots = super::walls::Slots::new();
    let mut context = tera::Context::new();
    context.insert("display", &slotted(tree, &mut slots));
    context.insert("query", page.query);
    let spread_html = suggestions
        .iter()
        .find(|name| tera.get_template(name).is_ok())
        .and_then(|template| {
            tera.render(template, &context)
                .inspect_err(|e| tracing::warn!(template = %template, error = ?e, "spread template failed; its rows are drawn bare"))
                .ok()
        })
        .map(|html| slots.clean(&html));
    let drawn = spread_html.is_some();
    let spread_html = spread_html.unwrap_or_else(|| bare(tree));
    context.insert("display", tree);
    context.insert("spread_html", &spread_html);
    context.insert("exposed_filter_form", &page.exposed_form);
    if let Some(term) = page.term {
        context.insert("term", term);
    }
    let html = match tera.render("gather/spread.html", &context) {
        Ok(html) => html,
        Err(e) => {
            tracing::warn!(error = ?e, "the spread wrapper failed; the spread is drawn alone");
            spread_html
        }
    };
    (html, drawn)
}

/// A spread without a template that draws it: its rows in a list, so no
/// row is lost.
fn bare(tree: &SpreadTree) -> String {
    let mut html = format!(
        "<ul class=\"spread spread--{}\" id=\"{}\">",
        crate::routes::helpers::html_escape(&tree.spread),
        crate::routes::helpers::html_escape(&tree.rows_id)
    );
    for section in &tree.sections {
        for row in &section.rows {
            html.push_str("<li>");
            html.push_str(&row.html);
            html.push_str("</li>");
        }
    }
    html.push_str("</ul>");
    html
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The wrapper's summary says "at least" when the total is only what
    /// an access checked gather's scan counted before its cap, in the line
    /// and in the template the load_more behaviour recounts it from.
    #[test]
    fn a_lower_bound_summary_says_at_least() {
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let engine =
            crate::theme::ThemeEngine::new(&[templates], None, Default::default()).unwrap();
        let draw = |lower_bound: bool| {
            let mut context = tera::Context::new();
            context.insert(
                "display",
                &serde_json::json!({
                    "spread": "list",
                    "rows_id": "rows",
                    "row_count": 10,
                    "empty": false,
                    "pager": { "kind": "none" },
                    "summary": {
                        "from": 1001, "to": 1010, "total": 1010,
                        "total_is_lower_bound": lower_bound,
                    },
                }),
            );
            context.insert("query", &serde_json::json!({ "query_id": "g" }));
            context.insert("spread_html", "");
            context.insert("exposed_filter_form", "");
            engine
                .tera()
                .render("gather/spread.html", &context)
                .unwrap()
        };
        let counted = draw(false);
        assert!(
            counted.contains(">Showing 1001 to 1010 of 1010</p>"),
            "{counted}"
        );
        let bound = draw(true);
        assert!(
            bound.contains(">Showing 1001 to 1010 of at least 1010</p>"),
            "{bound}"
        );
        assert!(
            bound.contains("data-template=\"Showing {from} to {to} of at least {total}\""),
            "{bound}"
        );
    }

    #[test]
    fn plain_text_reads_each_shape_of_value() {
        assert_eq!(plain_text(&Value::from("  Pisa ")), Some("Pisa".into()));
        assert_eq!(
            plain_text(
                &serde_json::json!({ "value": "<p>Fog &amp; <b>herons</b></p>", "format": "x" })
            ),
            Some("Fog & herons".into())
        );
        assert_eq!(
            plain_text(&serde_json::json!(["", "Lucca"])),
            Some("Lucca".into())
        );
        assert_eq!(plain_text(&Value::from(2026)), Some("2026".into()));
        assert_eq!(plain_text(&Value::from("   ")), None);
        assert_eq!(plain_text(&Value::Null), None);
    }

    #[test]
    fn a_row_image_is_the_first_image_its_field_kept() {
        let row = serde_json::json!({
            "title": "Harbour",
            "fields": { "field_image": ["a", "b"], "field_doc": "c" },
            "files": {
                "field_image": [
                    { "id": "a", "url": "/files/a.pdf", "mime": "application/pdf" },
                    { "id": "b", "url": "/files/b.jpg", "mime": "image/jpeg", "alt": " " },
                ],
                "field_secret": [{ "id": "s", "url": "/files/s.jpg", "mime": "image/jpeg" }],
            },
        });
        let image = row_image(&row, "field_image", Some("Harbour"), None).unwrap();
        assert_eq!(image.href, "/files/b.jpg");
        assert_eq!(
            image.alt, "Harbour",
            "blank alt text: the label names the link"
        );
        assert_eq!(
            row_image(&row, "fields.field_image", None, None)
                .unwrap()
                .alt,
            "field_image"
        );
        // A field the field access pass took out of the row shows nothing,
        // whatever files arrived beside it.
        assert!(row_image(&row, "field_secret", None, None).is_none());
        assert!(row_image(&row, "field_doc", None, None).is_none());
    }
}
