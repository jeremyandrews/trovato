//! The item form, built and processed through the one forms pipeline.
//!
//! `/admin/content/add/{type}`, `/admin/content/{id}/edit`, `/item/add/{type}`
//! and `/item/{id}/edit` all build the same form here: `FormBuilder` turns the
//! content type into a typed `Form`, every form gets the URL alias, the route
//! adds its own elements (the stage), `FormService::build` runs
//! `tap_form_alter` and saves the form state, and the theme renders it. A
//! submission goes through `FormService::process`, whose built-in validation
//! is the submission builder, and a save through `FormService::submitted`.

use std::borrow::Cow;
use std::collections::HashMap;

use serde_json::{Map, Value};
use tower_sessions::Session;
use trovato_sdk::types::{ContentTypeDefinition, FieldType};
use uuid::Uuid;

use crate::content::preview::{self, PreviewMode};
use crate::content::submission::{
    PostedForm, build_item_fields_with_kinds, is_visible, permitted_text_formats,
};
use crate::content::{FieldMode, FormBuilder, PUBLISH_CONTENT};
use crate::form::{ElementType, Form, FormElement, FormState, ProcessError, ValidationError};
use crate::models::Item;
use crate::models::item::RevisionChanged;
use crate::models::menu_link::LinksOfPage;
use crate::models::menu_link_store::SeenLink;
use crate::state::AppState;
use crate::tap::{RequestState, UserContext};

use super::admin_menu::{STAYS_UNDER, STAYS_UNDER_LABEL};
use super::item_media::{FormMedia, ItemPost, Pending};

/// The request state a form tap runs with: the user, and the full services
/// handle, so a plugin altering or validating a form can use the host API.
pub(crate) fn tap_state(state: &AppState, user: &UserContext) -> RequestState {
    RequestState::new(user.clone(), state.tap_services().clone())
}

/// Build the item form for `item` (or a new item of `content_type`), with the
/// route's own `extra` elements, through `FormService::build`.
///
/// `posted` is the submission the form is shown again for: the media it chose
/// are listed though they are not stored, and what it searches a `Media` field
/// for is found ([`super::item_media::form_media`]).
///
/// `preview` is the preview of what was submitted the form is shown again
/// under, which is what lets a type whose preview is required offer Save.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    action: &str,
    extra: Vec<(String, FormElement)>,
    posted: Option<&PostedForm>,
    preview: Option<&Preview>,
) -> anyhow::Result<Form> {
    let type_name = &content_type.machine_name;
    // On a moderated type the form edits the latest revision, which can be a
    // draft ahead of the published one, and a state select replaces the
    // published checkbox.
    let moderation = moderation_context(state, session, user, type_name, item).await;
    let working = moderation.as_ref().and_then(|m| m.working.as_ref());
    let item = working.or(item);
    // The preview decided them for this same item.
    let modes = preview.map(|preview| preview.modes.clone());
    let previewed = preview.is_some();
    let (builder, media) = field_builder(
        state,
        session,
        user,
        content_type,
        item,
        posted,
        modes,
        Some(action),
    )
    .await?;
    let previewed = previewed || media.previewed;
    let builder = builder
        .with_publish_allowed(user.can(PUBLISH_CONTENT) && moderation.is_none())
        .with_title_optional(type_rules(state, type_name).await.title_optional());
    let mut extra = extra;
    if let Some(moderation) = &moderation {
        let text = super::admin_nav::AdminText::for_page(state, user, action).await;
        extra.push(moderation_element(
            user,
            &text,
            &moderation.workflow,
            &moderation.state,
            "moderation_state",
            "You may not change the state of this item.",
        ));
    }
    let stage = super::helpers::viewer_stage(state, user, session).await;
    extra.push(url_alias_element(state, item, stage).await);
    extra.extend(publishing_element(state, user, type_name, item).await);
    let type_row = match crate::models::ItemType::find_by_type(state.db(), type_name).await {
        Ok(row) => row,
        Err(e) => {
            tracing::warn!(error = %e, type_name, "reading the type's settings failed");
            None
        }
    };
    let settings = type_row.as_ref().map(|row| &row.settings);
    extra.extend(menu_element(state, user, settings, item, action).await);
    extra.extend(comment_override_element(state, user, type_name, item).await);
    extra.extend(retention_element(user, item));
    let mode = PreviewMode::of(settings);
    if mode != PreviewMode::Disabled {
        let text = super::admin_nav::AdminText::for_page(state, user, action).await;
        extra.push(preview_button(&text.html("Preview", &[])));
    }
    let mut form = match item {
        Some(item) => builder.build_edit_form(item, action),
        None => builder.build_add_form(action),
    }
    .elements(extra);
    // A type that must be previewed offers Save only under a preview.
    let save = mode != PreviewMode::Required || previewed;
    if !save {
        form.elements.remove("op");
    }
    if media.uploads {
        form = form.attribute("enctype", "multipart/form-data");
    }
    if let Some(button) = media.enter_button(save)
        && let Some(title) = form.elements.get_mut("title")
    {
        title.prefix = Some(button);
    }

    let mut form_state = FormState::new(form.form_id.clone(), form.form_build_id.clone());
    if previewed {
        form_state
            .extra
            .insert(preview::PREVIEWED.to_string(), Value::Bool(true));
    }
    media.remember(&mut form_state);
    form_state.user_id = Some(user.id);
    form_state.item_id = item.map(|i| i.id);
    form_state.item_type = Some(type_name.clone());
    state
        .forms()
        .build(form, session, &tap_state(state, user), form_state)
        .await
}

/// The elements of `definition`'s fields alone, for a form that is not an
/// item's own (a comment's), showing the values of `stored`, with a place for
/// each value of `posted` on a form shown again: the widgets [`build`] gives the
/// same fields. No media field is listed.
pub(crate) async fn field_elements(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    definition: &ContentTypeDefinition,
    modes: HashMap<String, FieldMode>,
    stored: Option<&Value>,
    posted: Option<&PostedForm>,
) -> Vec<(String, FormElement)> {
    let titles = reference_titles(state, user, definition, stored, posted, &modes).await;
    let language = active_language(state, session).await;
    let shown = posted
        .map(|posted| shown(definition, stored, &editable(definition, &modes), posted))
        .unwrap_or_default();
    FormBuilder::new(definition.clone())
        .with_field_kinds(state.field_kinds().clone())
        .with_permitted_formats(permitted_text_formats(user))
        .with_reference_titles(titles)
        .with_placeholders(record_reference_placeholders(state, definition, &language))
        .with_default_placeholder(translate(state, "Search...", &language))
        .with_owner_hint(translate(state, "Choose the owner first", &language))
        .with_field_modes(modes)
        .with_slots(posted.map(|p| slots(definition, p)).unwrap_or_default())
        .with_shown(shown)
        .with_posted(posted)
        .build_fields(stored)
}

/// The controls for the fields of `content_type`, holding what `item` holds, as
/// `user` may see and change them. `posted` is what [`build`] says of it. `modes` are
/// the fields' modes when they were decided before. With them comes what the `Media`
/// fields list, for the state of the form at `action` to keep
/// ([`FormMedia::remember`]), which is `None` on one that reads no search and no upload.
#[allow(clippy::too_many_arguments)] // One form, and who it is for.
pub(crate) async fn field_builder(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    posted: Option<&PostedForm>,
    modes: Option<HashMap<String, FieldMode>>,
    action: Option<&str>,
) -> anyhow::Result<(FormBuilder, FormMedia)> {
    let type_name = &content_type.machine_name;
    let modes = match modes {
        Some(modes) => modes,
        None => super::item::field_modes_for(state, user, type_name, content_type, item).await,
    };
    let stored = item.map(|item| &item.fields);
    let titles = reference_titles(state, user, content_type, stored, posted, &modes).await;
    let language = active_language(state, session).await;
    let mut media =
        super::item_media::form_media(state, user, content_type, item, posted, &modes, action)
            .await?;
    let shown = posted
        .map(|posted| {
            shown(
                content_type,
                stored,
                &editable(content_type, &modes),
                posted,
            )
        })
        .unwrap_or_default();
    let mut builder = FormBuilder::new(content_type.clone())
        .with_field_kinds(state.field_kinds().clone())
        .with_permitted_formats(permitted_text_formats(user))
        .with_reference_titles(titles)
        .with_media(std::mem::take(&mut media.widgets))
        .with_slots(posted.map(|p| slots(content_type, p)).unwrap_or_default())
        .with_shown(shown)
        .with_item_id(item.map(|i| i.id))
        .with_placeholders(record_reference_placeholders(
            state,
            content_type,
            &language,
        ))
        .with_default_placeholder(translate(state, "Search...", &language))
        .with_owner_hint(translate(state, "Choose the owner first", &language))
        .with_field_modes(modes)
        .with_layout_access(user)
        .with_posted(posted);
    // A failure to read the limits leaves the size off the widget; the server
    // still enforces the limit on the upload.
    // Only a form with a file field has anywhere to show it.
    let has_file_field = content_type.fields.iter().any(|f| {
        crate::content::file_refs::is_file_field(f)
            || matches!(f.field_type, trovato_sdk::types::FieldType::Compound { .. })
    });
    if has_file_field {
        // Read already when a `Media` field shows it too.
        let limit = match media.limit.take() {
            Some(limit) => Some(limit),
            None => state.files().upload_limit_summary(user.id).await.ok(),
        };
        if let Some(limit) = limit {
            builder = builder.with_upload_limit(limit);
        }
    }
    Ok((builder, media))
}

/// The fields of `content_type` a form of these `modes` has an input for.
fn editable(
    content_type: &ContentTypeDefinition,
    modes: &HashMap<String, FieldMode>,
) -> Vec<String> {
    content_type
        .fields
        .iter()
        .map(|f| &f.field_name)
        .filter(|name| modes.get(*name).copied().unwrap_or_default() == FieldMode::Editable)
        .cloned()
        .collect()
}

