//! The image styles admin (B478h, BL-115): list, add, edit and delete the
//! image styles and image sets the `trovato_image_styles` plugin stores, with
//! a live preview of a style on a sample image and the markup a set emits.
//!
//! Registered only while `trovato_image_styles` is enabled; see
//! [`super::gated_plugin_routes`]. Every screen takes `administer image
//! styles`. Every form is built and checked by the form pipeline
//! (`routes::admin_form`), which verifies its CSRF token before anything is
//! written. A save reloads the styles on every server
//! ([`crate::services::image_style::changed`]), so the next derivative
//! address names the new version and a page cached with the old one is
//! redirected to it.

use axum::Form as PostedBody;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::models::User;
use crate::services::image_set::{self, ImageSet};
use crate::services::image_style::{self, Format, ImageEffect, ImageStyle};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

/// The permission every screen here takes, declared by the plugin.
pub const ADMINISTER: &str = "administer image styles";

/// The list, under which every screen hangs.
const BASE: &str = "/admin/config/image-styles";

/// The style add and edit form.
const STYLE_FORM_ID: &str = "image_style_form";

/// The set add and edit form.
const SET_FORM_ID: &str = "image_set_form";

/// The form that confirms deleting a style or a set.
const DELETE_FORM_ID: &str = "image_style_delete_form";

/// How many effects a style's form offers at least: one slot more is
/// offered for each effect a stored style has beyond them, so no save drops
/// one.
const EFFECT_SLOTS: usize = 4;

/// The most effects a style's form reads and a preview draws.
const MAX_EFFECTS: usize = 16;

/// The image styles admin routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(list))
        .route(&format!("{BASE}/preview"), get(preview))
        .route(
            &format!("{BASE}/add"),
            get(add_style_form).post(add_style_submit),
        )
        .route(
            &format!("{BASE}/{{name}}/edit"),
            get(edit_style_form).post(edit_style_submit),
        )
        .route(
            &format!("{BASE}/{{name}}/delete"),
            get(delete_style_form).post(delete_style_submit),
        )
        .route(
            &format!("{BASE}/sets/add"),
            get(add_set_form).post(add_set_submit),
        )
        .route(
            &format!("{BASE}/sets/{{name}}/edit"),
            get(edit_set_form).post(edit_set_submit),
        )
        .route(
            &format!("{BASE}/sets/{{name}}/delete"),
            get(delete_set_form).post(delete_set_submit),
        )
}

// =============================================================================
// The list
// =============================================================================

/// A style as the list shows it.
#[derive(Debug, Serialize)]
struct StyleRow {
    name: String,
    label: String,
    /// Each effect, `scale 500 × auto`.
    effects: Vec<String>,
    /// The format it writes, `None` keeping the original's.
    format: Option<&'static str>,
    /// The version its derivative addresses carry.
    version: String,
}

/// A set as the list shows it.
#[derive(Debug, Serialize)]
struct SetRow {
    name: String,
    label: String,
    widths: String,
    formats: String,
    ratio: String,
    fit: String,
    fallback_width: i32,
}

/// One effect in words, for the list: `scale 500 × auto`.
fn effect_summary(effect: &ImageEffect) -> String {
    let dim = |v: Option<u32>| v.map_or_else(|| "auto".to_string(), |v| v.to_string());
    match effect.effect_type.as_str() {
        "desaturate" => "desaturate".to_string(),
        kind => format!("{kind} {} × {}", dim(effect.width), dim(effect.height)),
    }
}

fn style_row(style: &ImageStyle) -> StyleRow {
    let effects = style.parsed_effects().unwrap_or_default();
    StyleRow {
        name: style.name.clone(),
        label: style.label.clone(),
        effects: effects.iter().map(effect_summary).collect(),
        format: effects
            .iter()
            .rev()
            .find_map(|e| e.output_format.as_deref().and_then(Format::parse))
            .map(Format::token),
        version: image_style::version(&effects),
    }
}

fn set_row(set: &ImageSet) -> SetRow {
    SetRow {
        name: set.name.clone(),
        label: set.label.clone(),
        widths: join_widths(&set.widths),
        formats: set.formats.join(", "),
        ratio: set.ratio.clone(),
        fit: set.fit.clone(),
        fallback_width: set.fallback_width,
    }
}

