//! Load what [`super::plan_display`] reads, plan, and draw: the item page's
//! one way to show an item's fields.
//!
//! Loading is the only part that touches the database: the files and
//! referenced items the fields name (resolved by the caller, in a fixed
//! number of statements), the items and aliases Link fields name
//! (`display::link_targets`), and the
//! page builder fields, which run their gathers. The plan is then a pure
//! function of what was loaded, and drawing fills in each node's markup.
//!
//! Every referenced item reaches the plan's input only after the viewer's
//! item access allowed viewing it (`ItemService::filter_viewable`), with its
//! fields cut by its own field access filter, on every path: a target the
//! viewer may not view contributes nothing, not even its label.

use serde_json::Value;
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use super::lens::ResolvedLens;
use super::plan::{
    Context, DisplayInput, FieldVisibility, ItemData, MAX_DEPTH, Support, TraversalPath,
};
use super::tree::DisplayTree;
use super::{draw, looks, plan, store};
use crate::routes::item::PageResolution;
use crate::state::AppState;
use crate::tap::UserContext;

/// An item's display, drawn.
#[derive(Debug, Clone)]
pub struct Rendered {
    /// The planned and drawn tree.
    pub tree: DisplayTree,
    /// The stylesheets its page builder fields' components declared, for
    /// the page head.
    pub stylesheets: Vec<String>,
    /// The ES modules its page builder fields' components and gather
    /// references need.
    pub scripts: Vec<String>,
    /// The first page builder field's root values (`page_root`), `None`
    /// when the item has none.
    pub page_root: Option<Value>,
}

/// What to draw: one item, already cut by its field access filter.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The item's id, `None` for an unsaved item (the form preview).
    pub id: Option<Uuid>,
    /// The item's type.
    pub item_type: &'a str,
    /// The item's title.
    pub title: &'a str,
    /// Its fields, after its field access filter.
    pub fields: &'a Value,
    /// Its type's field definitions.
    pub definitions: &'a [FieldDefinition],
    /// The lens (`full` on the item page).
    pub lens: &'a str,
    /// The language the page is drawn in.
    pub language: &'a str,
    /// The stage the item is read from.
    pub stage: Option<Uuid>,
    /// When the item was created, Unix seconds, for the `created` pseudo
    /// field; `None` for an unsaved item.
    pub created: Option<i64>,
    /// When the shown revision was saved, Unix seconds, for `changed`.
    pub changed: Option<i64>,
    /// How its live page builder blocks are drawn: with forms that work, on
    /// the page a visitor looks at, or switched off.
    pub live: crate::routes::live_blocks::LiveMode<'a>,
}

/// The field names of `fields` drawn by `resolved`, in the order the plan
/// walks them, with the look each is drawn with (`None`: no look draws
/// it). `every_value` as [`Context::every_value`].
pub(crate) fn walked<'a>(
    resolved: &'a ResolvedLens,
    fields: &'a Value,
    definitions: &'a [FieldDefinition],
    every_value: bool,
) -> Vec<(String, Option<String>)> {
    let mut names: Vec<(String, Option<String>)> = resolved
        .config
        .fields
        .iter()
        .map(|f| (f.field.clone(), f.look.clone()))
        .collect();
    if resolved.generated
        && let Some(obj) = fields.as_object()
    {
        names.extend(
            obj.keys()
                .filter(|k| !definitions.iter().any(|d| &d.field_name == *k))
                .map(|k| (k.clone(), None)),
        );
    }
    names
        .into_iter()
        .filter(|(name, _)| !plan::is_text_format_key(definitions, name))
        .filter_map(|(name, look)| {
            let value = fields.get(&name)?;
            let field_type = definitions
                .iter()
                .find(|d| d.field_name == name)
                .map(|d| &d.field_type);
            let look = look.or_else(|| match field_type {
                Some(t) if resolved.lens != super::lens::FULL => {
                    Some(looks::default_look(&resolved.lens, t).to_string())
                }
                _ if every_value => {
                    looks::look_for_every_value(field_type, value).map(String::from)
                }
                _ => looks::look_for_value(field_type, value).map(String::from),
            });
            Some((name, look))
        })
        .collect()
}