/// Whether each field of `content_type` with a `visible_when` condition shows
/// for what `posted` says of the fields that were `rendered`, and what is `stored`
/// says of the others, as a save of it decides: with no script this is how an editor
/// reaches a field that another one opens.
pub(super) fn shown(
    content_type: &ContentTypeDefinition,
    stored: Option<&Value>,
    rendered: &[String],
    posted: &PostedForm,
) -> HashMap<String, bool> {
    let stored = stored.and_then(Value::as_object);
    content_type
        .fields
        .iter()
        .filter(|f| f.visible_when_condition().is_some())
        .map(|f| {
            let shown = is_visible(f, content_type, stored, rendered, Some(posted));
            (f.field_name.clone(), shown)
        })
        .collect()
}

/// How many slots each multi value field of `posted` had: a script adds them
/// one by one, and a form shown again has to have room for what was typed. All
/// the fields together get no more than `posted` has values.
fn slots(content_type: &ContentTypeDefinition, posted: &PostedForm) -> HashMap<String, usize> {
    let most = posted.0.len();
    let mut slots: HashMap<String, usize> = HashMap::new();
    for (key, _) in &posted.0 {
        let Some((field, rest)) = key.split_once('[') else {
            continue;
        };
        let Some(delta) = rest
            .split_once(']')
            .and_then(|(delta, _)| delta.parse::<usize>().ok())
            .filter(|delta| *delta < most)
        else {
            continue;
        };
        if content_type.fields.iter().any(|f| f.field_name == field) {
            let count = slots.entry(field.to_string()).or_default();
            *count = (*count).max(delta + 1);
        }
    }
    let mut left = most;
    for field in &content_type.fields {
        if let Some(count) = slots.get_mut(&field.field_name) {
            *count = (*count).min(left);
            left -= *count;
        }
    }
    slots
}

/// The preview mode of `type_name`: its `preview_mode` setting, or the
/// default when the type cannot be read.
pub(crate) async fn preview_mode(state: &AppState, type_name: &str) -> PreviewMode {
    match crate::models::ItemType::find_by_type(state.db(), type_name).await {
        Ok(row) => PreviewMode::of(row.as_ref().map(|r| &r.settings)),
        Err(e) => {
            tracing::warn!(error = %e, type_name, "reading the type's preview mode failed");
            PreviewMode::default()
        }
    }
}

/// The Preview button. A `<button>` the form submits like Save, by name: the
/// routes see `preview` in the submission and render it instead of saving.
///
/// `label` is the button's text, escaped: "Preview" in the viewer's admin
/// language on an admin page, the English source elsewhere.
fn preview_button(label: &str) -> (String, FormElement) {
    (
        preview::BUTTON.to_string(),
        FormElement::markup(format!(
            r#"<div class="form-actions form-actions--preview"><button name="{}" value="1" class="button button--secondary">{label}</button></div>"#,
            preview::BUTTON
        ))
        .weight(crate::content::SUBMIT_WEIGHT),
    )
}

/// Whether a submission asks for a preview rather than a save.
pub(crate) fn wants_preview(posted: &PostedForm) -> bool {
    posted.contains(preview::BUTTON)
}

/// A preview, and what its fields were decided to be for the form under it.
pub(crate) struct Preview {
    /// The preview's markup.
    pub(crate) html: String,
    modes: HashMap<String, FieldMode>,
}

/// The preview of a submission: its title and fields rendered as the item
/// page renders them, above the form shown again. Nothing is saved.
///
/// A field `user` may not view is left out: the submission is built over what
/// `item` stores, so it holds the ones the form did not show too.
#[allow(clippy::too_many_arguments)] // The submission's parts and where it is shown.
pub(crate) async fn render_preview(
    state: &AppState,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    title: &str,
    fields: &Map<String, Value>,
    page_path: &str,
) -> Preview {
    let type_name = &content_type.machine_name;
    let modes = super::item::field_modes_for(state, user, type_name, content_type, item).await;
    // A stored value the type declares no field for has no mode: it is shown
    // where no plugin could hide it.
    let undeclared = !state.items().fields_may_be_hidden(user);
    let mut fields = fields.clone();
    fields.retain(|name, _| match modes.get(name) {
        Some(mode) => *mode != FieldMode::Hidden,
        None => undeclared,
    });
    let fields = Value::Object(fields);
    let language = state.default_language();
    let fields_html = super::item::render_item_fields(
        state,
        user,
        crate::display::load::Request {
            id: None,
            item_type: &content_type.machine_name,
            title,
            fields: &fields,
            definitions: &content_type.fields,
            lens: crate::display::lens::FULL,
            language: &language,
            stage: None,
            created: None,
            changed: None,
            live: super::live_blocks::LiveMode::Preview,
        },
    )
    .await
    .tree
    .lens
    .html();
    // The preview's own words in the admin language on an admin page
    // (`page_path`), the English source on the front end.
    let text = super::admin_nav::AdminText::for_page(state, user, page_path).await;
    // An admin page already has its one h1 (the shell's "Create …" or
    // "Edit …"), so there the previewed title is a level below it. The front
    // end's form page keeps the h1 it always had.
    let heading = if page_path == "/admin" || page_path.starts_with("/admin/") {
        "h2"
    } else {
        "h1"
    };
    let html = format!(
        r#"<section class="item-preview" aria-label="{}"><p class="item-preview__notice">{}</p><article class="item item--preview item--{}"><{heading} class="item__title">{}</{heading}>{}</article></section>"#,
        text.html("Preview", &[]),
        text.html("This is a preview. It has not been saved.", &[]),
        super::helpers::html_escape(&content_type.machine_name),
        if crate::i18n::markers_enabled() {
            crate::i18n::data_html(title)
        } else {
            super::helpers::html_escape(title)
        },
        fields_html
    );
    Preview { html, modes }
}