fn join_widths(widths: &[u32]) -> String {
    widths
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// GET /admin/config/image-styles: every style and every set.
async fn list(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    // Read from the tables, not the registry: the list shows what is
    // stored even before this server's reload.
    let styles = match image_style::list_styles(state.db()).await {
        Ok(styles) => styles,
        Err(e) => {
            tracing::error!(error = %e, "failed to list image styles");
            return render_server_error("Failed to load image styles.");
        }
    };
    let sets = match image_set::list(state.db()).await {
        Ok(sets) => sets,
        Err(e) => {
            tracing::error!(error = %e, "failed to list image sets");
            return render_server_error("Failed to load image sets.");
        }
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let mut context = tera::Context::new();
    context.insert("styles", &styles.iter().map(style_row).collect::<Vec<_>>());
    context.insert("sets", &sets.iter().map(set_row).collect::<Vec<_>>());
    context.insert("path", BASE);
    render_admin_template(&state, &viewer, "admin/image-styles.html", context).await
}

// =============================================================================
// The sample image and the preview
// =============================================================================

/// The image the previews draw: the newest image in the file store the
/// viewer uploaded, else the newest one they may be served (ties broken by
/// id, so the choice is one image), as `(uri, mime, width, height)`. `None`
/// on a site with none. The viewer's own come first because others' recent
/// uploads, often not yet theirs to see, would crowd them out of the rows
/// read.
async fn sample(
    state: &AppState,
    user: &User,
) -> Option<(String, String, Option<i32>, Option<i32>)> {
    let rows: Vec<(String, String, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT uri, filemime, width, height FROM file_managed \
         WHERE filemime LIKE 'image/%' AND uri LIKE 'local://%' \
         ORDER BY (owner_id = $1) IS TRUE DESC, created DESC, id DESC LIMIT 20",
    )
    .bind(user.id)
    .fetch_all(state.db())
    .await
    .ok()?;
    let viewer = super::helpers::user_context_for(state, user).await;
    for row in rows {
        let path = row.0.strip_prefix("local://").unwrap_or(&row.0);
        if !crate::routes::file::is_original_upload_path(path) {
            continue;
        }
        if state
            .items()
            .can_serve_file(&row.0, &viewer)
            .await
            .unwrap_or(false)
        {
            return Some(row);
        }
    }
    None
}

/// The query of a live preview: the effects as the form holds them.
#[derive(Debug, serde::Deserialize)]
struct PreviewQuery {
    /// The effect chain, JSON, as [`read_style`] builds it.
    effects: String,
}

/// GET /admin/config/image-styles/preview?effects=[...]: the sample image
/// through effects not saved yet, for the live preview. Made on each request
/// and never stored or cached.
async fn preview(
    State(state): State<AppState>,
    session: Session,
    Query(query): Query<PreviewQuery>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let Ok(effects) = serde_json::from_str::<Vec<ImageEffect>>(&query.effects) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if effects.len() > MAX_EFFECTS
        || effects
            .iter()
            .any(|e| !image_style::EFFECT_TYPES.contains(&e.effect_type.as_str()))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(service) = state.image_styles() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some((uri, ..)) = sample(&state, &user).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(Some(original)) = state.files().load_file_data(&uri).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let format = image_style::output_format(&effects, &uri);
    let Ok(_permit) = service.acquire_processing_permit().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let svc = service.clone();
    match tokio::task::spawn_blocking(move || svc.process(&original, &effects, format)).await {
        Ok(Ok(bytes)) => (
            [
                (header::CONTENT_TYPE, format.mime()),
                (header::CACHE_CONTROL, "private, no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        _ => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}

// =============================================================================
// Styles
// =============================================================================

/// What the style form's fields hold.
#[derive(Debug, Default, Clone)]
struct StyleValues {
    name: String,
    label: String,
    /// `(type, width, height)` per slot; an empty type is an unused slot.
    effects: Vec<(String, String, String)>,
    /// The output format token, empty keeping the original's.
    format: String,
}

impl StyleValues {
    fn of(style: &ImageStyle) -> Self {
        let effects = style.parsed_effects().unwrap_or_default();
        Self {
            name: style.name.clone(),
            label: style.label.clone(),
            format: effects
                .iter()
                .rev()
                .find_map(|e| e.output_format.clone())
                .unwrap_or_default(),
            effects: effects
                .iter()
                .map(|e| {
                    (
                        e.effect_type.clone(),
                        e.width.map(|w| w.to_string()).unwrap_or_default(),
                        e.height.map(|h| h.to_string()).unwrap_or_default(),
                    )
                })
                .collect(),
        }
    }
}

/// The format choices: keep the original's, or one the encoder writes.
fn format_options() -> Vec<(String, String)> {
    let mut options = vec![(String::new(), "Keep the original's format".to_string())];
    options.extend(Format::ALL.iter().map(|f| {
        (
            f.token().to_string(),
            match f {
                Format::Avif => "AVIF",
                Format::Webp => "WebP (lossless)",
                Format::Jpeg => "JPEG",
                Format::Png => "PNG",
            }
            .to_string(),
        )
    }));
    options
}

/// A number field for a pixel size.
fn pixels(title: &str, value: &str) -> FormElement {
    FormElement::input("number")
        .title(title)
        .default_value(value.to_string())
        .attribute("min", "1")
        .attribute("max", image_style::MAX_DIMENSION.to_string())
        .attribute("inputmode", "numeric")
}

/// The style add and edit form.
fn style_form(action: &str, values: &StyleValues, editing: bool, cancel: String) -> Form {
    let mut form = Form::new(STYLE_FORM_ID).action(action);
    if !editing {
        form = form.element(
            "name",
            FormElement::textfield()
                .title("Machine name")
                .description(
                    "Lowercase letters, digits, underscores and hyphens. Used in the address of \
                     every image in this style; it cannot be changed later.",
                )
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .default_value(values.name.clone())
                .required()
                .weight(0),
        );
    }
    form = form.element(
        "label",
        FormElement::textfield()
            .title("Label")
            .default_value(values.label.clone())
            .required()
            .weight(1),
    );
    let mut types = vec![(String::new(), "None".to_string())];
    types.extend(
        image_style::EFFECT_TYPES
            .iter()
            .map(|t| ((*t).to_string(), capitalised(t))),
    );
    for slot in 0..values.effects.len().clamp(EFFECT_SLOTS, MAX_EFFECTS) {
        let (kind, width, height) = values.effects.get(slot).cloned().unwrap_or_default();
        let n = slot + 1;
        form = form.element(
            format!("effect_{n}"),
            FormElement::fieldset()
                .title(format!("Effect {n}"))
                .attribute("class", "image-style-effect")
                .child(
                    format!("effect_{n}_type"),
                    FormElement::select(types.clone())
                        .title("Effect")
                        .description(if slot == 0 {
                            "Scale keeps the shape; crop fills the size and cuts the rest away \
                             around the centre; resize stretches to the size; desaturate makes \
                             the image grey."
                        } else {
                            ""
                        })
                        .default_value(kind)
                        .weight(0),
                )
                .child(
                    format!("effect_{n}_width"),
                    pixels("Width", &width).weight(1),
                )
                .child(
                    format!("effect_{n}_height"),
                    pixels("Height", &height).weight(2),
                )
                .weight(2 + slot as i32),
        );
    }
    form.element(
        "output_format",
        FormElement::select(format_options())
            .title("Output format")
            .description(
                "The format every image in this style is written and served in. Keeping the \
                 original's leaves a PNG a PNG.",
            )
            .default_value(values.format.clone())
            .weight(10),
    )
    .element(
        "op",
        FormElement::submit(if editing {
            "Save style"
        } else {
            "Create style"
        })
        .suffix(cancel)
        .weight(20),
    )
}

/// `scale` as `Scale`.
fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

/// A posted pixel size: `None` for blank, `Err` for anything not 1 to 4096.
fn read_pixels(text: &str) -> Result<Option<u32>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<u32>() {
        Ok(v) if (1..=image_style::MAX_DIMENSION).contains(&v) => Ok(Some(v)),
        _ => Err(()),
    }
}

/// What the style form posted, its effect chain, and every reason it cannot
/// be saved.
fn read_style(
    posted: &PostedForm,
    editing: bool,
) -> (StyleValues, Vec<ImageEffect>, Vec<ValidationError>) {
    let get = |k: &str| posted.get(k).unwrap_or_default().trim().to_string();
    let mut values = StyleValues {
        name: get("name"),
        label: get("label"),
        format: get("output_format"),
        effects: Vec::new(),
    };
    let mut errors = Vec::new();
    if !editing {
        let name = values.name.as_str();
        if !crate::routes::image_style::is_style_name(name)
            || name.bytes().any(|b| b.is_ascii_uppercase())
        {
            errors.push(ValidationError::field(
                "name",
                "The machine name must be lowercase letters, digits, underscores and hyphens.",
            ));
        } else if image_style::is_synthesised_name(name) {
            errors.push(ValidationError::field(
                "name",
                "That name is one the site makes itself (a width, or a width of an image set). Choose another.",
            ));
        }
    }
    if values.label.is_empty() {
        errors.push(ValidationError::field("label", "The label is required."));
    }
    let format = match values.format.as_str() {
        "" => None,
        token => match Format::parse(token).filter(|f| f.token() == token) {
            Some(f) => Some(f),
            None => {
                errors.push(ValidationError::field(
                    "output_format",
                    "Choose an output format.",
                ));
                None
            }
        },
    };
    let mut effects = Vec::new();
    // Every slot the form drew: the first four, and any more it offered.
    for n in (1..=MAX_EFFECTS)
        .take_while(|n| *n <= EFFECT_SLOTS || posted.get(&format!("effect_{n}_type")).is_some())
    {
        let kind = get(&format!("effect_{n}_type"));
        let width_text = get(&format!("effect_{n}_width"));
        let height_text = get(&format!("effect_{n}_height"));
        values
            .effects
            .push((kind.clone(), width_text.clone(), height_text.clone()));
        if kind.is_empty() {
            continue;
        }
        if !image_style::EFFECT_TYPES.contains(&kind.as_str()) {
            errors.push(ValidationError::field(
                format!("effect_{n}_type"),
                "Choose an effect.",
            ));
            continue;
        }
        let size = |text: &str, field: &str, errors: &mut Vec<ValidationError>| {
            read_pixels(text).unwrap_or_else(|()| {
                errors.push(ValidationError::field(
                    field.to_string(),
                    format!("A size must be 1 to {} pixels.", image_style::MAX_DIMENSION),
                ));
                None
            })
        };
        let width = size(&width_text, &format!("effect_{n}_width"), &mut errors);
        let height = size(&height_text, &format!("effect_{n}_height"), &mut errors);
        match kind.as_str() {
            "scale" if width.is_none() && height.is_none() => {
                errors.push(ValidationError::field(
                    format!("effect_{n}_width"),
                    "A scale needs a width, a height or both.",
                ));
            }
            "crop" | "resize" if width.is_none() || height.is_none() => {
                errors.push(ValidationError::field(
                    format!("effect_{n}_width"),
                    "A crop or a resize needs a width and a height.",
                ));
            }
            _ => {}
        }
        let (width, height) = if kind == "desaturate" {
            (None, None)
        } else {
            (width, height)
        };
        effects.push(ImageEffect {
            effect_type: kind,
            width,
            height,
            output_format: None,
        });
    }
    if effects.is_empty() {
        errors.push(ValidationError::field(
            "effect_1_type",
            "Choose at least one effect.",
        ));
    }
    if let (Some(format), Some(last)) = (format, effects.last_mut()) {
        last.output_format = Some(format.token().to_string());
    }
    (values, effects, errors)
}

/// A Cancel link back to the list, in `user`'s admin language on `path`.
async fn cancel_link(state: &AppState, user: &User, path: &str) -> String {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, path).await;
    format!(
        r#"<a href="{BASE}" class="button button--secondary">{}</a>"#,
        text.html("Cancel", &[])
    )
}

/// Render the style form, adding or editing `editing`.
async fn render_style_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&str>,
    values: &StyleValues,
    errors: &[ValidationError],
) -> Response {
    let action = match editing {
        Some(name) => format!("{BASE}/{name}/edit"),
        None => format!("{BASE}/add"),
    };
    let cancel = cancel_link(state, user, &action).await;
    let form_html = match admin_form::render(
        state,
        session,
        user,
        style_form(&action, values, editing.is_some(), cancel),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let sample = sample(state, user).await;
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("editing", &editing.is_some());
    context.insert("name", &editing.unwrap_or_default());
    context.insert("form", &form_html);
    context.insert("path", &action);
    context.insert("preview_base", &format!("{BASE}/preview"));
    context.insert("has_sample", &sample.is_some());
    // The saved style's own derivative of the sample, beside the live one.
    if let (Some(name), Some((uri, ..))) = (editing, &sample) {
        let path = uri.strip_prefix("local://").unwrap_or(uri);
        context.insert("saved_url", &image_style::derivative_url(name, path));
        context.insert("original_url", &format!("/files/{path}"));
    }
    render_admin_template(state, &viewer, "admin/image-style-form.html", context).await
}

/// GET /admin/config/image-styles/add
async fn add_style_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let values = StyleValues {
        effects: vec![("scale".to_string(), "800".to_string(), String::new())],
        ..StyleValues::default()
    };
    render_style_form(&state, &session, &user, None, &values, &[]).await
}

/// The stored style `name`, or the page that says why it is not there.
async fn load_style(state: &AppState, name: &str) -> Result<ImageStyle, Response> {
    let Some(service) = state.image_styles() else {
        return Err(render_not_found());
    };
    match service.load_style(name).await {
        Ok(Some(style)) => Ok(style),
        Ok(None) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load image style");
            Err(render_server_error("Failed to load the image style."))
        }
    }
}

/// Whether `e` is the unique name refusing a second style or set of a name.
fn is_duplicate_name(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "23505")
}

/// POST /admin/config/image-styles/add
async fn add_style_submit(
    State(state): State<AppState>,
    session: Session,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let (values, effects, errors) = read_style(&posted, false);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, STYLE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_style_form(&state, &session, &user, None, &values, &errors).await;
            }
            Err(Err(response)) => return response,
        };
    let now = chrono::Utc::now().timestamp();
    let done = sqlx::query(
        "INSERT INTO image_style (id, name, label, effects, created, changed) \
         VALUES ($1, $2, $3, $4, $5, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(&values.name)
    .bind(&values.label)
    .bind(serde_json::to_value(&effects).unwrap_or_default())
    .bind(now)
    .execute(state.db())
    .await;
    match done {
        Ok(_) => {
            image_style::changed(state.db(), Vec::new()).await;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Err(e) if is_duplicate_name(&e) => {
            let errors = vec![ValidationError::field(
                "name",
                "A style of that machine name already exists.",
            )];
            render_style_form(&state, &session, &user, None, &values, &errors).await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to create image style");
            render_server_error("Failed to create the image style.")
        }
    }
}

/// GET /admin/config/image-styles/{name}/edit
async fn edit_style_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let style = match load_style(&state, &name).await {
        Ok(style) => style,
        Err(response) => return response,
    };
    render_style_form(
        &state,
        &session,
        &user,
        Some(&style.name),
        &StyleValues::of(&style),
        &[],
    )
    .await
}

/// POST /admin/config/image-styles/{name}/edit
async fn edit_style_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let style = match load_style(&state, &name).await {
        Ok(style) => style,
        Err(response) => return response,
    };
    let (mut values, effects, mut errors) = read_style(&posted, true);
    values.name = style.name.clone();
    // A chain longer than the form can hold (an imported style) is never
    // replaced by the part of it the form showed.
    if style
        .parsed_effects()
        .is_ok_and(|stored| stored.len() > MAX_EFFECTS)
    {
        errors.push(ValidationError::form(format!(
            "This style has more than {MAX_EFFECTS} effects, more than this form holds; change it through a configuration import."
        )));
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, STYLE_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_style_form(
                    &state,
                    &session,
                    &user,
                    Some(&style.name),
                    &values,
                    &errors,
                )
                .await;
            }
            Err(Err(response)) => return response,
        };
    // `changed` only moves forward, so two saves in one second still differ.
    let done = sqlx::query(
        "UPDATE image_style SET label = $2, effects = $3, \
         changed = GREATEST($4, changed + 1) WHERE name = $1",
    )
    .bind(&style.name)
    .bind(&values.label)
    .bind(serde_json::to_value(&effects).unwrap_or_default())
    .bind(chrono::Utc::now().timestamp())
    .execute(state.db())
    .await;
    match done {
        Ok(_) => {
            image_style::changed(state.db(), Vec::new()).await;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update image style");
            render_server_error("Failed to save the image style.")
        }
    }
}

