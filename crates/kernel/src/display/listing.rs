//! Rows through a lens: what every listing of items draws its teasers with
//! (the front page's promoted list, the blog listing and every list gather,
//! RSS and Atom entries, search results).
//!
//! A page of N rows costs one batched load per kind of supporting data the
//! lenses in use read, whatever N is (`docs/design/display.md`, section 7):
//! the files their file and image looks show (none when the rows came from a
//! gather, which resolved them already), the items their reference looks
//! point at (a batch per depth, each access checked), the category terms
//! their category looks name (with the term pages, and the hierarchy only
//! for `category_trail`), and the aliases of the items their Link fields
//! name. Nothing is loaded for a lens that does not draw it. No plugin is
//! called: each row's fields arrive already cut by its field access filter,
//! and the plan reads only what the rows and these batches hold.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::Value;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::behaviour::Behaviour;
use super::lens::{self, ResolvedLens};
use super::plan::{
    Context, DisplayInput, FieldVisibility, ItemData, ItemMeta, Support, Term, TrailStep,
    TraversalPath,
};
use super::tree::DisplayTree;
use super::{draw, load, plan, store};
use crate::content::comment_settings::{CommentMode, effective_mode};
use crate::state::AppState;
use crate::tap::UserContext;

/// One row to draw: an item, its fields already cut by its field access
/// filter.
#[derive(Debug, Clone)]
pub struct Row {
    /// The item's id.
    pub id: Option<Uuid>,
    /// Its type.
    pub item_type: String,
    /// Its title.
    pub title: String,
    /// Its fields, after its field access filter.
    pub fields: Value,
    /// What its pseudo fields show.
    pub meta: ItemMeta,
    /// The files its File fields name that the viewer may be served, when
    /// the caller resolved them already (a gather row's `files`); the rest
    /// are loaded in one batch.
    pub files: HashMap<Uuid, Value>,
    /// Whether the media its Media fields name were read already, those the
    /// viewer may see being in `files` (a gather's row).
    pub media_read: bool,
    /// Its stored comment count, when the list loaded it.
    pub comments: Option<i64>,
    /// Its own comment setting (`item.comment_mode`), when it overrides its
    /// type's.
    pub comment_mode: Option<String>,
}