/// The display title of every `RecordReference` target the item points at,
/// for a target this user may view: one query for all of them, multi value
/// fields included. A target they may not see keeps its id and no title.
///
/// A `category_term` field points at a term, not an item, and shows the
/// term's name: the editor may edit this item, which already holds it, and
/// term names are what every term page shows. So does every tag a
/// `CategoryReference` field holds. What `posted`, the submission the form is
/// shown again for, names beside them has its title too, a term of a vocabulary
/// this user may read as an item they may, as far as [`posted_ids`] goes. Items and
/// terms are read in one batch each, however many there are.
async fn reference_titles(
    state: &AppState,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    stored: Option<&Value>,
    posted: Option<&PostedForm>,
    modes: &HashMap<String, FieldMode>,
) -> HashMap<String, String> {
    let mut ids: Vec<Uuid> = Vec::new();
    let mut term_ids: Vec<Uuid> = Vec::new();
    let mut sent_terms: Vec<Uuid> = Vec::new();
    for field in &content_type.fields {
        if modes.get(&field.field_name) == Some(&FieldMode::Hidden) {
            continue;
        }
        let target = match &field.field_type {
            FieldType::RecordReference(target) => target.as_str(),
            FieldType::CategoryReference(_) => "category_term",
            _ => continue,
        };
        let sent = posted.map_or_else(Vec::new, |p| posted_ids(field, p));
        if target == "category_term" {
            sent_terms.extend(sent);
        } else {
            ids.extend(sent);
        }
        let values: Vec<&Value> = match stored.and_then(|s| s.get(&field.field_name)) {
            Some(Value::Array(values)) => values.iter().collect(),
            Some(value) => vec![value],
            None => Vec::new(),
        };
        let found = values.into_iter().filter_map(|v| {
            crate::content::extract_reference_id(Some(v))
                .parse::<Uuid>()
                .ok()
        });
        if target == "category_term" {
            term_ids.extend(found);
        } else {
            ids.extend(found);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    let mut all_terms = [term_ids.as_slice(), &sent_terms].concat();
    all_terms.sort_unstable();
    all_terms.dedup();

    let terms = crate::models::Tag::find_by_ids(state.db(), &all_terms)
        .await
        .unwrap_or_default();
    let (mut terms, sent): (Vec<_>, Vec<_>) =
        terms.into_iter().partition(|t| term_ids.contains(&t.id));
    terms.extend(
        crate::content::owned_vocabulary::visible_terms(state, user, sent, |t| &t.category_id)
            .await
            .unwrap_or_default(),
    );
    let mut titles: HashMap<String, String> = terms
        .into_iter()
        .map(|term| (term.id.to_string(), term.label))
        .collect();
    let targets = Item::find_by_ids(state.db(), &ids)
        .await
        .unwrap_or_default();
    // Editing this item says nothing about reading the one it points at.
    let allowed = state.items().access_batch(&targets, "view", user).await;
    for (target, allowed) in targets.into_iter().zip(allowed) {
        if allowed {
            titles.insert(target.id.to_string(), target.title);
        }
    }
    titles
}

/// How many of the ids posted for a field that holds any number have their titles
/// read: more than an editor adds to one form by hand. What is stored is not counted.
const POSTED_TITLES: usize = 500;

/// The ids `posted` names for `field`, each once and no more than the field may hold,
/// or [`POSTED_TITLES`] where it holds any number.
fn posted_ids(field: &trovato_sdk::types::FieldDefinition, posted: &PostedForm) -> Vec<Uuid> {
    let most = usize::try_from(field.cardinality)
        .ok()
        .filter(|most| *most > 0)
        .unwrap_or(POSTED_TITLES);
    let mut seen = std::collections::HashSet::new();
    posted
        .values_of(&field.field_name)
        .into_iter()
        .filter_map(|id| id.trim().parse::<Uuid>().ok())
        .filter(|id| seen.insert(*id))
        .take(most)
        .collect()
}

/// After `item` was saved published: a warning naming the media it holds that
/// its visitors are not shown, so nobody finds the gap on the page first. The
/// save itself is never refused for it.
pub(crate) async fn flash_hidden_media(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    item: &Item,
) {
    let Some(content_type) = state.content_types().get(&item.item_type) else {
        return;
    };
    let ids: Vec<Uuid> =
        crate::content::media_field::ids_in(&item.fields, &content_type.fields).collect();
    if !item.is_published() || ids.is_empty() {
        return;
    }
    match state.items().media_hidden_from_visitors(user, &ids).await {
        Ok(names) if names.is_empty() => {}
        Ok(names) => {
            let message = crate::i18n::UiMessage::new(
                "Media not shown to visitors, because it is not published or is in a group: {names}",
            )
            .arg("names", names.join(", "));
            super::flash::set(session, super::flash::Level::Warning, message).await;
        }
        Err(e) => tracing::warn!(error = %e, item_id = %item.id, "hidden media not checked"),
    }
}

/// The language a `RecordReference` placeholder or hint is translated into:
/// the session's override, the same one `negotiate_language` reads, else the
/// site default. A form is built well after that middleware has run, and
/// nothing here carries its resolved [`ResolvedLanguage`] forward, so this
/// reads the same session key directly rather than widen every route handler
/// between it and here to thread the extension through.
///
/// [`ResolvedLanguage`]: crate::middleware::language::ResolvedLanguage
async fn active_language(state: &AppState, session: &Session) -> String {
    session
        .get::<Option<String>>(crate::middleware::language::SESSION_ACTIVE_LANGUAGE)
        .await
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_else(|| state.default_language().to_string())
}

/// Translate an interface string the way every other one in the locale table
/// will, once something else uses it too: unchanged when no locale service is
/// configured.
fn translate(state: &AppState, source: &str, language: &str) -> String {
    match state.locale() {
        Some(locale) => locale.translate(source, "form", language),
        None => source.to_string(),
    }
}

/// The `RecordReference` placeholder for each target type `content_type`'s
/// fields point at, keyed by target type: a human label, never the machine
/// name. `category_term` always means "terms"; any other target type is
/// another content type, whose own label this reads from the registry. A
/// target type nothing can name (a stale field pointing at a removed type)
/// is left out, so the widget falls back to the builder's default
/// placeholder.
///
/// The label itself is not translated — it is the site's own data, the same
/// as a menu title or a tile's text, not an interface string — only the
/// surrounding "Search %s..." phrase is, through [`translate`].
fn record_reference_placeholders(
    state: &AppState,
    content_type: &ContentTypeDefinition,
    language: &str,
) -> HashMap<String, String> {
    let template = translate(state, "Search %s...", language);
    let mut placeholders = HashMap::new();
    for field in &content_type.fields {
        let FieldType::RecordReference(target) = &field.field_type else {
            continue;
        };
        if placeholders.contains_key(target) {
            continue;
        }
        let label = if target == "category_term" {
            Some(translate(state, "terms", language))
        } else {
            state.content_types().get(target).map(|ct| ct.label)
        };
        if let Some(label) = label.filter(|l| !l.trim().is_empty()) {
            placeholders.insert(target.clone(), template.replacen("%s", &label, 1));
        }
    }
    placeholders
}

/// What the item form needs of content moderation, on a moderated type.
pub(crate) struct ModerationContext {
    /// The state the item is in: the workflow's default state for a new item.
    pub state: String,
    /// The item as an editor works on it ([`ItemService::load_for_moderation`]);
    /// `None` for a new item.
    ///
    /// [`ItemService::load_for_moderation`]: crate::content::ItemService::load_for_moderation
    pub working: Option<Item>,
    /// The workflow the type uses, for the state select's labels and
    /// reachable targets.
    pub workflow: crate::content::moderation::ModerationWorkflow,
}

/// The moderation context of the form for `item` (or a new item) of
/// `type_name`: `None` when the type is not moderated.
pub(crate) async fn moderation_context(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    type_name: &str,
    item: Option<&Item>,
) -> Option<ModerationContext> {
    match item {
        None => {
            let workflow = state.items().moderation_workflow(type_name).await?;
            let default_state = workflow.default_state.clone();
            Some(ModerationContext {
                state: default_state,
                working: None,
                workflow,
            })
        }
        Some(item) => {
            let viewer_stage = super::helpers::viewer_stage(state, user, session).await;
            let found = match state
                .items()
                .load_for_moderation_with_workflow(item, viewer_stage)
                .await
            {
                Ok(found) => found,
                Err(e) => {
                    tracing::warn!(error = %e, item_id = %item.id, "loading the latest revision failed");
                    return None;
                }
            };
            let (state_id, working, workflow) = found?;
            Some(ModerationContext {
                state: state_id,
                working: Some(working),
                workflow,
            })
        }
    }
}

/// The moderation control: the current state, and a select called `name` of the
/// states this user may move the item, or its words in one language, to,
/// defaulting to the current one when they may stay. The service decides the
/// transition again. `none` is said to a user who may make no move.
pub(super) fn moderation_element(
    user: &UserContext,
    text: &super::admin_nav::AdminText,
    workflow: &crate::content::moderation::ModerationWorkflow,
    current: &str,
    name: &str,
    none: &str,
) -> (String, FormElement) {
    let targets = workflow.targets(current, user);
    let current_label = workflow.label(current);
    let mut fieldset = FormElement::fieldset()
        .title("Moderation state")
        .weight(crate::content::STATUS_WEIGHT)
        .attribute("id", "moderation-state")
        .child(
            "_moderation_current",
            FormElement::markup(format!(
                r#"<p class="moderation-current">{} <strong>{}</strong></p>"#,
                text.html("Current state:", &[]),
                text.html(&current_label, &[])
            ))
            .weight(0),
        );
    if targets.is_empty() {
        fieldset = fieldset.child(
            "_moderation_none",
            FormElement::markup(format!(
                r#"<p class="moderation-none">{}</p>"#,
                text.html(none, &[])
            ))
            .weight(1),
        );
    } else {
        let options: Vec<(String, String)> = targets
            .iter()
            .map(|s| (s.clone(), workflow.label(s)))
            .collect();
        let default = workflow
            .default_target(current, user)
            .unwrap_or_else(|| current.to_string());
        let mut select = FormElement::select(options)
            .title("Change to")
            .default_value(default)
            .weight(1);
        // Required, so the template offers no empty "- Select -" of its own.
        select.required = true;
        fieldset = fieldset.child(name, select);
    }
    ("moderation".to_string(), fieldset)
}

/// The stage selector: the stages this user may move `item` to by the
/// editorial workflow, or nothing when there are none. The submit decides the
/// move again.
pub(crate) async fn stage_element(
    state: &AppState,
    user: &UserContext,
    item: &Item,
) -> Vec<(String, FormElement)> {
    let targets = state
        .items()
        .move_targets(item, user)
        .await
        .unwrap_or_default();
    if targets.is_empty() {
        return Vec::new();
    }
    let current = state
        .items()
        .stage_view()
        .await
        .ok()
        .and_then(|view| view.stage(item.stage_id).map(|s| s.label.clone()))
        .unwrap_or_default();
    let options = targets
        .into_iter()
        .map(|s| (s.id.to_string(), s.label))
        .collect();
    let mut select = FormElement::select(options)
        .title("Move to stage")
        .weight(crate::content::STATUS_WEIGHT + 10);
    // Not required: staying put is a valid answer. The template draws the
    // placeholder as the first option with an empty value, which is that answer.
    // A required select whose first option has an empty value is one the browser
    // refuses to submit while that option is chosen (the HTML "placeholder label
    // option" rule), so marking it required made every save that kept the stage
    // impossible from a browser.
    select.placeholder = Some(format!("Stay on {current}"));
    vec![("_stage".to_string(), select)]
}

/// The rules across fields and title constraints of `type_name`
/// ([`crate::content::rules::TypeRules`]); none when the type cannot be read.
pub(crate) async fn type_rules(
    state: &AppState,
    type_name: &str,
) -> std::sync::Arc<crate::content::rules::TypeRules> {
    match state.content_types().rules_of(type_name).await {
        Ok(rules) => rules,
        Err(e) => {
            tracing::warn!(error = %e, type_name, "reading the type's rules failed");
            Default::default()
        }
    }
}

/// A submission found fit to save.
pub(crate) struct Processed<'a> {
    pub form_state: FormState,
    /// The field map to save. A field an upload was sent for holds the id its
    /// media item gets.
    pub fields: Map<String, Value>,
    /// The uploads to store and to save with the item.
    pub uploads: Vec<Pending>,
    /// The submission with those ids among its values, for `tap_form_submit`.
    pub posted: Cow<'a, PostedForm>,
}

impl Processed<'_> {
    /// The field map for a preview, which makes no media item: the fields
    /// without what is uploaded.
    pub fn without_uploads(self) -> Map<String, Value> {
        let mut fields = self.fields;
        for upload in &self.uploads {
            let (field, id) = upload.names();
            let id = id.to_string();
            match fields.get_mut(field) {
                Some(Value::Array(ids)) => ids.retain(|v| v.as_str() != Some(id.as_str())),
                _ => {
                    fields.remove(field);
                }
            }
        }
        fields
    }
}