/// The confirmation form that deletes what `action` names.
fn delete_form(action: String, cancel: String) -> Form {
    Form::new(DELETE_FORM_ID).action(action).element(
        "op",
        FormElement::submit("Delete")
            .attribute("class", "button--danger")
            .suffix(cancel)
            .weight(10),
    )
}

/// Render the confirmation that deletes `label` at `action`.
async fn render_delete(
    state: &AppState,
    session: &Session,
    user: &User,
    action: String,
    label: &str,
    kind: &str,
) -> Response {
    let cancel = cancel_link(state, user, &action).await;
    let form_html = match admin_form::render(
        state,
        session,
        user,
        delete_form(action.clone(), cancel),
        &[],
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("label", label);
    context.insert("kind", kind);
    context.insert("form", &form_html);
    context.insert("path", &action);
    render_admin_template(state, &viewer, "admin/image-style-delete.html", context).await
}

/// GET /admin/config/image-styles/{name}/delete
async fn delete_style_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let style = match load_style(&state, &name).await {
        Ok(style) => style,
        Err(response) => return response,
    };
    render_delete(
        &state,
        &session,
        &user,
        format!("{BASE}/{}/delete", style.name),
        &style.label,
        "style",
    )
    .await
}

/// POST /admin/config/image-styles/{name}/delete
async fn delete_style_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    match sqlx::query("DELETE FROM image_style WHERE name = $1")
        .bind(&name)
        .execute(state.db())
        .await
    {
        Ok(done) if done.rows_affected() > 0 => {
            // Its derivatives no longer resolve: the sweep removes them.
            image_style::changed(state.db(), Vec::new()).await;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Ok(_) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete image style");
            render_server_error("Failed to delete the image style.")
        }
    }
}