impl Row {
    /// A row from a gather's result row: `id`, `type` (else `item_type`),
    /// `title`, `fields` (already cut by the gather's field access pass),
    /// `url`, `created`, `changed`, `author`, `files`, `comment_count` and
    /// `comment_mode`, as the gather service resolved them. A row whose gather
    /// projected fields one by one has its `field_*` keys as its fields.
    pub fn from_gather(row: &Value, item_type: Option<&str>) -> Option<Self> {
        let id = match row.get("id")? {
            Value::String(s) => Uuid::parse_str(s).ok(),
            _ => None,
        }?;
        let item_type = row
            .get("type")
            .and_then(Value::as_str)
            .or(item_type)?
            .to_string();
        let fields = match row.get("fields") {
            Some(Value::Object(fields)) => Value::Object(fields.clone()),
            _ => Value::Object(
                row.as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(k, _)| {
                        k.starts_with("field_") || matches!(k.as_str(), "summary" | "body")
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
        };
        let author = row.get("author").and_then(|a| {
            Some(super::plan::Author {
                name: a.get("name")?.as_str()?.to_string(),
                url: a.get("url").and_then(Value::as_str).map(str::to_string),
            })
        });
        let files: HashMap<Uuid, Value> = row
            .get("files")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|by_field| by_field.values())
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|f| {
                let id = f
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok())?;
                Some((id, f.clone()))
            })
            .collect();
        Some(Self {
            id: Some(id),
            item_type,
            title: row
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            fields,
            meta: ItemMeta {
                url: row.get("url").and_then(Value::as_str).map(str::to_string),
                created: row.get("created").and_then(Value::as_i64),
                changed: row.get("changed").and_then(Value::as_i64),
                author,
                type_label: None,
                excerpt: None,
                comment: false,
            },
            files,
            media_read: true,
            comments: row.get("comment_count").and_then(Value::as_i64),
            comment_mode: row
                .get("comment_mode")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// How rows are drawn.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    /// The lens.
    pub lens: &'a str,
    /// The language the page is drawn in.
    pub language: &'a str,
    /// The stages the page reads, for aliases.
    pub stage_ids: &'a [Uuid],
    /// The heading level of the place the rows are drawn (1 under a page's
    /// `h1`).
    pub heading_level: u8,
    /// Whether each row is drawn through its lens template
    /// (`lens/<lens>--<type>--<id>.html`, …): a page's teasers are; a feed
    /// entry, which reads the tree's field markup, is not.
    pub templates: bool,
    /// The theme's list image rule ([`super::post_list::Shape`]): `Some(true)`
    /// gives a generated teaser the type's first image when it has none,
    /// `Some(false)` takes every image out of it; a stored configuration is
    /// drawn as stored.
    pub image: Option<bool>,
    /// Only the lens's first so many entries are planned and drawn: a feed
    /// without full content reads the summary alone, so the content after
    /// it is never formatted. `None` draws every entry.
    pub first_entries: Option<usize>,
    /// Each row's first category label, the place a log row shows when
    /// the item has no `field_place` ([`super::log::Log`]).
    pub categories: Option<&'a HashMap<Uuid, String>>,
    /// More files to resolve in the rows' one file lookup, returned in
    /// [`Listing::files`]: the front page's lead photo.
    pub also_files: &'a [Uuid],
    /// The first rows drawn through a lens and image rule of their own (a
    /// front page's lead stories), planned in the same batch as the rest.
    /// `None` draws every row through `lens`.
    pub lead: Option<Lead<'a>>,
    /// Each row's own lens, by position, in place of `lens` (rows past its
    /// end use `lens`): a page's item references, each drawn through the
    /// lens its component names, in one batch whatever lenses they use. A
    /// lead row keeps its lead lens.
    pub row_lenses: &'a [&'a str],
    /// The `sizes` the rows' images are read with: the enclosing spread's
    /// cell width per breakpoint. `None` (`100vw`) outside a spread.
    pub image_sizes: Option<&'a super::cell_width::CellSizes>,
    /// Whether each row is one link to its item
    /// ([`super::plan::DisplayInput::card_link`]).
    pub card_link: bool,
    /// Whether the first row's first image is the page's first, drawn
    /// eager and fetched first (the first spread of a page).
    pub eager_first_image: bool,
    /// Each row's template also gets its [`super::brief::Brief`] (a `dense`
    /// list).
    pub brief: bool,
    /// [`Context::every_value`]: the fields of comments.
    pub every_value: bool,
}

/// The first rows of a listing drawn their own way ([`Options::lead`]).
#[derive(Debug, Clone, Copy)]
pub struct Lead<'a> {
    /// How many of the first rows.
    pub rows: usize,
    /// Their lens.
    pub lens: &'a str,
    /// Their list image rule, as [`Options::image`].
    pub image: Option<bool>,
}

impl<'a> Options<'a> {
    /// Rows drawn through `lens` with their templates, under a page's `h1`,
    /// the image as the lens has it.
    pub fn new(lens: &'a str, language: &'a str, stage_ids: &'a [Uuid]) -> Self {
        Self {
            lens,
            language,
            stage_ids,
            heading_level: 1,
            templates: true,
            image: None,
            first_entries: None,
            categories: None,
            also_files: &[],
            lead: None,
            row_lenses: &[],
            image_sizes: None,
            card_link: false,
            eager_first_image: false,
            brief: false,
            every_value: false,
        }
    }
}

/// The looks that draw an image.
pub(super) const IMAGE_LOOKS: &[&str] = &[
    "image",
    "image_background",
    "image_url",
    "image_carousel",
    "image_gallery",
];

/// `resolved` under the theme's list image rule.
fn with_image_rule(
    mut resolved: ResolvedLens,
    image: Option<bool>,
    definitions: &[FieldDefinition],
) -> ResolvedLens {
    if !resolved.generated {
        return resolved;
    }
    let has_image = |r: &ResolvedLens| {
        r.config
            .fields
            .iter()
            .any(|f| f.look.as_deref().is_some_and(|l| IMAGE_LOOKS.contains(&l)))
    };
    match image {
        Some(true) if !has_image(&resolved) => {
            if let Some(field) = lens::image_field(definitions) {
                let mut entry = super::lens::LensField::new(
                    &field.field_name,
                    Some("image"),
                    serde_json::json!({ "link": "item" })
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                    super::lens::LabelPosition::Hidden,
                );
                entry.values.first = Some(1);
                resolved.config.fields.insert(0, entry);
            }
        }
        Some(false) => resolved
            .config
            .fields
            .retain(|f| !f.look.as_deref().is_some_and(|l| IMAGE_LOOKS.contains(&l))),
        _ => {}
    }
    resolved
}