/// Check a submission: CSRF, the form state, the title, the uploads, the
/// submission builder and `tap_form_validate`. Nothing is stored: that is the
/// caller's, once it is about to save ([`super::item_media::store`]).
pub(crate) async fn process<'a>(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    post: &'a ItemPost,
) -> Result<Processed<'a>, ProcessError> {
    // Each upload is a choice of the media item it will be.
    let mut sent = Pending::of(state, content_type, post);
    let mut with_uploads = Cow::Borrowed(&post.form);
    for (field, id) in sent.uploads.iter().map(Pending::names) {
        with_uploads
            .to_mut()
            .0
            .push((format!("{field}[]"), id.to_string()));
    }
    let posted: &PostedForm = &with_uploads;
    let build_id = posted.get("_form_build_id").unwrap_or("").to_string();
    let formats = permitted_text_formats(user);
    // An empty title the type's rules or title constraints judge is left to
    // that judgement, which every write path runs.
    let title_judged = type_rules(state, &content_type.machine_name)
        .await
        .judges_empty_title();
    // A save builds on what the form showed: on a moderated type, the latest
    // revision.
    let working = match item {
        Some(stored) => moderation_context(
            state,
            session,
            user,
            &content_type.machine_name,
            Some(stored),
        )
        .await
        .and_then(|m| m.working),
        None => None,
    };
    let item = working.as_ref().or(item);
    // A save of a type that must be previewed needs a form built under a
    // preview. A preview itself is always allowed.
    let must_preview = !wants_preview(posted)
        && preview_mode(state, &content_type.machine_name).await == PreviewMode::Required;
    let refused = std::mem::take(&mut sent.errors);
    let (form_state, fields) =
        state
            .forms()
            .process(
                &build_id,
                posted,
                session,
                &tap_state(state, user),
                |form_state| {
                    if form_state.item_type.as_deref() != Some(content_type.machine_name.as_str())
                        || form_state.item_id != item.map(|i| i.id)
                    {
                        return Err(vec![ValidationError::form(crate::form::FORM_EXPIRED)]);
                    }
                    let mut errors = Vec::new();
                    if must_preview
                        && form_state.extra.get(preview::PREVIEWED) != Some(&Value::Bool(true))
                    {
                        errors.push(ValidationError::form("Preview this item before saving it."));
                    }
                    if !title_judged && posted.get("title").is_none_or(|t| t.trim().is_empty()) {
                        errors.push(ValidationError::field("title", "Title is required."));
                    }
                    let stored = item.and_then(|i| i.fields.as_object());
                    // What is wrong with a file sent for a field that is hidden, or
                    // was not on the form, is as beside the point as its values.
                    errors.extend(
                        content_type
                            .fields
                            .iter()
                            .filter(|f| form_state.rendered_fields.contains(&f.field_name))
                            .filter(|f| {
                                let rendered = &form_state.rendered_fields;
                                is_visible(f, content_type, stored, rendered, Some(posted))
                            })
                            .filter_map(|f| refused.get(&f.field_name).cloned()),
                    );
                    let built = build_item_fields_with_kinds(
                        stored,
                        content_type,
                        &form_state.rendered_fields,
                        posted,
                        &formats,
                        state.field_kinds(),
                    );
                    // A page builder field's page is checked against the
                    // registry here, so the form shows each refused value at its
                    // field; ItemService checks it again on every other path.
                    if let Ok(fields) = &built {
                        errors.extend(page_builder_errors(
                            state.page_builder_components(),
                            content_type,
                            fields,
                            item.map(|i| &i.fields),
                        ));
                    }
                    match built {
                        Ok(fields) if errors.is_empty() => Ok(fields),
                        Ok(_) => Err(errors),
                        Err(more) => {
                            // A field whose file was refused was not left empty.
                            errors.extend(more.into_iter().filter(|e| {
                                e.field.as_ref().is_none_or(|f| !refused.contains_key(f))
                            }));
                            Err(errors)
                        }
                    }
                },
            )
            .await?;
    // A file sent for a field that was not saved goes nowhere.
    sent.uploads.retain(|upload| {
        let (field, id) = upload.names();
        crate::content::file_refs::distinct_uuids(fields.get(field)).contains(&id)
    });
    Ok(Processed {
        form_state,
        fields,
        uploads: sent.uploads,
        posted: with_uploads,
    })
}

/// Every registry error in the page builder fields `fields` changes, each as
/// a form error on its item field naming the component and component field.
pub(crate) fn page_builder_errors(
    registry: &crate::content::page_builder_components::ComponentRegistry,
    content_type: &ContentTypeDefinition,
    fields: &Map<String, Value>,
    stored: Option<&Value>,
) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let mut pages = Vec::new();
    for def in content_type
        .fields
        .iter()
        .filter(|f| matches!(f.field_type, trovato_sdk::types::FieldType::PageBuilder))
    {
        let was = stored.and_then(|s| s.get(&def.field_name));
        // A field the form left out keeps its stored value.
        let Some(value) = fields.get(&def.field_name).or(was).filter(|v| !v.is_null()) else {
            continue;
        };
        let changed = was != Some(value);
        pages.push((def.field_name.as_str(), value, changed));
        if !changed {
            continue;
        }
        for error in registry.validate_page(value) {
            errors.push(ValidationError::field(
                def.field_name.clone(),
                format!("{}: {error}", def.label),
            ));
        }
    }
    if let Some((name, error)) = registry.live_limit_across(pages) {
        let label = content_type
            .fields
            .iter()
            .find(|f| f.field_name == name)
            .map_or(name, |f| f.label.as_str());
        errors.push(ValidationError::field(name, format!("{label}: {error}")));
    }
    errors
}

/// The form rebuilt for a submission that failed, showing what was posted.
///
/// A fresh build (new token, new state), then each posted value put back as
/// its element's default. A checkbox the form rendered and the post left out
/// is unchecked, which is what the user last saw.
pub(crate) fn redisplay(form: &mut Form, posted: &PostedForm) {
    fn walk(elements: &mut std::collections::BTreeMap<String, FormElement>, posted: &PostedForm) {
        for (name, element) in elements.iter_mut() {
            // What the form was opened on stays so while its editor corrects it.
            if [MENU_LINK_SHOWN, MENU_LINK_WAS].contains(&name.as_str())
                && let Some(was) = posted.get(name)
            {
                element.default_value = Some(Value::String(was.to_string()));
                continue;
            }
            if element.disabled || (name.starts_with('_') && name != "_stage") {
                continue;
            }
            match element.element_type {
                ElementType::Checkbox => {
                    element.default_value = Some(Value::Bool(posted.contains(name)));
                }
                ElementType::Submit { .. }
                | ElementType::Markup { .. }
                | ElementType::Hidden
                | ElementType::Password => {}
                ElementType::Checkboxes { .. } => {
                    element.default_value = Some(serde_json::json!(posted.checkbox_values(name)));
                }
                // None selected posts nothing, which is what the user last saw.
                // Those selected come first, in the order they were sent.
                ElementType::Select {
                    multiple: true,
                    ref mut options,
                } => {
                    let sent = posted.checkbox_values(name);
                    let mut place = HashMap::new();
                    for (at, value) in sent.iter().enumerate() {
                        place.entry(value.to_string()).or_insert(at);
                    }
                    options
                        .sort_by_key(|(value, _)| place.get(value).copied().unwrap_or(sent.len()));
                    element.default_value = Some(serde_json::json!(sent));
                }
                _ => {
                    if let Some(value) = posted.get(name) {
                        element.default_value = Some(Value::String(value.to_string()));
                    }
                }
            }
            walk(&mut element.children, posted);
        }
    }
    walk(&mut form.elements, posted);
}

/// `POST /system/ajax`, after the CSRF header has been checked.
///
/// The form state must have been built for this user, and they must still be
/// allowed to open the form: `edit` access to the item for an edit form, the
/// type's create permission for an add form. Anything else is 403. The
/// built-in trigger `add_{field}` builds the next value of a multi value field
/// the form rendered as editable; any other trigger goes to `tap_form_ajax`,
/// with the services, so a plugin can read its tables.
pub(crate) async fn ajax(
    state: &AppState,
    session: &Session,
    request: &crate::form::AjaxRequest,
) -> axum::response::Response {
    use crate::form::AjaxResponse;
    use axum::Json;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    let refused = || {
        (
            StatusCode::FORBIDDEN,
            Json(AjaxResponse::new().alert("You may not use this form. Reload the page.")),
        )
            .into_response()
    };

    let user = super::helpers::get_user_context(session, state).await;
    let Some(mut form_state) = state.forms().recall(&request.form_build_id, user.id).await else {
        return refused();
    };
    if !may_open(state, &user, &form_state).await {
        return refused();
    }

    let response = match request.trigger.strip_prefix("add_") {
        Some(field) if form_state.rendered_fields.iter().any(|f| f == field) => {
            let language = active_language(state, session).await;
            add_another(state, &mut form_state, field, &language)
        }
        _ => {
            state
                .forms()
                .ajax_tap(
                    &request.trigger,
                    &form_state,
                    &request.values,
                    &tap_state(state, &user),
                )
                .await
        }
    };
    if let Err(e) = state
        .forms()
        .save_state(&request.form_build_id, &form_state)
        .await
    {
        tracing::warn!(error = %e, "failed to save form state after AJAX");
    }
    Json(response).into_response()
}

/// Whether `user` may still open the form `form_state` was built for.
async fn may_open(state: &AppState, user: &UserContext, form_state: &FormState) -> bool {
    if form_state.item_type.as_deref() == Some(crate::content::menu_link_kind::MENU_LINK_TYPE) {
        // A link's form: who may change the menus may change every link.
        return user.can(crate::services::site_menu::permission_here());
    }
    if let Some(item_id) = form_state.item_id {
        let Ok(Some(item)) = state.items().load_on_a_form(item_id, user).await else {
            return false;
        };
        return state
            .items()
            .check_access(&item, "edit", user)
            .await
            .unwrap_or(false);
    }
    if let Some(item_type) = &form_state.item_type {
        return state
            .items()
            .may_create_type(item_type, user)
            .await
            .unwrap_or(false);
    }
    // Any other form: the state was built for this user, which is the check.
    true
}