// =============================================================================
// Sets
// =============================================================================

/// What the set form's fields hold.
#[derive(Debug, Clone)]
struct SetValues {
    name: String,
    label: String,
    widths: String,
    formats: String,
    fallback_width: String,
    ratio: String,
    fit: String,
}

impl Default for SetValues {
    fn default() -> Self {
        Self {
            name: String::new(),
            label: String::new(),
            widths: "480, 800, 1200, 1600".to_string(),
            formats: "avif, original".to_string(),
            fallback_width: "800".to_string(),
            ratio: image_set::RATIO_ORIGINAL.to_string(),
            fit: "scale".to_string(),
        }
    }
}

impl SetValues {
    fn of(set: &ImageSet) -> Self {
        Self {
            name: set.name.clone(),
            label: set.label.clone(),
            widths: join_widths(&set.widths),
            formats: set.formats.join(", "),
            fallback_width: set.fallback_width.to_string(),
            ratio: set.ratio.clone(),
            fit: set.fit.clone(),
        }
    }
}

/// The set add and edit form.
fn set_form(action: &str, values: &SetValues, editing: bool, cancel: String) -> Form {
    let mut form = Form::new(SET_FORM_ID).action(action);
    if !editing {
        form = form.element(
            "name",
            FormElement::textfield()
                .title("Machine name")
                .description(
                    "Lowercase letters, digits and underscores, starting with a letter. Lenses \
                     and looks name the set by it; it cannot be changed later.",
                )
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .default_value(values.name.clone())
                .required()
                .weight(0),
        );
    }
    let mut ratios = vec![(
        image_set::RATIO_ORIGINAL.to_string(),
        "The original's shape".to_string(),
    )];
    ratios.extend(
        crate::theme::tokens::ASPECT_RATIOS
            .iter()
            .filter(|r| **r != "auto")
            .map(|r| ((*r).to_string(), (*r).to_string())),
    );
    form.element(
        "label",
        FormElement::textfield()
            .title("Label")
            .default_value(values.label.clone())
            .required()
            .weight(1),
    )
    .element(
        "widths",
        FormElement::textfield()
            .title("Widths")
            .description(
                "The widths to make, in pixels, separated by commas: 400, 800, 1200. A browser \
                 picks the smallest that fills the space the image has. None wider than the \
                 original is offered.",
            )
            .attribute("inputmode", "numeric")
            .default_value(values.widths.clone())
            .required()
            .weight(2),
    )
    .element(
        "formats",
        FormElement::textfield()
            .title("Formats, in preference order")
            .description(
                "Separated by commas, from avif, webp, jpeg, png and original (the original's \
                 own format). The last is what every browser can show; each before it is \
                 offered first to a browser that reads it.",
            )
            .attribute("spellcheck", "false")
            .default_value(values.formats.clone())
            .required()
            .weight(3),
    )
    .element(
        "fallback_width",
        pixels("Fallback width", &values.fallback_width)
            .description("The width shown by a browser that reads no list of widths.")
            .required()
            .weight(4),
    )
    .element(
        "ratio",
        FormElement::select(ratios)
            .title("Ratio")
            .default_value(values.ratio.clone())
            .weight(5),
    )
    .element(
        "fit",
        FormElement::select(vec![
            (
                "scale".to_string(),
                "Scale: keep the whole picture".to_string(),
            ),
            (
                "crop".to_string(),
                "Crop: cut the picture to the ratio around its centre".to_string(),
            ),
        ])
        .title("Fit")
        .default_value(values.fit.clone())
        .weight(6),
    )
    .element(
        "op",
        FormElement::submit(if editing { "Save set" } else { "Create set" })
            .suffix(cancel)
            .weight(20),
    )
}