/// One row drawn.
#[derive(Debug, Clone)]
pub struct Drawn {
    /// The item's id.
    pub id: Option<Uuid>,
    /// The planned and drawn tree.
    pub tree: DisplayTree,
    /// The row through its lens template; empty when templates were not
    /// asked for or none resolved.
    pub html: String,
    /// Its log cells; empty when no templates were asked for.
    pub log: super::log::Log,
}

/// Every row drawn, in order, and the behaviours they need.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// The rows.
    pub rows: Vec<Drawn>,
    /// The kernel behaviours the rows' looks need, for the page head.
    pub behaviours: BTreeSet<Behaviour>,
    /// The stylesheets the rows' plugin looks and layouts declare.
    pub stylesheets: BTreeSet<String>,
    /// Those of [`Options::also_files`] the viewer may be served.
    pub files: HashMap<Uuid, Value>,
}

impl Listing {
    /// The module addresses the page attaches.
    pub fn scripts(&self) -> Vec<String> {
        super::behaviour::scripts(&self.behaviours)
    }

    /// The stylesheet addresses the page links.
    pub fn stylesheets(&self) -> Vec<String> {
        self.stylesheets.iter().cloned().collect()
    }
}

/// The looks that show files.
const FILE_LOOKS: &[&str] = &[
    "file_link",
    "file_table",
    "media_figure",
    "media_player",
    "image",
    "image_background",
    "image_url",
    "image_carousel",
    "image_gallery",
];

/// The looks that show category terms.
pub(super) const CATEGORY_LOOKS: &[&str] = &[
    "category_label",
    "category_link",
    "category_chip",
    "category_trail",
];