/// The next value of the multi value field `field`: the widget `FormBuilder`
/// builds for an empty value, appended to the field's items, until the
/// field's cardinality is reached.
fn add_another(
    state: &AppState,
    form_state: &mut FormState,
    field: &str,
    language: &str,
) -> crate::form::AjaxResponse {
    use crate::form::AjaxResponse;

    // A comment form names its comment type apart: it opens no item's form.
    let of_comment = form_state
        .extra
        .get(crate::content::comment_fields::COMMENT_TYPE_SETTING)
        .and_then(Value::as_str);
    let Some(definition) = form_state
        .item_type
        .as_deref()
        .or(of_comment)
        .and_then(|t| state.content_types().get(t))
        .and_then(|ct| {
            ct.fields
                .iter()
                .find(|f| f.field_name == field && crate::content::field_values::stores_a_list(f))
                .cloned()
                .map(|f| (ct, f))
        })
    else {
        return AjaxResponse::new();
    };
    let (content_type, definition) = definition;

    let count_key = format!("{field}_count");
    let count = form_state
        .extra
        .get(&count_key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    if usize::try_from(definition.cardinality).is_ok_and(|max| count >= max) {
        return AjaxResponse::new().alert(format!(
            "{} allows at most {} values.",
            definition.label, definition.cardinality
        ));
    }

    if let trovato_sdk::types::FieldType::Plugin { kind } = &definition.field_type {
        return add_another_plugin_value(
            state,
            form_state,
            &content_type,
            &definition,
            kind,
            count,
        );
    }

    let placeholders = record_reference_placeholders(state, &content_type, language);
    let mut widget = FormBuilder::new(content_type)
        .with_item_id(form_state.item_id)
        .with_placeholders(placeholders)
        .with_default_placeholder(translate(state, "Search...", language))
        .with_owner_hint(translate(state, "Choose the owner first", language))
        .widget(&definition, None, FieldMode::Editable);
    widget.title = None;
    widget.required = false;
    if form_state.item_type.as_deref() == Some(crate::content::kind::PROFILE_TYPE) {
        super::user_profile_form::describe(&mut widget, field);
    }
    // Named by the field's label, as those the form was drawn with.
    let widget = widget.attribute("aria-labelledby", format!("label-{field}"));
    let name = format!("{field}[{count}]");
    let html = match state.theme().render_form_element_html(
        &name,
        &widget,
        form_state.extra.contains_key(crate::form::ADMIN_FORM),
    ) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, field, "failed to render another value");
            return AjaxResponse::new().alert("An error occurred. Please try again.");
        }
    };
    form_state.extra.insert(count_key, Value::from(count + 1));
    AjaxResponse::new()
        .append(format!("#{field}-items"), html)
        .invoke(
            "Trovato.updateFieldDelta",
            serde_json::json!({ "field": field, "count": count + 1 }),
        )
}

/// The next value of a multi value plugin kind field: one element per part,
/// named `<field>[<count>]_<part>`.
fn add_another_plugin_value(
    state: &AppState,
    form_state: &mut FormState,
    content_type: &ContentTypeDefinition,
    definition: &trovato_sdk::types::FieldDefinition,
    kind: &str,
    count: usize,
) -> crate::form::AjaxResponse {
    use crate::form::AjaxResponse;

    let field = &definition.field_name;
    let Some(registered) = state.field_kinds().get(kind) else {
        return AjaxResponse::new();
    };
    let builder = FormBuilder::new(content_type.clone());
    let mut html = String::new();
    for (name, mut element) in builder.plugin_parts(
        definition,
        &registered.kind,
        count,
        None,
        FieldMode::Editable,
    ) {
        if form_state.item_type.as_deref() == Some(crate::content::kind::PROFILE_TYPE) {
            super::user_profile_form::describe(&mut element, field);
        }
        match state.theme().render_form_element_html(
            &name,
            &element,
            form_state.extra.contains_key(crate::form::ADMIN_FORM),
        ) {
            Ok(part) => html.push_str(&part),
            Err(e) => {
                tracing::error!(error = %e, field = %field, "failed to render another value");
                return AjaxResponse::new().alert("An error occurred. Please try again.");
            }
        }
    }
    form_state
        .extra
        .insert(format!("{field}_count"), Value::from(count + 1));
    AjaxResponse::new()
        .append(format!("#{field}-items"), html)
        .invoke(
            "Trovato.updateFieldDelta",
            serde_json::json!({ "field": field, "count": count + 1 }),
        )
}

/// Posted beside promote and sticky when the form rendered them: an unchecked
/// box posts nothing, so without it "unchecked" and "never offered" are the
/// same request.
pub(crate) const PROMOTION_RENDERED: &str = "_promotion_rendered";
/// Posted beside the author and authored on inputs when the form rendered
/// them.
pub(crate) const AUTHORING_RENDERED: &str = "_authoring_rendered";

/// The `datetime-local` value format without seconds, which the authored on
/// input also reads.
const AUTHORED_ON_FORMAT: &str = "%Y-%m-%dT%H:%M";
/// The same with seconds, the shape the form shows a stored time in.
const AUTHORED_ON_SECONDS_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";

/// The "Publishing options" section of the item form (B107): promoted to the
/// front page and sticky at the top of lists for a holder of `publish content`
/// or `administer content`, and the author and authored on time for a holder
/// of `administer content`. Nothing for a user who may set none of them. The
/// service decides every value again ([`ItemService::gate_promotion`],
/// [`ItemService::gate_authoring`]); this only decides what is offered.
///
/// [`ItemService::gate_promotion`]: crate::content::ItemService::gate_promotion
/// [`ItemService::gate_authoring`]: crate::content::ItemService::gate_authoring
pub(crate) async fn publishing_element(
    state: &AppState,
    user: &UserContext,
    item_type: &str,
    item: Option<&Item>,
) -> Vec<(String, FormElement)> {
    use crate::content::ADMINISTER_CONTENT;

    let may_author = user.can(ADMINISTER_CONTENT);
    let may_promote = may_author || user.can(PUBLISH_CONTENT);
    if !may_promote {
        return Vec::new();
    }

    // A new item starts from its type's defaults, an existing one from what
    // it holds.
    let (promoted, sticky) = match item {
        Some(item) => (item.is_promoted(), item.is_sticky()),
        None => {
            let (promote, sticky) = state.items().publishing_defaults(item_type).await;
            (promote == 1, sticky == 1)
        }
    };

    let mut fieldset = FormElement::fieldset()
        .title("Publishing options")
        .weight(crate::content::STATUS_WEIGHT + 5)
        .attribute("id", "publishing-options")
        .child(
            "promote",
            FormElement::checkbox()
                .title("Promoted to front page")
                .default_value(promoted)
                .weight(0),
        )
        .child(
            "sticky",
            FormElement::checkbox()
                .title("Sticky at top of lists")
                .default_value(sticky)
                .weight(1),
        )
        .child(
            PROMOTION_RENDERED,
            FormElement::hidden().default_value("1").weight(2),
        );

    if may_author {
        let author = match item {
            Some(item) => state
                .users()
                .find_by_id(item.author_id)
                .await
                .ok()
                .flatten()
                .map(|u| u.name)
                .unwrap_or_default(),
            None => String::new(),
        };
        let authored_on = item
            .and_then(|i| chrono::DateTime::from_timestamp(i.created, 0))
            // To the second, as stored: a minute value would move `created`
            // back to the minute on every save that changed nothing. Whole
            // minutes without seconds, as a browser normalizes them.
            .map(|t| {
                use chrono::Timelike;
                let format = if t.second() == 0 {
                    AUTHORED_ON_FORMAT
                } else {
                    AUTHORED_ON_SECONDS_FORMAT
                };
                t.format(format).to_string()
            })
            .unwrap_or_default();
        fieldset = fieldset
            .child(
                "author",
                FormElement::textfield()
                    .title("Authored by")
                    .description("A username. Leave empty for yourself.")
                    .default_value(author)
                    .weight(3),
            )
            .child(
                "authored_on",
                FormElement::input("datetime-local")
                    .title("Authored on (UTC)")
                    // Seconds are allowed, so a stored time to the second is valid.
                    .attribute("step", "1")
                    .description("Leave empty for now.")
                    .default_value(authored_on)
                    .weight(4),
            )
            .child(
                AUTHORING_RENDERED,
                FormElement::hidden().default_value("1").weight(5),
            );
    }

    vec![("publishing".to_string(), fieldset)]
}

/// What a submission asked of the publishing options: `None` for anything it
/// did not say, which the service reads as "leave it".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Publishing {
    pub promote: Option<i16>,
    pub sticky: Option<i16>,
    pub author_id: Option<Uuid>,
    pub created: Option<i64>,
    /// The retention window: the outer `None` when the field was not offered.
    pub retention: Option<Option<i32>>,
}

/// Read the publishing options from a submission, checking that a named
/// author is a user and that the authored on time parses. Whether this user
/// may set them is the service's decision, not this one's.
pub(crate) async fn requested_publishing(
    state: &AppState,
    posted: &PostedForm,
) -> Result<Publishing, Vec<ValidationError>> {
    let mut out = Publishing::default();
    let mut errors = Vec::new();

    match requested_retention(posted) {
        Ok(retention) => out.retention = retention,
        Err(found) => errors.extend(found),
    }

    if posted.contains(PROMOTION_RENDERED) {
        out.promote = Some(i16::from(posted.contains("promote")));
        out.sticky = Some(i16::from(posted.contains("sticky")));
    }

    if posted.contains(AUTHORING_RENDERED) {
        if let Some(name) = posted
            .get("author")
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            match state.users().find_by_name(name).await {
                Ok(Some(user)) => out.author_id = Some(user.id),
                Ok(None) => errors.push(ValidationError::field(
                    "author",
                    format!("There is no user named {name}."),
                )),
                Err(e) => {
                    tracing::error!(error = %e, "author lookup failed");
                    errors.push(ValidationError::field(
                        "author",
                        "The author could not be checked.",
                    ));
                }
            }
        }
        if let Some(value) = posted
            .get("authored_on")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            match parse_authored_on(value) {
                Some(created) => out.created = Some(created),
                None => errors.push(ValidationError::field(
                    "authored_on",
                    "Authored on must be a date and time.",
                )),
            }
        }
    }

    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// Posted beside the comment override select when the form rendered it, so a
/// submission that does not carry `comment_override` at all (the select was
/// never offered) is read as "leave it" rather than "set it to inherit".
pub(crate) const COMMENT_OVERRIDE_FIELD: &str = "comment_override";