/// Load, plan and draw `request` for `viewer`. `page` is what the item's
/// File and RecordReference fields point at that the viewer may see
/// ([`crate::routes::item::resolve_page`]).
pub(crate) async fn render(
    state: &AppState,
    viewer: &UserContext,
    request: Request<'_>,
    page: &PageResolution,
) -> Rendered {
    // The links to items first: everything below reads plain addresses.
    let settled = super::link_targets::settled(
        state,
        viewer,
        request.fields,
        request.definitions,
        request.language,
    )
    .await;
    let request = Request {
        fields: settled.as_ref().unwrap_or(request.fields),
        ..request
    };
    let resolved = store::resolve(request.item_type, request.lens, request.definitions);
    let walk = walked(&resolved, request.fields, request.definitions, false);
    let visibility = FieldVisibility::of_filtered(request.fields);

    let mut support = Support {
        files: page.files.clone(),
        references: page.references.clone(),
        field_kinds: state.field_kinds().clone(),
        image_styles: state.image_styles().is_some(),
        media: page.media.clone(),
        ..Support::default()
    };

    // What the plugins' render taps answer for the plugin kind values, one call
    // per involved plugin.
    if request
        .definitions
        .iter()
        .any(|d| matches!(d.field_type, FieldType::Plugin { .. }))
    {
        support.plugin_html = state
            .items()
            .render_plugin_fields(request.fields, request.definitions)
            .await;
    }

    // Every `/item/<uuid>` a Link field names, resolved to its Live alias in
    // one query, so a page with several links is not one round trip each.
    let link_sources: Vec<String> = request
        .definitions
        .iter()
        .filter(|f| matches!(f.field_type, FieldType::Link))
        .filter_map(|f| request.fields.get(&f.field_name))
        .flat_map(|v| crate::content::field_value::form_values(Some(v)))
        .filter_map(|v| v.get("uri").and_then(Value::as_str))
        .filter(|uri| uri.starts_with("/item/"))
        .map(str::to_string)
        .collect();
    if !link_sources.is_empty() {
        support.link_aliases = crate::models::UrlAlias::canonical_aliases_for(
            state.db(),
            &link_sources,
            crate::models::stage::LIVE_STAGE_ID,
            request.language,
        )
        .await
        .unwrap_or_default();
    }

    // Page builder fields run their gathers and call the plugins that draw
    // their live blocks, so they are drawn here, in the order the plan walks
    // them; the first one's root values are the page's.
    let mut stylesheets: Vec<String> = Vec::new();
    let mut scripts: Vec<String> = Vec::new();
    let mut page_root: Option<Value> = None;
    // The item is named in the log line of a component that cannot be drawn
    // (RENDERING_ITEM), and the span names it and the field.
    let span = |name: &str| tracing::info_span!("page_builder_field", item_id = ?request.id, field = %name);
    let unreadable = |name: &str, e: &anyhow::Error| {
        tracing::warn!(field = %name, error = %e, "failed to render page builder field");
    };
    let mut prepared = Vec::new();
    for (name, look) in &walk {
        if look.as_deref() != Some("page_builder") || !visibility.allows(name) {
            continue;
        }
        let Some(value) = request.fields.get(name) else {
            continue;
        };
        match crate::content::page_builder::RENDERING_ITEM
            .scope(
                request.id,
                tracing::Instrument::instrument(
                    crate::routes::helpers::prepare_page_builder_field(
                        state,
                        viewer,
                        value,
                        crate::routes::helpers::PageItem {
                            id: request.id,
                            fields: Some(request.fields),
                        },
                    ),
                    span(name),
                ),
            )
            .await
        {
            Ok(page) => prepared.push((name, page)),
            Err(e) => unreadable(name, &e),
        }
    }
    // Every field's live blocks together, so each plugin is called once.
    if !prepared.is_empty() {
        let mut sources: Vec<_> = prepared
            .iter_mut()
            .map(|(_, page)| crate::routes::live_blocks::LiveSource {
                page: &page.page,
                references: &mut page.references,
            })
            .collect();
        crate::routes::live_blocks::draw(
            state,
            viewer,
            request.language,
            request.id,
            request.live,
            &mut sources,
        )
        .await;
    }
    for (name, page) in &prepared {
        let rendered = crate::content::page_builder::RENDERING_ITEM.sync_scope(request.id, || {
            span(name)
                .in_scope(|| crate::routes::helpers::draw_page_builder_field(state, viewer, page))
        });
        match rendered {
            Ok(rendered) => {
                support.page_heading |= rendered.has_page_heading;
                support.page_builder.insert(name.to_string(), rendered.html);
                for sheet in rendered.stylesheets {
                    if !stylesheets.contains(&sheet) {
                        stylesheets.push(sheet);
                    }
                }
                for script in rendered.scripts {
                    if !scripts.contains(&script) {
                        scripts.push(script);
                    }
                }
                if page_root.is_none() {
                    page_root = Some(Value::Object(rendered.root));
                }
            }
            Err(e) => unreadable(name, &e),
        }
    }

    // The category terms a category look draws, when the lens has one:
    // one batch, each vocabulary through the viewer's read rule.
    let mut term_ids: Vec<Uuid> = Vec::new();
    let mut trail = false;
    for (name, look) in &walk {
        let Some(look) = look.as_deref().filter(|l| l.starts_with("category_")) else {
            continue;
        };
        if !visibility.allows(name) {
            continue;
        }
        trail |= look == "category_trail";
        term_ids.extend(crate::content::file_refs::uuid_values(
            request.fields.get(name),
        ));
    }
    if !term_ids.is_empty() {
        support.terms = super::listing::load_terms(state, viewer, &term_ids, trail).await;
    }

    // Items drawn through a reference look: loaded only when the lens in use
    // has one, a batch per depth, each access checked before it is kept.
    let wanted = targets_of(&resolved, request.fields, request.definitions);
    load_targets(state, viewer, wanted, &mut support, request.language).await;

    let item = ItemData {
        id: request.id,
        item_type: request.item_type.to_string(),
        title: request.title.to_string(),
        fields: request.fields.clone(),
        definitions: request.definitions.to_vec(),
        meta: super::plan::ItemMeta {
            created: request.created,
            changed: request.changed,
            ..super::plan::ItemMeta::default()
        },
    };
    let context = Context {
        tenant: crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID),
        theme: state.theme().current_theme_name(),
        theme_settings: Some(state.theme().current_settings()),
        stage: request.stage,
        heading_level: 1,
        now: chrono::Utc::now().timestamp(),
        image_sizes: None,
        card_link: false,
        eager_first_image: false,
        every_value: false,
    };
    let input = DisplayInput {
        item: &item,
        lens: &resolved,
        visibility: &visibility,
        locale: request.language,
        support: &support,
        context: &context,
        path: TraversalPath::starting_at(request.id),
    };
    let mut tree = plan::plan_display(&input);
    draw::draw(&mut tree, state.theme());
    for tag in &tree.cache_tags {
        crate::edge_cache::tags::record_tag(tag);
    }
    Rendered {
        tree,
        stylesheets,
        scripts,
        page_root,
    }
}