/// The type's field definitions as a listing draws them: its own, and, when
/// it declares no body but a row stores one under a body name (BL-21: a
/// type registered without its fields), that body as a long text field, and
/// likewise a summary as a text field, so a teaser never loses the text a
/// row holds.
pub(crate) fn definitions_for(
    state: &AppState,
    item_type: &str,
    rows: &[&Value],
) -> Vec<FieldDefinition> {
    let mut definitions = state
        .content_types()
        .get(item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    if lens::body_field(&definitions).is_none()
        && let Some(name) = lens::BODY_FIELD_NAMES
            .iter()
            .find(|name| rows.iter().any(|fields| fields.get(**name).is_some()))
    {
        definitions.push(FieldDefinition::new(name, FieldType::TextLong).label("Body"));
    }
    // A hand written teaser the rows store under a summary field's name,
    // though the type declares none: the teaser reads it, as feeds did.
    if lens::summary_field(&definitions).is_none()
        && let Some(name) = lens::SUMMARY_FIELD_NAMES
            .iter()
            .find(|name| rows.iter().any(|fields| fields.get(**name).is_some()))
    {
        definitions.push(
            FieldDefinition::new(name, FieldType::Text { max_length: None }).label("Summary"),
        );
    }
    definitions
}

/// A row storing its body or summary under another of the conventional
/// names than the one its type's definitions read (one item `field_body`,
/// another `body`, a type declaring neither): the value copied to the name
/// read, so every row of the type shows its text.
fn alias_conventional_fields(row: &mut Row, definitions: &[FieldDefinition]) {
    let read = [
        (lens::body_field(definitions), lens::BODY_FIELD_NAMES),
        (lens::summary_field(definitions), lens::SUMMARY_FIELD_NAMES),
    ];
    for (field, names) in read {
        let Some(field) = field else { continue };
        let Some(fields) = row.fields.as_object_mut() else {
            return;
        };
        if !names.contains(&field.field_name.as_str()) || fields.contains_key(&field.field_name) {
            continue;
        }
        let other = names.iter().find(|name| {
            fields.contains_key(**name) && !definitions.iter().any(|d| d.field_name == **name)
        });
        if let Some(value) = other.and_then(|name| fields.get(*name).cloned()) {
            fields.insert(field.field_name.clone(), value);
        }
    }
}

/// Draw `rows` through `options.lens` for `viewer`: the supporting data in
/// batches, then each row planned and drawn.
pub async fn render(
    state: &AppState,
    viewer: &UserContext,
    mut rows: Vec<Row>,
    options: Options<'_>,
) -> Listing {
    if rows.is_empty() && options.also_files.is_empty() {
        return Listing::default();
    }
    // Each type's definitions and lens, once; and the lead rows' lens, for a
    // type a lead row has.
    let mut by_type: HashMap<String, (Vec<FieldDefinition>, ResolvedLens, Option<String>)> =
        HashMap::new();
    let mut lead_by_type: HashMap<String, ResolvedLens> = HashMap::new();
    let mut row_lens_by_type: HashMap<(String, String), ResolvedLens> = HashMap::new();
    let lead_rows = options.lead.map_or(0, |lead| lead.rows);
    for item_type in rows
        .iter()
        .map(|r| r.item_type.clone())
        .collect::<BTreeSet<_>>()
    {
        let of_type: Vec<&Value> = rows
            .iter()
            .filter(|r| r.item_type == item_type)
            .map(|r| &r.fields)
            .collect();
        let definitions = definitions_for(state, &item_type, &of_type);
        let mut resolved = with_image_rule(
            store::resolve(&item_type, options.lens, &definitions),
            options.image,
            &definitions,
        );
        if let Some(first) = options.first_entries {
            resolved.config.fields.truncate(first);
        }
        if let Some(lead) = options.lead
            && rows[..lead_rows.min(rows.len())]
                .iter()
                .any(|r| r.item_type == item_type)
        {
            lead_by_type.insert(
                item_type.clone(),
                with_image_rule(
                    store::resolve(&item_type, lead.lens, &definitions),
                    lead.image,
                    &definitions,
                ),
            );
        }
        for own_lens in rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.item_type == item_type)
            .filter_map(|(index, _)| options.row_lenses.get(index).copied())
            .filter(|name| *name != options.lens)
            .collect::<BTreeSet<_>>()
        {
            let mut own = with_image_rule(
                store::resolve(&item_type, own_lens, &definitions),
                options.image,
                &definitions,
            );
            if let Some(first) = options.first_entries {
                own.config.fields.truncate(first);
            }
            row_lens_by_type.insert((item_type.clone(), own_lens.to_string()), own);
        }
        let label = state
            .content_types()
            .get(&item_type)
            .map(|ct| ct.label.clone());
        by_type.insert(item_type, (definitions, resolved, label));
    }
    // A row's own lens ([`Options::row_lenses`]), when it names one other
    // than the listing's.
    let own_lens = |index: usize, item_type: &str| -> Option<&ResolvedLens> {
        let name = options.row_lenses.get(index)?;
        row_lens_by_type.get(&(item_type.to_string(), (*name).to_string()))
    };
    for row in &mut rows {
        if let Some((definitions, _, _)) = by_type.get(&row.item_type) {
            alias_conventional_fields(row, definitions);
        }
    }

    // The links to items, for every row at once: what follows reads plain
    // addresses.
    let mut named = BTreeSet::new();
    for row in &rows {
        if let Some((definitions, _, _)) = by_type.get(&row.item_type) {
            super::link_targets::named(&row.fields, definitions, &mut named);
        }
    }
    if !named.is_empty() {
        let links =
            super::link_targets::LinkTargets::load(state, viewer, &named, options.language).await;
        for row in &mut rows {
            if let Some((definitions, _, _)) = by_type.get(&row.item_type) {
                links.settle(&mut row.fields, definitions);
            }
        }
    }

    // The language its pictures are described in.
    let words = crate::routes::gather::query_language(state, options.language);
    // What the lenses in use draw, across every row.
    let mut support = Support {
        image_styles: state.image_styles().is_some(),
        ..Support::default()
    };
    let mut file_ids: Vec<Uuid> = options.also_files.to_vec();
    let mut term_ids: Vec<Uuid> = Vec::new();
    let mut trail = false;
    let mut link_sources: Vec<String> = Vec::new();
    let mut wanted = Vec::new();
    support.media = crate::content::media_load::PageMedia::on(options.stage_ids, words.clone());
    let mut media: Vec<Uuid> = Vec::new();
    let mut media_rows: Vec<Uuid> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some((definitions, resolved, _)) = by_type.get(&row.item_type) else {
            continue;
        };
        let resolved = match lead_by_type.get(&row.item_type) {
            Some(lead) if index < lead_rows => lead,
            _ => own_lens(index, &row.item_type).unwrap_or(resolved),
        };
        support
            .files
            .extend(row.files.iter().map(|(k, v)| (*k, v.clone())));
        for (name, look) in load::walked(resolved, &row.fields, definitions, options.every_value) {
            let Some(look) = look else { continue };
            let value = row.fields.get(&name);
            let is_media = definitions
                .iter()
                .any(|d| d.field_name == name && crate::content::media_field::is_media_field(d));
            if is_media {
                let ids = crate::content::file_refs::distinct_uuids(value);
                if row.media_read {
                    support.media.mark(ids);
                } else {
                    media.extend(ids);
                    media_rows.extend(row.id);
                }
            } else if FILE_LOOKS.contains(&look.as_str()) {
                file_ids.extend(crate::content::file_refs::file_field_values(value));
            }
            if CATEGORY_LOOKS.contains(&look.as_str()) {
                term_ids.extend(crate::content::file_refs::uuid_values(value));
                trail |= look == "category_trail";
            }
            if matches!(look.as_str(), "link" | "link_button" | "link_url") {
                link_sources.extend(
                    crate::content::field_value::form_values(value)
                        .into_iter()
                        .filter_map(|v| v.get("uri").and_then(Value::as_str))
                        .filter(|uri| uri.starts_with("/item/"))
                        .map(str::to_string),
                );
            }
        }
        wanted.extend(load::targets_of(resolved, &row.fields, definitions));
    }

    // The front page's lead photo may be a media item of its row's Media field.
    for row in &rows {
        let Some((definitions, _, _)) = by_type.get(&row.item_type) else {
            continue;
        };
        let own: Vec<Uuid> = crate::content::media_field::ids_in(&row.fields, definitions)
            .filter(|id| options.also_files.contains(id))
            .collect();
        if !own.is_empty() {
            file_ids.retain(|id| !own.contains(id));
            media.extend(own);
            media_rows.extend(row.id);
        }
    }

    // Files: one lookup for every file not already resolved, under the rule
    // `/files/{path}` serves a file by.
    let unresolved: Vec<Uuid> = {
        let mut seen = HashSet::new();
        file_ids
            .into_iter()
            .filter(|id| !support.files.contains_key(id) && seen.insert(*id))
            .collect()
    };
    if !unresolved.is_empty() {
        let storage = state.files().storage();
        match state
            .items()
            .servable_files_by_id(
                &unresolved,
                |uri| storage.public_url(uri),
                viewer,
                words.as_deref(),
            )
            .await
        {
            Ok(files) => support.files.extend(files),
            Err(e) => tracing::warn!(error = %e, "failed to resolve a listing's files"),
        }
    }

    // Media: one lookup for every row's, none when a gather read them.
    let Support {
        media: page, files, ..
    } = &mut support;
    page.read(state, viewer, media, &media_rows, files).await;

    // Category terms, their pages, and the hierarchy for a trail.
    if !term_ids.is_empty() {
        support.terms = load_terms(state, viewer, &term_ids, trail).await;
    }

    // Referenced items: a batch per depth, each access checked.
    if !wanted.is_empty() {
        load::load_targets(state, viewer, wanted, &mut support, options.language).await;
    }

    // Link aliases, one query.
    if !link_sources.is_empty() {
        support.link_aliases = crate::models::UrlAlias::canonical_aliases_for(
            state.db(),
            &link_sources,
            crate::models::stage::LIVE_STAGE_ID,
            options.language,
        )
        .await
        .unwrap_or_default();
    }
    support.field_kinds = state.field_kinds().clone();

    let context = Context {
        tenant: crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID),
        theme: state.theme().current_theme_name(),
        theme_settings: Some(state.theme().current_settings()),
        stage: options.stage_ids.first().copied(),
        heading_level: options.heading_level,
        now: chrono::Utc::now().timestamp(),
        image_sizes: options.image_sizes.cloned(),
        eager_first_image: false,
        card_link: options.card_link,
        every_value: options.every_value,
    };
    let theme = state.theme();
    let tera = theme.tera();
    let comments_enabled = state.comments_if_enabled().is_some();
    let mut listing = Listing {
        files: options
            .also_files
            .iter()
            .filter_map(|id| Some((*id, support.files.get(id)?.clone())))
            .collect(),
        ..Listing::default()
    };
    let mut eager_pending = options.eager_first_image;
    for (index, row) in rows.into_iter().enumerate() {
        let Some((definitions, resolved, type_label)) = by_type.get(&row.item_type) else {
            continue;
        };
        let resolved = match lead_by_type.get(&row.item_type) {
            Some(lead) if index < lead_rows => lead,
            _ => own_lens(index, &row.item_type).unwrap_or(resolved),
        };
        let comments = row.comments;
        // A row links to its thread by this count, so it has one only where
        // the item's page shows the thread (`routes::comment::render_thread`).
        let in_thread = comments.filter(|_| {
            comments_enabled
                && effective_mode(
                    row.comment_mode.as_deref(),
                    state.content_types().cached_comment_mode(&row.item_type),
                ) != CommentMode::Hidden
        });
        let mut meta = row.meta;
        if meta.type_label.is_none() {
            meta.type_label = type_label.clone();
        }
        let item = ItemData {
            id: row.id,
            item_type: row.item_type.clone(),
            title: row.title,
            fields: row.fields,
            definitions: definitions.clone(),
            meta,
        };
        // The page's first image is the first the rows draw: a row that
        // draws none passes the mark to the next.
        let first_context;
        let row_context = if eager_pending {
            first_context = Context {
                eager_first_image: true,
                ..context.clone()
            };
            &first_context
        } else {
            &context
        };
        let visibility = FieldVisibility::of_filtered(&item.fields);
        let input = DisplayInput {
            item: &item,
            lens: resolved,
            visibility: &visibility,
            locale: options.language,
            support: &support,
            context: row_context,
            path: TraversalPath::starting_at(item.id),
        };
        let mut tree = plan::plan_display(&input);
        eager_pending &= !tree.eager_image;
        draw::draw(&mut tree, theme);
        // Only a row template reads the log; a caller drawing none (a feed)
        // skips its formatting.
        let log = if options.templates {
            let category = item
                .id
                .and_then(|id| options.categories?.get(&id))
                .map(String::as_str);
            super::log::Log::of(&item.fields, item.meta.created, category)
        } else {
            super::log::Log::default()
        };
        let brief =
            (options.templates && options.brief).then(|| super::brief::Brief::of(&item, comments));
        for tag in &tree.cache_tags {
            crate::edge_cache::tags::record_tag(tag);
        }
        listing.behaviours.extend(tree.behaviours.iter().copied());
        listing.stylesheets.extend(tree.stylesheets.iter().cloned());
        let html = if options.templates {
            render_row(tera, &tree, &item, in_thread, &log, brief.as_ref())
        } else {
            String::new()
        };
        listing.rows.push(Drawn {
            id: item.id,
            tree,
            html,
            log,
        });
    }
    listing
}