/// The item's own comment override (B239): `inherit` (the default, use the
/// type's own `comment_mode`), or one of the type's three. Offered only to a
/// holder of [`SET_ITEM_COMMENT_STATUS`], and only while `trovato_comments`
/// is enabled; nothing for anyone else, so there is nothing to post and
/// [`requested_comment_mode`] reads it as "leave it".
///
/// [`SET_ITEM_COMMENT_STATUS`]: crate::content::SET_ITEM_COMMENT_STATUS
pub(crate) async fn comment_override_element(
    state: &AppState,
    user: &UserContext,
    item_type: &str,
    item: Option<&Item>,
) -> Vec<(String, FormElement)> {
    use crate::content::SET_ITEM_COMMENT_STATUS;
    use crate::content::comment_settings::{COMMENT_OVERRIDE_OPTIONS, CommentOverride};

    if state.comments_if_enabled().is_none() || !user.can(SET_ITEM_COMMENT_STATUS) {
        return Vec::new();
    }

    let current = CommentOverride::parse(item.and_then(|i| i.comment_mode.as_deref()));
    let type_mode = super::comment::settings_for_type(state, item_type)
        .await
        .mode;
    let options: Vec<(String, String)> = COMMENT_OVERRIDE_OPTIONS
        .iter()
        .map(|(value, label)| ((*value).to_string(), (*label).to_string()))
        .collect();

    let fieldset = FormElement::fieldset()
        .title("Comments")
        .weight(crate::content::STATUS_WEIGHT + 6)
        .attribute("id", "comment-status")
        .child(
            COMMENT_OVERRIDE_FIELD,
            FormElement::select(options)
                .title("Comment status")
                .default_value(current.as_str())
                .description(format!(
                    "Overrides this content type's own setting, currently {}.",
                    type_mode.as_str()
                ))
                .weight(0),
        );
    vec![("comments".to_string(), fieldset)]
}

/// The comment override a submission asked for, `None` when the select was
/// not offered (so nothing changes): the form's raw value (`inherit`,
/// `open`, `closed` or `hidden`) for [`ItemService::set_comment_mode`] to
/// normalize.
///
/// [`ItemService::set_comment_mode`]: crate::content::ItemService::set_comment_mode
pub(crate) fn requested_comment_mode(
    posted: &crate::content::submission::PostedForm,
) -> Option<String> {
    posted
        .get(COMMENT_OVERRIDE_FIELD)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The form field that holds an item's retention window in days.
pub(crate) const RETENTION_FIELD: &str = "retention_days";
/// Posted beside the retention field when the form rendered it, so a form that
/// never offered it is read as "leave it" and an empty box as "keep".
pub(crate) const RETENTION_RENDERED: &str = "_retention_rendered";

/// The item's retention window (B385b): delete this item that many days after
/// it was created. Offered only to a holder of `set item retention`; nothing
/// for anyone else, so there is nothing to post and [`requested_retention`]
/// reads it as "leave it". The service decides the value again
/// ([`ItemService::gate_retention`]).
///
/// [`ItemService::gate_retention`]: crate::content::ItemService::gate_retention
pub(crate) fn retention_element(
    user: &UserContext,
    item: Option<&Item>,
) -> Vec<(String, FormElement)> {
    use crate::content::{MAX_RETENTION_DAYS, SET_ITEM_RETENTION};

    if !user.can(SET_ITEM_RETENTION) {
        return Vec::new();
    }
    let current = item
        .and_then(|i| i.retention_days)
        .map(|d| d.to_string())
        .unwrap_or_default();
    let fieldset = FormElement::fieldset()
        .title("Retention")
        .weight(crate::content::STATUS_WEIGHT + 7)
        .attribute("id", "item-retention")
        .child(
            RETENTION_FIELD,
            FormElement::input("number")
                .title("Delete after (days)")
                .attribute("min", "1")
                .attribute("max", MAX_RETENTION_DAYS.to_string())
                .attribute("step", "1")
                .default_value(current)
                .description(
                    "Delete this item this many days after it was created. \
                     Leave empty to keep it. If you set a default on your account page, \
                     an empty box on a new item takes that default.",
                )
                .weight(0),
        )
        .child(
            RETENTION_RENDERED,
            FormElement::hidden().default_value("1").weight(1),
        );
    vec![("retention".to_string(), fieldset)]
}

/// Read a retention window from text: empty is "none", otherwise a whole
/// number of days from 1 to [`MAX_RETENTION_DAYS`].
///
/// [`MAX_RETENTION_DAYS`]: crate::content::MAX_RETENTION_DAYS
pub(crate) fn parse_retention_days(value: &str) -> Result<Option<i32>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    match value.parse::<i32>() {
        Ok(days) if (1..=crate::content::MAX_RETENTION_DAYS).contains(&days) => Ok(Some(days)),
        _ => Err(format!(
            "Retention must be a whole number of days from 1 to {}.",
            crate::content::MAX_RETENTION_DAYS
        )),
    }
}

/// The retention window a submission asked for: the outer `None` when the
/// field was not offered (leave it), `Some(None)` for an empty box (keep, or
/// the author's default on a new item), `Some(Some(days))` for a window.
pub(crate) fn requested_retention(
    posted: &PostedForm,
) -> Result<Option<Option<i32>>, Vec<ValidationError>> {
    if !posted.contains(RETENTION_RENDERED) {
        return Ok(None);
    }
    parse_retention_days(posted.get(RETENTION_FIELD).unwrap_or_default())
        .map(Some)
        .map_err(|message| vec![ValidationError::field(RETENTION_FIELD, message)])
}

/// A `datetime-local` value (with or without seconds), read as UTC.
fn parse_authored_on(value: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(value, AUTHORED_ON_FORMAT)
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(value, AUTHORED_ON_SECONDS_FORMAT))
        .ok()
        .map(|t| t.and_utc().timestamp())
}

/// Posted beside the menu settings when the form rendered them: an unchecked
/// "Provide a menu link" posts nothing, so without it "remove the link" and
/// "never offered" are the same request.
pub(crate) const MENU_RENDERED: &str = "_menu_rendered";

/// Posted beside the menu settings: the id of the item's link the form showed,
/// empty when it showed none. The save changes or removes only that link, so
/// a link the form did not show (added while it was open) is left alone, and one
/// that is gone is not made again.
const MENU_LINK_SHOWN: &str = "_menu_link";

/// Posted beside the menu settings: the link the form showed as it was then, empty when
/// it showed none ([`ShownLink`]). A form from before says nothing.
const MENU_LINK_WAS: &str = "_menu_was";

/// The item's link as a form showed it: what tells a save whether its editor changed the
/// menu settings, and whether anybody else changed the link meanwhile.
#[derive(Debug, PartialEq, Eq)]
struct ShownLink {
    /// The link's revision. A move to another menu is none, so the place counts too.
    revision: String,
    weight: i32,
    /// What the parent select stood at.
    place: String,
    title: String,
}

impl ShownLink {
    /// As the form carries it.
    fn posted(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.revision, self.weight, self.place, self.title
        )
    }

    /// Read it back; `None` for what no form writes.
    fn read(posted: &str) -> Option<Self> {
        let mut parts = posted.splitn(4, '|');
        let mut next = || parts.next().map(str::to_string);
        Some(Self {
            revision: next()?,
            weight: next()?.parse().ok()?,
            place: next()?,
            title: next()?,
        })
    }

    /// Whether `link`, now at `revision`, is still what the form showed.
    fn is_still(&self, link: &crate::models::MenuLink, revision: Option<Uuid>) -> bool {
        self.revision == revision.map(|id| id.to_string()).unwrap_or_default()
            && self.place.split(':').next() == Some(link.menu_name.as_str())
    }

    /// Whether the posted menu settings are the ones the form showed.
    fn is_left_alone(&self, posted: &PostedForm) -> bool {
        let value = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
        posted.contains("menu_enabled")
            && value("menu_title") == self.title.trim()
            && value("menu_parent") == self.place
            && value("menu_weight") == self.weight.to_string()
    }
}

/// What the menu settings of a form are made of.
struct MenuChoices {
    /// Every link here on Live and, for an item on another stage, on that
    /// stage too, by menu and then weight.
    links: Vec<crate::models::MenuLink>,
    /// The menus offered: those the item's type names, in the site's order,
    /// then each other menu that holds a link to the item.
    menus: Vec<crate::models::Menu>,
    /// The kernel link that points at the item, in the first of `menus` that
    /// has one.
    current: Option<crate::models::MenuLink>,
    /// The revision `current` is at.
    revision: Option<Uuid>,
    /// The ids of the links written with an address of the item.
    by_address: std::collections::HashSet<Uuid>,
}

/// The menus a form for `item` (none for a new one) offers, `settings` being
/// its type's. An error when any part cannot be read: the form then offers no
/// menu settings rather than settings that do not show the item's link.
async fn menu_choices(
    state: &AppState,
    settings: Option<&serde_json::Value>,
    item: Option<&Item>,
    stage: Uuid,
) -> anyhow::Result<MenuChoices> {
    let live = crate::models::stage::LIVE_STAGE_ID;
    // The item's own link leads to it and was written so, by its path or by its
    // id alone: a link written with an address of it is another one's.
    let page = item.map(|item| item.id);
    let read =
        async |stage| crate::models::MenuLink::find_by_stage_written(state.db(), stage, page).await;
    let LinksOfPage {
        mut links,
        written: mut to_item,
        mut by_address,
    } = read(live).await?;
    if stage != live {
        let staged = read(stage).await?;
        links.extend(staged.links);
        to_item.extend(staged.written);
        by_address.extend(staged.by_address);
        links.sort_by(|a, b| a.menu_name.cmp(&b.menu_name));
    }
    let own = |link: &crate::models::MenuLink| {
        link.plugin == crate::plugin::names::CORE && to_item.contains_key(&link.id)
    };
    let named = crate::services::menu_edit::menus_of_type(settings);
    let (mut menus, others): (Vec<_>, Vec<_>) = crate::models::Menu::list(state.db())
        .await?
        .into_iter()
        .partition(|menu| named.contains(&menu.name));
    menus.extend(others.into_iter().filter(|menu| {
        links
            .iter()
            .any(|link| link.menu_name == menu.name && own(link))
    }));
    let current = menus
        .iter()
        .find_map(|menu| {
            links
                .iter()
                .find(|link| link.menu_name == menu.name && own(link))
        })
        .cloned();
    Ok(MenuChoices {
        links,
        menus,
        revision: current
            .as_ref()
            .and_then(|link| to_item.get(&link.id).copied().flatten()),
        current,
        by_address,
    })
}