/// One item a reference look points at: its id, the lens it is drawn with,
/// and whether it is drawn through that lens (`reference_lens`), so its own
/// references are wanted too, or only as its linked label
/// (`reference_label`), which needs its title and nothing below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub id: Uuid,
    pub lens: String,
    pub through_lens: bool,
}

/// The items the reference looks of `resolved` point at in `fields`, in the
/// order walked.
pub(crate) fn targets_of(
    resolved: &ResolvedLens,
    fields: &Value,
    definitions: &[FieldDefinition],
) -> Vec<Wanted> {
    let mut wanted = Vec::new();
    for (name, look) in walked(resolved, fields, definitions, false) {
        let through_lens = match look.as_deref() {
            Some("reference_lens") => true,
            Some("reference_label" | "reference_id" | "reference_chips") => false,
            _ => continue,
        };
        let lens = resolved
            .config
            .fields
            .iter()
            .find(|f| f.field == name)
            .and_then(|e| e.settings.get("lens"))
            .and_then(Value::as_str)
            .unwrap_or(super::lens::FULL)
            .to_string();
        for id in crate::content::file_refs::uuid_values(fields.get(&name)) {
            wanted.push(Wanted {
                id,
                lens: lens.clone(),
                through_lens,
            });
        }
    }
    wanted
}