/// The templates a row of `item_type` with `id` is drawn with through
/// `lens`, most specific first (`docs/design/display.md`, section 3).
pub fn lens_template_suggestions(lens: &str, item_type: &str, id: Option<Uuid>) -> Vec<String> {
    let mut out = Vec::new();
    if lens == lens::FULL {
        // In a list the item is not the page: its title is a linked heading
        // under the page's, not the page's own `h1`.
        out.push(format!("lens/full--in-list--{item_type}.html"));
        out.push("lens/full--in-list.html".to_string());
        return out;
    }
    if let Some(id) = id {
        out.push(format!("lens/{lens}--{item_type}--{id}.html"));
    }
    out.push(format!("lens/{lens}--{item_type}.html"));
    out.push(format!("lens/{lens}.html"));
    // A lens a site builder named draws with `summary`'s template until a
    // theme gives it its own.
    out.push(format!("lens/{}.html", lens::SUMMARY));
    out
}

/// One row through the first of its lens templates that the theme has.
/// Resolved against the theme's templates directly: a listing does not
/// spend a suggestion cache lookup per row.
pub(super) fn render_row(
    tera: &tera::Tera,
    tree: &DisplayTree,
    item: &ItemData,
    comments: Option<i64>,
    log: &super::log::Log,
    brief: Option<&super::brief::Brief>,
) -> String {
    let suggestions = lens_template_suggestions(&tree.lens.lens, &item.item_type, item.id);
    let Some(template) = suggestions
        .iter()
        .find(|name| tera.get_template(name).is_ok())
    else {
        tracing::warn!(lens = %tree.lens.lens, "no lens template; the row's fields are drawn bare");
        return bare_row(tree);
    };
    let mut context = tera::Context::new();
    context.insert("display", tree);
    context.insert(
        "item",
        &serde_json::json!({
            "id": item.id,
            "type": item.item_type,
            "title": item.title,
            "url": tree.lens.url,
            "created": item.meta.created,
            // The stored count of published comments, when the list loaded
            // it and the item's page shows its thread: already on the row,
            // so a link to the thread costs nothing.
            "comment_count": comments,
        }),
    );
    context.insert("author", &item.meta.author);
    context.insert("log", log);
    if let Some(brief) = brief {
        context.insert("brief", brief);
    }
    match tera.render(template, &context) {
        Ok(html) => html,
        Err(e) => {
            tracing::warn!(template = %template, error = ?e, "lens template failed; the row's fields are drawn bare");
            bare_row(tree)
        }
    }
}

