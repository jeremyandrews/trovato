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
    Context, DisplayInput, FieldVisibility, ItemData, ItemMeta, Support, Term, TraversalPath,
    TrailStep,
};
use super::tree::DisplayTree;
use super::{draw, load, plan, store};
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
}

impl Row {
    /// A row from a gather's result row: `id`, `type` (else `item_type`),
    /// `title`, `fields` (already cut by the gather's field access pass),
    /// `url`, `created`, `changed`, `author` and `files`, as the gather
    /// service resolved them. A row whose gather projected fields one by one
    /// has its `field_*` keys as its fields.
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
                    .filter(|(k, _)| k.starts_with("field_"))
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
                let id = f.get("id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok())?;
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
            },
            files,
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
        }
    }
}

/// The looks that draw an image.
const IMAGE_LOOKS: &[&str] = &["image", "image_background", "image_url", "image_carousel", "image_gallery"];

/// `resolved` under the theme's list image rule.
fn with_image_rule(mut resolved: ResolvedLens, image: Option<bool>, definitions: &[FieldDefinition]) -> ResolvedLens {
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
}

/// Every row drawn, in order, and the behaviours they need.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// The rows.
    pub rows: Vec<Drawn>,
    /// The kernel behaviours the rows' looks need, for the page head.
    pub behaviours: BTreeSet<Behaviour>,
}

impl Listing {
    /// The module addresses the page attaches.
    pub fn scripts(&self) -> Vec<String> {
        super::behaviour::scripts(&self.behaviours)
    }
}

/// The looks that show files.
const FILE_LOOKS: &[&str] = &[
    "file_link",
    "file_table",
    "media_player",
    "image",
    "image_background",
    "image_url",
    "image_carousel",
    "image_gallery",
];

/// The looks that show category terms.
const CATEGORY_LOOKS: &[&str] = &["category_label", "category_link", "category_chip", "category_trail"];