/// The "Menu settings" section of the item form, as Drupal's node form has
/// it: "Provide a menu link", the link's title, its parent (a menu, or a link
/// in it) and its weight. Offered to a user who may edit the menus; an
/// existing link to the item fills it in.
pub(crate) async fn menu_element(
    state: &AppState,
    user: &UserContext,
    settings: Option<&serde_json::Value>,
    item: Option<&Item>,
    action: &str,
) -> Vec<(String, FormElement)> {
    if !user.can(crate::services::site_menu::permission_here()) {
        return Vec::new();
    }
    let stage = match item {
        Some(item) => item.stage_id,
        None => state
            .items()
            .stage_view()
            .await
            .map_or(crate::models::stage::LIVE_STAGE_ID, |view| {
                view.default_stage()
            }),
    };
    let MenuChoices {
        links,
        menus,
        current,
        revision,
        by_address,
    } = match menu_choices(state, settings, item, stage).await {
        Ok(choices) => choices,
        Err(e) => {
            tracing::warn!(error = %e, "menu links for the item form failed");
            return Vec::new();
        }
    };
    let current = current.as_ref();
    let Some(first) = menus.first() else {
        return Vec::new();
    };

    // Each menu's links as the menu admin lists them, in tree order and
    // indented by depth, without the item's own link and the links under it.
    let mut parents: Vec<(String, String)> = Vec::new();
    for menu in &menus {
        let name = &menu.name;
        parents.push((format!("{name}:"), format!("<{}>", menu.label)));
        let in_menu: Vec<crate::models::MenuLink> = links
            .iter()
            .filter(|l| l.menu_name == *name)
            .cloned()
            .collect();
        for option in super::admin_menu::parent_options(&in_menu, current.map(|c| c.id)) {
            parents.push((
                format!("{name}:{}", option.id),
                format!("— {}", option.label),
            ));
        }
    }
    let mut parent_value = current.map_or_else(|| format!("{}:", first.name), under);
    // One text more at the most, for the note below and this.
    let stays = current.is_some() && !parents.iter().any(|(value, _)| *value == parent_value);
    let text = if stays || !by_address.is_empty() {
        Some(super::admin_nav::AdminText::for_page(state, user, action).await)
    } else {
        None
    };
    if let (true, Some(current), Some(text)) = (stays, current, &text) {
        // Its menu's own choice comes first, and this after it.
        let top = format!("{}:", current.menu_name);
        let at = parents
            .iter()
            .position(|(value, _)| *value == top)
            .map_or(parents.len(), |at| at + 1);
        parent_value = format!("{top}{STAYS_UNDER}");
        let label = text.plain(STAYS_UNDER_LABEL, &[]);
        parents.insert(at, (parent_value.clone(), format!("— {label}")));
    }

    let shown = current.map(|link| ShownLink {
        revision: revision.map(|id| id.to_string()).unwrap_or_default(),
        weight: link.weight,
        place: parent_value.clone(),
        title: link.title.clone(),
    });
    let mut fieldset = FormElement::fieldset()
        .title("Menu settings")
        .weight(crate::content::STATUS_WEIGHT + 7)
        .attribute("id", "menu-settings")
        .child(
            "menu_enabled",
            FormElement::checkbox()
                .title("Provide a menu link")
                .default_value(current.is_some())
                .weight(0),
        )
        .child(
            "menu_title",
            FormElement::textfield()
                .title("Menu link title")
                .description("Leave empty to use the title.")
                .default_value(current.map(|c| c.title.clone()).unwrap_or_default())
                .weight(1),
        )
        .child(
            "menu_parent",
            FormElement::select(parents)
                .data_options()
                .title("Parent link")
                .default_value(parent_value)
                .weight(2),
        )
        .child(
            "menu_weight",
            FormElement::input("number")
                .title("Weight")
                .description("Links with a lower weight are listed first.")
                .default_value(current.map(|c| c.weight).unwrap_or(0).to_string())
                .weight(3),
        )
        .child(
            MENU_RENDERED,
            FormElement::hidden().default_value("1").weight(4),
        )
        .child(
            MENU_LINK_SHOWN,
            FormElement::hidden()
                .default_value(current.map(|c| c.id.to_string()).unwrap_or_default())
                .weight(5),
        )
        .child(
            MENU_LINK_WAS,
            FormElement::hidden()
                .default_value(shown.map(|shown| shown.posted()).unwrap_or_default())
                .weight(5),
        );
    if let Some(text) = text.filter(|_| !by_address.is_empty()) {
        let named = links.iter().filter(|link| by_address.contains(&link.id));
        let notes: String = named
            .map(|link| address_note(&text, &menus, link))
            .collect();
        fieldset = fieldset.child("menu_by_address", FormElement::markup(notes).weight(6));
    }
    vec![("menu".to_string(), fieldset)]
}

/// What the parent select posts for the place `link` has: its menu, and the link it is
/// under.
fn under(link: &crate::models::MenuLink) -> String {
    let parent = link.parent_id.map(|id| id.to_string()).unwrap_or_default();
    format!("{}:{parent}", link.menu_name)
}

/// What the menu settings say of `link`, which leads to the item by an address of it
/// and so is not theirs to change: where it is, and the way to its own form.
fn address_note(
    text: &super::admin_nav::AdminText,
    menus: &[crate::models::Menu],
    link: &crate::models::MenuLink,
) -> String {
    let menu = menus
        .iter()
        .find(|menu| menu.name == link.menu_name)
        .map_or(link.menu_name.as_str(), |menu| menu.label.as_str());
    let said = text.html(
        "This page is also in {menu} as a link to {path}.",
        &[("menu", menu), ("path", &link.path)],
    );
    let change = if link.plugin == crate::plugin::names::CORE {
        format!(
            r#" <a href="/admin/structure/menus/{}/{}/edit">{}</a>"#,
            crate::routes::helpers::html_escape(&link.menu_name),
            link.id,
            text.html("Change the link “{title}”", &[("title", &link.title)])
        )
    } else {
        String::new()
    };
    format!(r#"<p class="form-item__description">{said}{change}</p>"#)
}

/// Apply the menu settings a saved form asked for to `item`: create or update
/// its link (which leads to the item itself, at whatever address it has) when
/// "Provide a menu link" is checked, remove it when unchecked.
/// Nothing when the form did not offer the settings, or the user may not edit
/// the menus. The item is already saved, so a change that cannot be made is
/// not an error for the save: it leaves the link as it was and tells the
/// editor on the page they land on.
pub(crate) async fn apply_menu(
    state: &AppState,
    session: &tower_sessions::Session,
    user: &UserContext,
    item: &Item,
    posted: &PostedForm,
) {
    if !posted.contains(MENU_RENDERED) || !user.can(crate::services::site_menu::permission_here()) {
        return;
    }
    if let Err(problem) = save_menu_link(state, item, posted).await {
        let text = match problem {
            MenuProblem::Refused(reason) => {
                let saved = "The menu link could not be saved: {reason}";
                super::flash::set(
                    session,
                    super::flash::Level::Warning,
                    crate::i18n::UiMessage::new(saved).arg("reason", reason),
                )
                .await;
                return;
            }
            MenuProblem::ChangedMeanwhile => {
                "The menu link was not changed: it was changed elsewhere while the form was open."
            }
            MenuProblem::ParentGone => {
                "The menu link was not changed: the parent link chosen is no longer available."
            }
            MenuProblem::OnLive => {
                "The menu link was not changed: it is on Live, and an edit in a stage does not change Live."
            }
            MenuProblem::Failed(e) => {
                tracing::warn!(error = %e, item_id = %item.id, "failed to save the item's menu link");
                "The menu link could not be saved."
            }
        };
        super::flash::set(session, super::flash::Level::Warning, text).await;
    }
}

/// Why a form's menu settings were not applied.
enum MenuProblem {
    /// The item's link is not the one the form showed.
    ChangedMeanwhile,
    /// The parent chosen is not a link the item's link can go under (any
    /// more): deleted, in another menu, or the link's own or one under it.
    ParentGone,
    /// The item's link is on Live and the save is in a stage (B441): a
    /// stage never changes Live.
    OnLive,
    /// The menu takes no such link: it has all the levels or all the links it may
    /// have, as the reason says.
    Refused(String),
    /// Reading or writing the links failed.
    Failed(anyhow::Error),
}

impl MenuProblem {
    /// A failed write: the link or its parent was changed while the form was saved, or
    /// the database failed.
    fn of_write(error: anyhow::Error) -> Self {
        if error.downcast_ref::<RevisionChanged>().is_some() {
            return Self::ChangedMeanwhile;
        }
        if crate::models::menu_link::ParentProblem::of_error(&error).is_some() {
            return Self::ParentGone;
        }
        let reason = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<crate::content::InvalidFieldValues>())
            .map(|refused| {
                let reasons: Vec<&str> = refused.0.iter().map(|e| e.message.as_str()).collect();
                reasons.join(" ")
            });
        match reason {
            Some(reason) => Self::Refused(reason),
            None => Self::Failed(error),
        }
    }
}