/// A row without a template that draws it: its lens's drawn fields in
/// order, each already escaped or sanitized by its look, in the lens's
/// article, so the row is never left out of the list.
fn bare_row(tree: &DisplayTree) -> String {
    let lens = &tree.lens;
    let fields: String = lens.fields().map(|f| f.html.as_str()).collect();
    format!(
        "<article class=\"lens lens--{} lens--{}--{}\">{fields}</article>",
        crate::routes::helpers::html_escape(&lens.lens),
        crate::routes::helpers::html_escape(&lens.lens),
        crate::routes::helpers::html_escape(&lens.item_type),
    )
}

/// The category terms `ids` name that `viewer` may read: through the tag
/// model (tenant scoped), each category through the owned vocabulary read
/// rule (B189) once, their pages through the gather routes that map their
/// categories and, for a trail, their ancestors in one recursive query. The
/// rule and the queries are the item page's (`ItemService::referenced_tags`).
/// An id that names no readable term is absent.
pub async fn load_terms(
    state: &AppState,
    viewer: &UserContext,
    ids: &[Uuid],
    trail: bool,
) -> HashMap<Uuid, Term> {
    let unique: Vec<Uuid> = {
        let mut seen = HashSet::new();
        ids.iter().copied().filter(|id| seen.insert(*id)).collect()
    };
    let tags = match crate::models::Tag::find_by_ids(state.db(), &unique).await {
        Ok(tags) => tags,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read category terms");
            return HashMap::new();
        }
    };
    // Every vocabulary's owner decided at once (one decision per distinct
    // owner, never per row or per vocabulary), each category read from the
    // category cache.
    let tags = match crate::content::owned_vocabulary::visible_terms(state, viewer, tags, |t| {
        t.category_id.as_str()
    })
    .await
    {
        Ok(tags) => tags,
        Err(e) => {
            tracing::warn!(error = %e, "failed to decide category term access");
            return HashMap::new();
        }
    };
    let readable: HashSet<&str> = tags.iter().map(|t| t.category_id.as_str()).collect();
    let ancestors = if trail {
        let found: Vec<Uuid> = tags.iter().map(|t| t.id).collect();
        crate::models::Tag::get_ancestors_of(state.db(), &found)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "failed to read category hierarchy");
                HashMap::new()
            })
    } else {
        HashMap::new()
    };
    let gather = state.gather();
    let url = |tag: &crate::models::Tag| {
        tag.slug
            .as_deref()
            .and_then(|slug| gather.tag_url(&tag.category_id, slug))
    };
    tags.iter()
        .map(|tag| {
            // Root first: the deepest ancestor, down to the term itself.
            let mut above: Vec<&crate::models::TagWithDepth> = ancestors
                .get(&tag.id)
                .map(|list| list.iter().collect())
                .unwrap_or_default();
            above.sort_by_key(|a| std::cmp::Reverse(a.depth));
            let trail = above
                .iter()
                .map(|a| &a.tag)
                .filter(|a| readable.contains(a.category_id.as_str()))
                .chain(std::iter::once(tag))
                .map(|t| TrailStep {
                    label: t.label.clone(),
                    url: url(t),
                })
                .collect();
            (
                tag.id,
                Term {
                    label: tag.label.clone(),
                    url: url(tag),
                    trail,
                },
            )
        })
        .collect()
}