/// Load the items the reference looks of `resolved` (and, below them, of the
/// lenses those items are drawn with) point at, a batch per depth, to the
/// depth the plan can reach, each access checked before it is kept. An item
/// shown only as its linked label is loaded for its title and nothing below
/// it is. The files of the items drawn through a lens that the page has not
/// resolved yet are resolved in one more lookup, under the rule
/// `/files/{path}` applies, and their media in another, and so are the category
/// terms they show, under the rule the page's own are. Nothing is loaded when no
/// reference look is in use, which is the generated default's case.
pub(crate) async fn load_targets(
    state: &AppState,
    viewer: &UserContext,
    mut wanted: Vec<Wanted>,
    support: &mut Support,
    language: &str,
) {
    let mut drawn: Vec<Uuid> = Vec::new();
    let mut term_ids: Vec<Uuid> = Vec::new();
    let mut trail = false;
    for _depth in 0..=MAX_DEPTH {
        let ids: Vec<Uuid> = wanted
            .iter()
            .map(|w| w.id)
            .filter(|id| !support.items.contains_key(id))
            .collect();
        if ids.is_empty() {
            break;
        }
        let loaded = match state.items().load_many(&ids).await {
            Ok(items) => state.items().filter_viewable(items, viewer, "view").await,
            Err(e) => {
                tracing::warn!(error = %e, "failed to load referenced items");
                break;
            }
        };
        let mut next: Vec<Wanted> = Vec::new();
        for item in loaded {
            let definitions = state
                .content_types()
                .get(&item.item_type)
                .map(|ct| ct.fields.clone())
                .unwrap_or_default();
            // Drawn through a lens if any reference to it draws it so.
            let through = wanted.iter().find(|w| w.id == item.id && w.through_lens);
            if let Some(w) = through {
                let nested = support
                    .lenses
                    .entry((item.item_type.clone(), w.lens.clone()))
                    .or_insert_with(|| store::resolve(&item.item_type, &w.lens, &definitions))
                    .clone();
                next.extend(targets_of(&nested, &item.fields, &definitions));
                let comment = item.kind == crate::content::kind::COMMENT_CODE;
                for (name, look) in walked(&nested, &item.fields, &definitions, comment) {
                    let look = look.as_deref().unwrap_or_default();
                    if super::listing::CATEGORY_LOOKS.contains(&look) {
                        trail |= look == "category_trail";
                        let value = item.fields.get(&name);
                        term_ids.extend(crate::content::file_refs::uuid_values(value));
                    }
                }
                drawn.push(item.id);
            }
            crate::edge_cache::tags::record_item(item.id);
            support.items.insert(
                item.id,
                ItemData {
                    id: Some(item.id),
                    item_type: item.item_type.clone(),
                    title: item.title.clone(),
                    fields: item.fields.clone(),
                    definitions,
                    meta: super::plan::ItemMeta {
                        created: Some(item.created),
                        changed: Some(item.changed),
                        // Only content has a page to link to.
                        url: (item.kind != crate::content::kind::CONTENT_CODE).then(String::new),
                        comment: item.kind == crate::content::kind::COMMENT_CODE,
                        ..super::plan::ItemMeta::default()
                    },
                },
            );
        }
        wanted = next;
    }

    // The terms they show that the page has not, or, for a trail, has without what
    // is above them, in one batch for all of them.
    term_ids.retain(|id| match support.terms.get(id) {
        Some(term) => trail && term.trail.len() < 2,
        None => true,
    });
    if !term_ids.is_empty() {
        let terms = super::listing::load_terms(state, viewer, &term_ids, trail).await;
        support.terms.extend(terms);
    }

    // The items their own links name, in one batch for all of them.
    let mut named = std::collections::BTreeSet::new();
    for item in drawn.iter().filter_map(|id| support.items.get(id)) {
        super::link_targets::named(&item.fields, &item.definitions, &mut named);
    }
    if !named.is_empty() {
        let links = super::link_targets::LinkTargets::load(state, viewer, &named, language).await;
        for id in &drawn {
            if let Some(item) = support.items.get_mut(id) {
                let ItemData {
                    fields,
                    definitions,
                    ..
                } = item;
                links.settle(fields, definitions);
            }
        }
    }

    // The files the items drawn through a lens show, not yet resolved.
    let file_ids: Vec<Uuid> = drawn
        .iter()
        .filter_map(|id| support.items.get(id))
        .flat_map(|item| {
            item.definitions
                .iter()
                .filter(|d| crate::content::file_refs::is_file_field(d))
                .flat_map(|d| {
                    crate::content::file_refs::file_field_values(item.fields.get(&d.field_name))
                })
                .collect::<Vec<_>>()
        })
        .filter(|id| !support.files.contains_key(id))
        .collect();
    if !file_ids.is_empty() {
        let storage = state.files().storage();
        let words = crate::routes::gather::query_language(state, language);
        match state
            .items()
            .servable_files_by_id(
                &file_ids,
                |uri| storage.public_url(uri),
                viewer,
                words.as_deref(),
            )
            .await
        {
            Ok(files) => support.files.extend(files),
            Err(e) => tracing::warn!(error = %e, "failed to resolve referenced items' files"),
        }
    }

    // Their media, those the page has not read yet.
    let media: Vec<Uuid> = drawn
        .iter()
        .filter_map(|id| support.items.get(id))
        .flat_map(|item| crate::content::media_field::ids_in(&item.fields, &item.definitions))
        .collect();
    let Support {
        media: page, files, ..
    } = support;
    page.read(state, viewer, media, &drawn, files).await;
}