/// The write [`apply_menu`] makes, or why it made none.
async fn save_menu_link(
    state: &AppState,
    item: &Item,
    posted: &PostedForm,
) -> Result<(), MenuProblem> {
    let row = crate::models::ItemType::find_by_type(state.db(), &item.item_type)
        .await
        .map_err(MenuProblem::Failed)?;
    let MenuChoices {
        links,
        menus,
        current,
        revision,
        by_address: _,
    } = menu_choices(
        state,
        row.as_ref().map(|row| &row.settings),
        Some(item),
        item.stage_id,
    )
    .await
    .map_err(MenuProblem::Failed)?;
    let shown = posted
        .get(MENU_LINK_SHOWN)
        .and_then(|v| Uuid::parse_str(v.trim()).ok());
    let same_link = current.as_ref().map(|c| c.id) == shown;
    let enabled = posted.contains("menu_enabled");
    if let Some(was) = posted.get(MENU_LINK_WAS) {
        // Settings nobody touched leave the menu as it is now, whoever changed it. Those
        // somebody did are about the link the form showed, and no other.
        let was = ShownLink::read(was);
        let left_alone = match &was {
            Some(was) => was.is_left_alone(posted),
            None => !enabled,
        };
        if left_alone {
            return Ok(());
        }
        let as_shown = match (&was, &current) {
            (Some(was), Some(link)) => was.is_still(link, revision),
            (None, None) => true,
            _ => false,
        };
        if !same_link || !as_shown {
            return Err(MenuProblem::ChangedMeanwhile);
        }
    } else if !same_link && (current.is_some() || enabled) {
        // Another link than the form showed, or none to change: a second is not made.
        return Err(MenuProblem::ChangedMeanwhile);
    }
    // Asked again by the write, which holds the link.
    let seen = current.as_ref().map(|link| SeenLink {
        id: link.id,
        menu_name: link.menu_name.clone(),
        revision,
    });
    // A save in a stage writes the stage's rows; a link on Live is Live's
    // (B441): a change to it is refused, an unchanged one is left alone.
    let on_live = |link: &crate::models::MenuLink| {
        item.stage_id != crate::models::stage::LIVE_STAGE_ID && link.stage_id != item.stage_id
    };

    if !enabled {
        if let Some(link) = current {
            if on_live(&link) {
                return Err(MenuProblem::OnLive);
            }
            state
                .menu_links()
                .delete_seen(link.id, seen.as_ref())
                .await
                .map_err(MenuProblem::of_write)?;
        }
        return Ok(());
    }

    let title = posted
        .get("menu_title")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(|| item.title.clone(), str::to_string);
    let (menu, parent) = posted
        .get("menu_parent")
        .and_then(|v| v.split_once(':'))
        .ok_or(MenuProblem::ParentGone)?;
    let menu = menus
        .iter()
        .map(|menu| menu.name.as_str())
        .find(|m| *m == menu)
        .ok_or(MenuProblem::ParentGone)?;
    // A parent must be a link of the chosen menu, on Live or the item's stage
    // (the only ones `menu_choices` reads), and neither the item's own
    // link nor one under it, which would make a cycle (the menu admin refuses
    // the same). An empty parent is the top of the menu.
    let own_subtree = current
        .as_ref()
        .map(|c| super::admin_menu::descendants_of(&links, c.id))
        .unwrap_or_default();
    let parent_id = match parent.trim() {
        "" => None,
        // Where it is now, which the form does not name.
        STAYS_UNDER => {
            let stays = current.as_ref().filter(|link| link.menu_name == menu);
            stays.ok_or(MenuProblem::ParentGone)?.parent_id
        }
        parent => Some(
            Uuid::parse_str(parent)
                .ok()
                .filter(|p| {
                    !own_subtree.contains(p)
                        && links.iter().any(|l| l.id == *p && l.menu_name == menu)
                })
                .ok_or(MenuProblem::ParentGone)?,
        ),
    };
    let weight = posted
        .get("menu_weight")
        .and_then(|w| w.trim().parse::<i32>().ok())
        .unwrap_or(0);

    let Some(link) = current else {
        // A new link is on the item's stage, so it goes live with the item.
        state
            .menu_links()
            .create_to_page(
                crate::models::CreateMenuLink {
                    menu_name: Some(menu.to_string()),
                    path: format!("/item/{}", item.id),
                    title,
                    parent_id,
                    weight: Some(weight),
                    hidden: None,
                    plugin: None,
                    stage_id: Some(item.stage_id),
                },
                item.id,
            )
            .await
            .map_err(MenuProblem::of_write)?;
        return Ok(());
    };
    if link.menu_name == menu
        && link.title == title
        && link.parent_id == parent_id
        && link.weight == weight
    {
        // Nothing to change: no write, and the menus keep their cache.
        return Ok(());
    }
    if on_live(&link) {
        return Err(MenuProblem::OnLive);
    }
    let moves = link.menu_name != menu;
    if moves {
        // The links under it move with it.
        let subtree: Vec<Uuid> = own_subtree.into_iter().collect();
        state
            .menu_links()
            .move_seen(&subtree, seen.as_ref(), menu)
            .await
            .map_err(MenuProblem::of_write)?;
    }
    state
        .menu_links()
        .update_seen(
            link.id,
            // Asked just now by the move, a write of its own.
            seen.as_ref().filter(|_| !moves),
            crate::models::UpdateMenuLink {
                menu_name: None,
                path: None,
                title: Some(title),
                parent_id: Some(parent_id),
                weight: Some(weight),
                hidden: None,
                plugin: None,
                stage_id: None,
            },
        )
        .await
        .map_err(MenuProblem::of_write)?;
    Ok(())
}

/// A Delete link beside Save on an item's edit form, to `href` (the item's
/// delete confirmation page), for a user who may delete the item; nothing for
/// anyone else. Drupal's edit form offers the same.
pub(crate) async fn delete_link_element(
    state: &AppState,
    user: &UserContext,
    item: &Item,
    href: &str,
    label: &str,
) -> Option<(String, FormElement)> {
    let may = state
        .items()
        .check_access(item, "delete", user)
        .await
        .unwrap_or(false);
    may.then(|| {
        (
            "delete".to_string(),
            FormElement::markup(format!(
                r#"<a href="{}" class="button button--danger">{}</a>"#,
                crate::routes::helpers::html_escape(href),
                crate::routes::helpers::html_escape(label)
            ))
            .weight(crate::content::SUBMIT_WEIGHT + 2),
        )
    })
}

/// The URL alias input, on the add and the edit form alike, so an alias can be
/// given when the item is created and not only afterwards. An existing item's
/// address is filled in: its own, or in `stage` the stage's (BG15x), which is
/// what a save there leaves when the field is sent back unchanged.
pub(crate) async fn url_alias_element(
    state: &AppState,
    item: Option<&Item>,
    stage: Option<Uuid>,
) -> (String, FormElement) {
    let current = match item {
        Some(item) => crate::content::item_alias::value_on(state.db(), item.id, stage)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, item_id = %item.id, "reading the item's address failed");
                String::new()
            }),
        None => String::new(),
    };
    let description = if item.is_some() {
        "Human-readable URL path. Leave empty for default (/item/id)"
    } else {
        "Human-readable URL path. Leave empty for the automatic alias, or /item/id when there is none."
    };
    (
        "url_alias".to_string(),
        FormElement::textfield()
            .title("URL Alias")
            .placeholder("/about-us")
            .description(description)
            .default_value(current)
            .weight(crate::content::LOG_WEIGHT - 10),
    )
}

#[cfg(test)]
mod publishing_tests {
    use super::parse_authored_on;

    #[test]
    fn authored_on_reads_a_datetime_local_value_as_utc() {
        assert_eq!(parse_authored_on("2026-01-02T03:04"), Some(1_767_323_040));
        assert_eq!(
            parse_authored_on("2026-01-02T03:04:05"),
            Some(1_767_323_045)
        );
        assert_eq!(parse_authored_on("yesterday"), None);
        assert_eq!(parse_authored_on("2026-13-02T03:04"), None);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A failed unwrap is the test's failure.
mod tests {
    use super::*;
    use trovato_sdk::types::FieldDefinition;

    #[test]
    fn the_ids_posted_are_read_once_and_no_more_than_the_field_holds() {
        let posted = |many: u128| {
            let ids = (0..many).flat_map(|n| [Uuid::from_u128(n + 1); 2]);
            let ids = ids.enumerate();
            PostedForm(
                ids.map(|(n, id)| (format!("near[{n}]"), id.to_string()))
                    .chain([("near[9999]".to_string(), "no id".to_string())])
                    .collect(),
            )
        };
        let read = |cardinality: i32, many: u128| {
            let field = serde_json::from_value(serde_json::json!({
                "field_name": "near", "field_type": { "RecordReference": "place" },
                "label": "Near", "cardinality": cardinality,
            }));
            let ids = posted_ids(&field.unwrap(), &posted(many));
            let first: Vec<Uuid> = (1..=ids.len() as u128).map(Uuid::from_u128).collect();
            assert_eq!(ids, first, "each once, in order");
            ids.len()
        };
        assert_eq!(read(-1, 3), 3);
        assert_eq!(read(-1, 4000), POSTED_TITLES);
        assert_eq!(read(3, 4000), 3);
        assert_eq!(read(1, 2), 1);
    }

    fn lists(names: &[&str]) -> ContentTypeDefinition {
        ContentTypeDefinition {
            machine_name: "t".to_string(),
            label: "T".to_string(),
            description: String::new(),
            title_label: None,
            fields: names
                .iter()
                .map(|name| {
                    FieldDefinition::new(name, FieldType::Text { max_length: None }).cardinality(-1)
                })
                .collect(),
        }
    }

    fn posted(names: &[&str]) -> PostedForm {
        PostedForm(
            names
                .iter()
                .map(|name| (name.to_string(), String::new()))
                .collect(),
        )
    }

    #[test]
    fn a_form_shown_again_has_room_for_every_value_it_sent() {
        let form = posted(&["title", "_token", "a[0]", "a[2]", "b[1]_part", "other[1]"]);
        let slots = slots(&lists(&["a", "b", "c"]), &form);
        assert_eq!(slots.get("a"), Some(&3), "the second was left out");
        assert_eq!(slots.get("b"), Some(&2));
        assert_eq!(slots.len(), 2);
    }

    #[test]
    fn a_form_has_no_more_slots_than_it_sent_values() {
        let names = ["a", "b", "c", "d"];
        let form = posted(&["a[3]", "b[3]", "c[3]", "d[3]"]);
        let slots = slots(&lists(&names), &form);
        assert_eq!(slots.values().sum::<usize>(), 4, "{slots:?}");
        // A place no form has is past the values sent, the greatest there is too.
        let far = posted(&["a[0]", &format!("a[{}]", usize::MAX)]);
        assert_eq!(super::slots(&lists(&names), &far).get("a"), Some(&1));
    }
}