/// What the set form posted, the set it describes, and every reason it
/// cannot be saved.
fn read_set(
    posted: &PostedForm,
    name: Option<&str>,
) -> (SetValues, ImageSet, Vec<ValidationError>) {
    let get = |k: &str| posted.get(k).unwrap_or_default().trim().to_string();
    let values = SetValues {
        name: name.map_or_else(|| get("name"), str::to_string),
        label: get("label"),
        widths: get("widths"),
        formats: get("formats"),
        fallback_width: get("fallback_width"),
        ratio: get("ratio"),
        fit: get("fit"),
    };
    let mut errors = Vec::new();
    let mut widths = Vec::new();
    for part in values
        .widths
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match read_pixels(part) {
            Ok(Some(w)) => widths.push(w),
            _ => {
                errors.push(ValidationError::field(
                    "widths",
                    format!(
                        "Every width must be a whole number of 1 to {} pixels.",
                        image_style::MAX_DIMENSION
                    ),
                ));
                break;
            }
        }
    }
    widths.sort_unstable();
    widths.dedup();
    let formats: Vec<String> = values
        .formats
        .split(',')
        .map(|f| f.trim().to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .map(|f| if f == "jpg" { "jpeg".to_string() } else { f })
        .collect();
    let set = ImageSet {
        id: Uuid::nil(),
        name: values.name.clone(),
        label: values.label.clone(),
        widths,
        formats,
        fallback_width: values.fallback_width.parse().unwrap_or(0),
        ratio: values.ratio.clone(),
        fit: values.fit.clone(),
        created: 0,
        changed: 0,
    };
    // Each refusal on the field it is about.
    for (field, message) in set.validate() {
        if !errors
            .iter()
            .any(|e: &ValidationError| e.field.as_deref() == Some(field))
        {
            errors.push(ValidationError::field(field, message));
        }
    }
    (values, set, errors)
}

