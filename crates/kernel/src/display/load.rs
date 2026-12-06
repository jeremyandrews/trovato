//! Load what [`super::plan_display`] reads, plan, and draw: the item page's
//! one way to show an item's fields.
//!
//! Loading is the only part that touches the database: the files and
//! referenced items the fields name (resolved by the caller, in a fixed
//! number of statements), the aliases of the items Link fields name, and the
//! page builder fields, which run their gathers. The plan is then a pure
//! function of what was loaded, and drawing fills in each node's markup.
//!
//! Every referenced item reaches the plan's input only after the viewer's
//! item access allowed viewing it (`ItemService::filter_viewable`), with its
//! fields cut by its own field access filter, on every path: a target the
//! viewer may not view contributes nothing, not even its label.

use std::collections::HashMap;

use serde_json::Value;
use sha2::{Digest, Sha256};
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
}

/// The field names of `fields` drawn by `resolved`, in the order the plan
/// walks them, with the look each is drawn with (`None`: no look draws
/// it).
fn walked<'a>(
    resolved: &'a ResolvedLens,
    fields: &'a Value,
    definitions: &'a [FieldDefinition],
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
            let look = look.or_else(|| looks::look_for_value(field_type, value).map(String::from));
            Some((name, look))
        })
        .collect()
}

/// The theme settings' version: a short hash of the resolved settings.
fn settings_version(state: &AppState) -> String {
    let settings = serde_json::to_string(&*state.theme().current_settings()).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(settings.as_bytes());
    hex::encode(&hasher.finalize()[..8])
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
    let resolved = store::resolve(request.item_type, request.lens, request.definitions);
    let walk = walked(&resolved, request.fields, request.definitions);
    let visibility = FieldVisibility::of_filtered(request.fields);

    let mut support = Support {
        files: page.files.clone(),
        references: page.references.clone(),
        ..Support::default()
    };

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

    // Page builder fields run their gathers, so they are drawn here, in the
    // order the plan walks them; the first one's root values are the page's.
    let mut stylesheets: Vec<String> = Vec::new();
    let mut page_root: Option<Value> = None;
    for (name, look) in &walk {
        if look.as_deref() != Some("page_builder") || !visibility.allows(name) {
            continue;
        }
        let Some(value) = request.fields.get(name) else {
            continue;
        };
        match crate::routes::helpers::render_page_builder_field(state, viewer, value).await {
            Ok(rendered) => {
                support.page_builder.insert(name.clone(), rendered.html);
                for sheet in rendered.stylesheets {
                    if !stylesheets.contains(&sheet) {
                        stylesheets.push(sheet);
                    }
                }
                if page_root.is_none() {
                    page_root = Some(Value::Object(rendered.root));
                }
            }
            Err(e) => {
                tracing::warn!(field = %name, error = %e, "failed to render page builder field");
            }
        }
    }

    // Items drawn through a reference look: loaded only when the lens in use
    // has one, a batch per depth, each access checked before it is kept.
    load_targets(state, viewer, &resolved, request, &walk, &mut support).await;

    let item = ItemData {
        id: request.id,
        item_type: request.item_type.to_string(),
        title: request.title.to_string(),
        fields: request.fields.clone(),
        definitions: request.definitions.to_vec(),
    };
    let context = Context {
        tenant: crate::tenant_scope::tenant()
            .unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID),
        theme: state.theme().current_theme_name(),
        theme_settings_version: settings_version(state),
        stage: request.stage,
        heading_level: 1,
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
        page_root,
    }
}

/// Load the items the reference looks of `resolved` (and, below them, of the
/// lenses those items are drawn with) point at, a batch per depth, to the
/// depth the plan can reach. Nothing is loaded when no reference look is in
/// use, which is the generated default's case.
async fn load_targets(
    state: &AppState,
    viewer: &UserContext,
    resolved: &ResolvedLens,
    request: Request<'_>,
    walk: &[(String, Option<String>)],
    support: &mut Support,
) {
    // (field value, lens the targets are drawn with) of this level.
    let mut wanted: Vec<(Uuid, String)> = Vec::new();
    let lens_of = |settings: Option<&serde_json::Map<String, Value>>| {
        settings
            .and_then(|s| s.get("lens"))
            .and_then(Value::as_str)
            .unwrap_or(super::lens::FULL)
            .to_string()
    };
    for (name, look) in walk {
        if !matches!(look.as_deref(), Some("reference_lens" | "reference_label")) {
            continue;
        }
        let entry = resolved.config.fields.iter().find(|f| &f.field == name);
        let lens = lens_of(entry.map(|e| &e.settings));
        for id in crate::content::file_refs::uuid_values(request.fields.get(name)) {
            wanted.push((id, lens.clone()));
        }
    }

    for _depth in 0..=MAX_DEPTH {
        let ids: Vec<Uuid> = wanted
            .iter()
            .map(|(id, _)| *id)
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
        let lens_for: HashMap<Uuid, String> = wanted.iter().cloned().collect();
        let mut next: Vec<(Uuid, String)> = Vec::new();
        for item in loaded {
            let definitions = state
                .content_types()
                .get(&item.item_type)
                .map(|ct| ct.fields.clone())
                .unwrap_or_default();
            let lens = lens_for
                .get(&item.id)
                .cloned()
                .unwrap_or_else(|| super::lens::FULL.to_string());
            let nested = support
                .lenses
                .entry((item.item_type.clone(), lens.clone()))
                .or_insert_with(|| store::resolve(&item.item_type, &lens, &definitions))
                .clone();
            for (name, look) in walked(&nested, &item.fields, &definitions) {
                if !matches!(look.as_deref(), Some("reference_lens" | "reference_label")) {
                    continue;
                }
                let entry = nested.config.fields.iter().find(|f| f.field == name);
                let target_lens = lens_of(entry.map(|e| &e.settings));
                for id in crate::content::file_refs::uuid_values(item.fields.get(&name)) {
                    next.push((id, target_lens.clone()));
                }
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
                },
            );
        }
        wanted = next;
    }
}