/// The type's field definitions as a listing draws them: its own, and, when
/// it declares no body but a row stores one under a body name (BL-21: a
/// type registered without its fields), that body as a long text field, and
/// likewise a summary as a text field, so a teaser never loses the text a
/// row holds.
fn definitions_for(state: &AppState, item_type: &str, rows: &[&Row]) -> Vec<FieldDefinition> {
    let mut definitions = state
        .content_types()
        .get(item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    if lens::body_field(&definitions).is_none()
        && let Some(name) = lens::BODY_FIELD_NAMES
            .iter()
            .find(|name| rows.iter().any(|r| r.fields.get(**name).is_some()))
    {
        definitions.push(FieldDefinition::new(*name, FieldType::TextLong).label("Body"));
    }
    // A hand written teaser the rows store under a summary field's name,
    // though the type declares none: the teaser reads it, as feeds did.
    if lens::summary_field(&definitions).is_none()
        && let Some(name) = lens::SUMMARY_FIELD_NAMES
            .iter()
            .find(|name| rows.iter().any(|r| r.fields.get(**name).is_some()))
    {
        definitions.push(FieldDefinition::new(*name, FieldType::Text { max_length: None }).label("Summary"));
    }
    definitions
}

/// Draw `rows` through `options.lens` for `viewer`: the supporting data in
/// batches, then each row planned and drawn.
pub async fn render(
    state: &AppState,
    viewer: &UserContext,
    rows: Vec<Row>,
    options: Options<'_>,
) -> Listing {
    if rows.is_empty() {
        return Listing::default();
    }
    // Each type's definitions and lens, once.
    let mut by_type: HashMap<String, (Vec<FieldDefinition>, ResolvedLens, Option<String>)> =
        HashMap::new();
    for item_type in rows.iter().map(|r| r.item_type.clone()).collect::<BTreeSet<_>>() {
        let of_type: Vec<&Row> = rows.iter().filter(|r| r.item_type == item_type).collect();
        let definitions = definitions_for(state, &item_type, &of_type);
        let resolved = with_image_rule(
            store::resolve(&item_type, options.lens, &definitions),
            options.image,
            &definitions,
        );
        let label = state.content_types().get(&item_type).map(|ct| ct.label.clone());
        by_type.insert(item_type, (definitions, resolved, label));
    }

    // What the lenses in use draw, across every row.
    let mut support = Support::default();
    let mut file_ids: Vec<Uuid> = Vec::new();
    let mut term_ids: Vec<Uuid> = Vec::new();
    let mut trail = false;
    let mut link_sources: Vec<String> = Vec::new();
    let mut wanted = Vec::new();
    for row in &rows {
        let Some((definitions, resolved, _)) = by_type.get(&row.item_type) else {
            continue;
        };
        support.files.extend(row.files.iter().map(|(k, v)| (*k, v.clone())));
        for (name, look) in load::walked(resolved, &row.fields, definitions) {
            let Some(look) = look else { continue };
            let value = row.fields.get(&name);
            if FILE_LOOKS.contains(&look.as_str()) {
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
            .servable_files_by_id(&unresolved, |uri| storage.public_url(uri), viewer)
            .await
        {
            Ok(files) => support.files.extend(files),
            Err(e) => tracing::warn!(error = %e, "failed to resolve a listing's files"),
        }
    }

    // Referenced items: a batch per depth, each access checked.
    if !wanted.is_empty() {
        load::load_targets(state, viewer, wanted, &mut support).await;
    }

    // Category terms, their pages, and the hierarchy for a trail.
    if !term_ids.is_empty() {
        support.terms = load_terms(state, &term_ids, trail, options).await;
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
    };
    let theme = state.theme();
    let tera = theme.tera();
    let mut listing = Listing::default();
    for row in rows {
        let Some((definitions, resolved, type_label)) = by_type.get(&row.item_type) else {
            continue;
        };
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
        let visibility = FieldVisibility::of_filtered(&item.fields);
        let input = DisplayInput {
            item: &item,
            lens: resolved,
            visibility: &visibility,
            locale: options.language,
            support: &support,
            context: &context,
            path: TraversalPath::starting_at(item.id),
        };
        let mut tree = plan::plan_display(&input);
        draw::draw(&mut tree, theme);
        for tag in &tree.cache_tags {
            crate::edge_cache::tags::record_tag(tag);
        }
        listing.behaviours.extend(tree.behaviours.iter().copied());
        let html = if options.templates {
            render_row(tera, &tree, &item)
        } else {
            String::new()
        };
        listing.rows.push(Drawn {
            id: item.id,
            tree,
            html,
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
fn render_row(tera: &tera::Tera, tree: &DisplayTree, item: &ItemData) -> String {
    let suggestions = lens_template_suggestions(&tree.lens.lens, &item.item_type, item.id);
    let Some(template) = suggestions
        .iter()
        .find(|name| tera.get_template(name).is_ok())
    else {
        tracing::warn!(lens = %tree.lens.lens, "no lens template; the row's fields are drawn bare");
        return String::new();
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
        }),
    );
    match tera.render(template, &context) {
        Ok(html) => html,
        Err(e) => {
            tracing::warn!(template = %template, error = ?e, "lens template failed; the row is left out");
            String::new()
        }
    }
}

/// The category terms `ids` name: labels in one query, their pages through
/// the gather routes that map their categories, and, for a trail, their
/// ancestors in one recursive query.
async fn load_terms(
    state: &AppState,
    ids: &[Uuid],
    trail: bool,
    options: Options<'_>,
) -> HashMap<Uuid, Term> {
    let unique: Vec<Uuid> = {
        let mut seen = HashSet::new();
        ids.iter().copied().filter(|id| seen.insert(*id)).collect()
    };
    // Every term and, for a trail, every ancestor: (term, ancestor, depth).
    let ancestry: Vec<(Uuid, Uuid, i32)> = if trail {
        sqlx::query_as(
            "WITH RECURSIVE up(term, tag, depth) AS ( \
                 SELECT id, id, 0 FROM category_tag WHERE id = ANY($1) \
               UNION ALL \
                 SELECT up.term, h.parent_id, up.depth + 1 \
                 FROM up JOIN category_tag_hierarchy h ON h.tag_id = up.tag \
                 WHERE h.parent_id IS NOT NULL AND up.depth < 20 \
             ) SELECT term, tag, depth FROM up",
        )
        .bind(&unique)
        .fetch_all(state.db())
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to read category hierarchy");
            Vec::new()
        })
    } else {
        unique.iter().map(|id| (*id, *id, 0)).collect()
    };
    let all: Vec<Uuid> = {
        let mut seen = HashSet::new();
        ancestry
            .iter()
            .map(|(_, tag, _)| *tag)
            .filter(|id| seen.insert(*id))
            .collect()
    };
    let labels: HashMap<Uuid, String> =
        match sqlx::query_as::<_, (Uuid, String)>("SELECT id, label FROM category_tag WHERE id = ANY($1)")
            .bind(&all)
            .fetch_all(state.db())
            .await
        {
            Ok(rows) => rows.into_iter().collect(),
            Err(e) => {
                tracing::warn!(error = %e, "failed to read category terms");
                HashMap::new()
            }
        };
    let urls = state
        .gather()
        .term_urls(&all, options.stage_ids, options.language)
        .await;
    unique
        .iter()
        .filter_map(|id| {
            let label = labels.get(id)?.clone();
            let mut steps: Vec<&(Uuid, Uuid, i32)> =
                ancestry.iter().filter(|(term, _, _)| term == id).collect();
            // Root first: the deepest ancestor, down to the term itself.
            steps.sort_by(|a, b| b.2.cmp(&a.2));
            let trail = steps
                .iter()
                .filter_map(|(_, tag, _)| {
                    Some(TrailStep {
                        label: labels.get(tag)?.clone(),
                        url: urls.get(tag).cloned(),
                    })
                })
                .collect();
            Some((
                *id,
                Term {
                    label,
                    url: urls.get(id).cloned(),
                    trail,
                },
            ))
        })
        .collect()
}