/// The sample image's `<picture>` through `set`, and its markup, for the
/// set's preview. `None` without a sample.
async fn set_preview(
    state: &AppState,
    user: &User,
    set: &ImageSet,
    page_path: &str,
) -> Option<(String, String)> {
    let (uri, mime, width, height) = sample(state, user).await?;
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, page_path).await;
    let alt = text.plain("A sample image", &[]);
    let path = uri.strip_prefix("local://").unwrap_or(&uri).to_string();
    let file = image_set::PictureFile {
        path: &path,
        mime: &mime,
        width: width.and_then(|w| u32::try_from(w).ok()),
        height: height.and_then(|h| u32::try_from(h).ok()),
    };
    let html = image_set::picture(set, &file, "(min-width: 768px) 50vw, 100vw").html(
        &alt,
        image_set::Priority::Lazy,
        None,
    );
    // The markup as a reader sees it: one element a line.
    let pretty = html.replace("><", ">\n<");
    Some((html, pretty))
}

/// Render the set form, adding or editing `editing`.
async fn render_set_form(
    state: &AppState,
    session: &Session,
    user: &User,
    editing: Option<&ImageSet>,
    values: &SetValues,
    errors: &[ValidationError],
) -> Response {
    let action = match editing {
        Some(set) => format!("{BASE}/sets/{}/edit", set.name),
        None => format!("{BASE}/sets/add"),
    };
    let cancel = cancel_link(state, user, &action).await;
    let form_html = match admin_form::render(
        state,
        session,
        user,
        set_form(&action, values, editing.is_some(), cancel),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let viewer = super::helpers::user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("editing", &editing.is_some());
    context.insert("name", &editing.map(|s| s.name.clone()).unwrap_or_default());
    context.insert("form", &form_html);
    context.insert("path", &action);
    if let Some(set) = editing
        && let Some((html, markup)) = set_preview(state, user, set, &action).await
    {
        context.insert("preview_html", &html);
        context.insert("preview_markup", &markup);
    }
    render_admin_template(state, &viewer, "admin/image-set-form.html", context).await
}

/// The stored set `name`, or the page that says why it is not there.
async fn load_set(state: &AppState, name: &str) -> Result<ImageSet, Response> {
    match image_set::list(state.db()).await {
        Ok(sets) => sets
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(render_not_found),
        Err(e) => {
            tracing::error!(error = %e, "failed to load image set");
            Err(render_server_error("Failed to load the image set."))
        }
    }
}

/// GET /admin/config/image-styles/sets/add
async fn add_set_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    render_set_form(&state, &session, &user, None, &SetValues::default(), &[]).await
}

/// POST /admin/config/image-styles/sets/add
async fn add_set_submit(
    State(state): State<AppState>,
    session: Session,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let (values, set, errors) = read_set(&posted, None);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, SET_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_set_form(&state, &session, &user, None, &values, &errors).await;
            }
            Err(Err(response)) => return response,
        };
    let now = chrono::Utc::now().timestamp();
    let done = sqlx::query(
        "INSERT INTO image_set (id, name, label, widths, formats, fallback_width, ratio, fit, created, changed) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)",
    )
    .bind(Uuid::now_v7())
    .bind(&set.name)
    .bind(&set.label)
    .bind(serde_json::json!(set.widths))
    .bind(serde_json::json!(set.formats))
    .bind(set.fallback_width)
    .bind(&set.ratio)
    .bind(&set.fit)
    .bind(now)
    .execute(state.db())
    .await;
    match done {
        Ok(_) => {
            image_style::changed(state.db(), vec![format!("image_set:{}", set.name)]).await;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Err(e) if is_duplicate_name(&e) => {
            let errors = vec![ValidationError::field(
                "name",
                "A set of that machine name already exists.",
            )];
            render_set_form(&state, &session, &user, None, &values, &errors).await
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to create image set");
            render_server_error("Failed to create the image set.")
        }
    }
}

/// GET /admin/config/image-styles/sets/{name}/edit
async fn edit_set_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let set = match load_set(&state, &name).await {
        Ok(set) => set,
        Err(response) => return response,
    };
    render_set_form(
        &state,
        &session,
        &user,
        Some(&set),
        &SetValues::of(&set),
        &[],
    )
    .await
}

/// POST /admin/config/image-styles/sets/{name}/edit
async fn edit_set_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let stored = match load_set(&state, &name).await {
        Ok(set) => set,
        Err(response) => return response,
    };
    let (values, set, errors) = read_set(&posted, Some(&stored.name));
    let form_state = match admin_form::check(&state, &session, &user, &posted, SET_FORM_ID, errors)
        .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_set_form(&state, &session, &user, Some(&stored), &values, &errors).await;
        }
        Err(Err(response)) => return response,
    };
    let done = sqlx::query(
        "UPDATE image_set SET label = $2, widths = $3, formats = $4, fallback_width = $5, \
         ratio = $6, fit = $7, changed = GREATEST($8, changed + 1) WHERE name = $1",
    )
    .bind(&stored.name)
    .bind(&set.label)
    .bind(serde_json::json!(set.widths))
    .bind(serde_json::json!(set.formats))
    .bind(set.fallback_width)
    .bind(&set.ratio)
    .bind(&set.fit)
    .bind(chrono::Utc::now().timestamp())
    .execute(state.db())
    .await;
    match done {
        Ok(_) => {
            image_style::changed(state.db(), vec![format!("image_set:{}", stored.name)]).await;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to update image set");
            render_server_error("Failed to save the image set.")
        }
    }
}

/// GET /admin/config/image-styles/sets/{name}/delete
async fn delete_set_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let set = match load_set(&state, &name).await {
        Ok(set) => set,
        Err(response) => return response,
    };
    render_delete(
        &state,
        &session,
        &user,
        format!("{BASE}/sets/{}/delete", set.name),
        &set.label,
        "set",
    )
    .await
}

/// POST /admin/config/image-styles/sets/{name}/delete
async fn delete_set_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    PostedBody(pairs): PostedBody<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, ADMINISTER).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    match sqlx::query("DELETE FROM image_set WHERE name = $1")
        .bind(&name)
        .execute(state.db())
        .await
    {
        Ok(done) if done.rows_affected() > 0 => {
            // A look naming it draws `content` from now on.
            image_style::changed(state.db(), vec![format!("image_set:{name}")]).await;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(BASE).into_response()
        }
        Ok(_) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete image set");
            render_server_error("Failed to delete the image set.")
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn posted(pairs: &[(&str, &str)]) -> PostedForm {
        PostedForm(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    #[test]
    fn a_style_form_reads_its_effects_and_format() {
        let (values, effects, errors) = read_style(
            &posted(&[
                ("name", "b478h_wide"),
                ("label", "Wide"),
                ("effect_1_type", "scale"),
                ("effect_1_width", "1200"),
                ("effect_2_type", "desaturate"),
                ("effect_2_width", "99"),
                ("output_format", "webp"),
            ]),
            false,
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(values.name, "b478h_wide");
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].width, Some(1200));
        assert_eq!(effects[1].width, None, "desaturate has no size");
        assert_eq!(effects[1].output_format.as_deref(), Some("webp"));
    }

    #[test]
    fn a_style_form_refuses_what_cannot_be_made() {
        let (_, _, errors) = read_style(
            &posted(&[
                ("name", "w400"),
                ("label", ""),
                ("effect_1_type", "crop"),
                ("effect_1_width", "100"),
                ("effect_2_type", "scale"),
                ("effect_2_width", "9000"),
                ("output_format", "gif"),
            ]),
            false,
        );
        let fields: Vec<_> = errors.iter().filter_map(|e| e.field.clone()).collect();
        for field in [
            "name",
            "label",
            "effect_1_width",
            "effect_2_width",
            "output_format",
        ] {
            assert!(fields.iter().any(|f| f == field), "{field}: {errors:?}");
        }
        let (_, _, errors) = read_style(&posted(&[("name", "x"), ("label", "X")]), false);
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("at least one effect"))
        );
    }

    #[test]
    fn a_set_form_reads_and_validates() {
        let (_, set, errors) = read_set(
            &posted(&[
                ("name", "gallery_wide"),
                ("label", "Gallery"),
                ("widths", "800, 400, 400"),
                ("formats", "AVIF, jpg"),
                ("fallback_width", "800"),
                ("ratio", "16:9"),
                ("fit", "crop"),
            ]),
            None,
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(set.widths, vec![400, 800]);
        assert_eq!(set.formats, vec!["avif".to_string(), "jpeg".to_string()]);
        let (_, _, errors) = read_set(
            &posted(&[
                ("name", "W"),
                ("label", "L"),
                ("widths", "400, big"),
                ("formats", "gif"),
                ("fallback_width", "0"),
                ("ratio", "original"),
                ("fit", "crop"),
            ]),
            None,
        );
        let fields: Vec<_> = errors.iter().filter_map(|e| e.field.clone()).collect();
        for field in ["name", "widths", "formats", "fallback_width", "fit"] {
            assert!(fields.iter().any(|f| f == field), "{field}: {errors:?}");
        }
    }
}
