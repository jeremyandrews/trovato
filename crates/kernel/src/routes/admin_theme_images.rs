//! The images form of the appearance page (themes part (j)): the logo, the
//! dark mode logo, the header image and the favicon of the theme the site
//! wears.
//!
//! The form is on `/admin/appearance` and on the customise screen, and posts
//! to `/admin/appearance/images`, which returns to the one it came from. This
//! file reads the parts, checks each at its own control, stores the files
//! through `FileService`, and hands them to the `theme_images_set` tool, which
//! makes the media items and writes the settings in one transaction. A file
//! whose save was refused is deleted.

use crate::routes::routing::post;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension, Multipart, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use super::admin_customise::{Themer, customise_url, draw, images_refused, require_themer};
use super::{admin_appearance, admin_form, flash, web_tool};
use crate::content::submission::PostedForm;
use crate::file::service::resolve_mime_type;
use crate::form::ValidationError;
use crate::models::tenant::TenantContext;
use crate::state::AppState;
use crate::theme::uploads::{self, Slot};
use crate::tools::theme_ops::{THEME_IMAGES_SET, ThemeImageChange, ThemeImagesSetInput};

/// The page the form is on.
const APPEARANCE: &str = "/admin/appearance";
const PATH: &str = "/admin/appearance/images";
const FORM_ID: &str = "theme_images_form";

/// The largest request the form takes. Twice what the four images may come
/// to, so that one file over its own cap is answered at its control.
const BODY_LIMIT: usize = 2 * uploads::MAX_BYTES as usize;

/// The images form's route.
pub fn router() -> Router<AppState> {
    Router::new().route(PATH, post(submit).layer(DefaultBodyLimit::max(BODY_LIMIT)))
}

/// A submission of the form.
#[derive(Default)]
pub(super) struct Submitted {
    /// The parts that are not files.
    fields: Vec<(String, String)>,
    /// The files chosen: the control, the file's name, its declared type and
    /// its bytes.
    files: Vec<(Slot, String, Option<String>, Vec<u8>)>,
}

impl Submitted {
    fn text(&self, name: &str) -> Option<&str> {
        let found = self.fields.iter().find(|(n, _)| n == name);
        found.map(|(_, v)| v.as_str())
    }

    /// Whether it was sent from the customise screen.
    fn on_customise(&self) -> bool {
        self.text("screen") == Some("customise")
    }

    fn alt(&self, slot: Slot) -> &str {
        self.text(&format!("{}_alt", slot.key()))
            .unwrap_or_default()
            .trim()
    }

    fn decorative(&self, slot: Slot) -> bool {
        slot == Slot::HeaderImage && self.text("header_image_decorative").is_some()
    }

    fn remove(&self, slot: Slot) -> bool {
        self.text(&format!("{}_remove", slot.key())).is_some()
    }

    fn file(&self, slot: Slot) -> Option<&(Slot, String, Option<String>, Vec<u8>)> {
        self.files.iter().find(|(s, ..)| *s == slot)
    }
}

/// One image's controls.
#[derive(Serialize)]
struct Control {
    key: &'static str,
    /// The image now shown: its address, width and height.
    current: Option<(String, u32, u32)>,
    alt: String,
    decorative: bool,
    remove: bool,
    accept: String,
}

/// The images form for the theme the site wears, showing `refused`, a
/// submission and its errors, again when there is one. On the customise screen
/// the errors stand at their controls only: that screen has one place that
/// speaks. `None` where the site has no media
/// type to make an image of (its Media plugin is off).
pub(super) async fn form(
    state: &AppState,
    session: &Session,
    who: &Themer,
    refused: Option<(&Submitted, &[ValidationError])>,
    on_customise: bool,
) -> Result<Option<String>, Response> {
    let (submitted, errors) = refused.unzip();
    let errors = errors.unwrap_or_default();
    let unreadable = |e: anyhow::Error| {
        tracing::error!(error = %e, "failed to read the image media type");
        super::helpers::render_server_error("The site's images could not be read.")
    };
    if uploads::image_type(state.db())
        .await
        .map_err(unreadable)?
        .is_none()
    {
        return Ok(None);
    }
    let site = state.theme().site_theme(who.tenant);
    let Some(theme) = state.theme().theme(&site.theme) else {
        return Ok(None);
    };
    let slots: Vec<Control> = Slot::ALL
        .into_iter()
        .filter(|slot| slot.offered(&theme.schema.options))
        .map(|slot| {
            let image = site.images.get(slot);
            Control {
                key: slot.key(),
                current: image.map(|i| (i.src(), i.width, i.height)),
                alt: match submitted {
                    Some(s) => s.alt(slot).to_string(),
                    None => image.map(|i| i.alt.clone()).unwrap_or_default(),
                },
                decorative: match submitted {
                    Some(s) => s.decorative(slot),
                    None => slot == Slot::HeaderImage && site.settings.header_image_decorative,
                },
                remove: submitted.is_some_and(|s| s.remove(slot)),
                accept: slot.mimes().join(","),
            }
        })
        .collect();
    let mut context = tera::Context::new();
    context.insert("theme", &theme.machine_name);
    context.insert("theme_name", &theme.name);
    context.insert("slots", &slots);
    context.insert("errors", errors);
    context.insert("on_customise", &on_customise);
    let form = crate::form::Form::new(FORM_ID)
        .action(PATH)
        .attribute("enctype", "multipart/form-data");
    draw(
        state,
        session,
        who,
        &context,
        "admin/form/theme-images-body.html",
        form,
        if on_customise { &[] } else { errors },
    )
    .await
    .map(Some)
}

/// Read the form's parts.
async fn read(mut parts: Multipart) -> Result<Submitted, Response> {
    let refused = |e: axum::extract::multipart::MultipartError| {
        let too_large = e.status() == StatusCode::PAYLOAD_TOO_LARGE;
        if !too_large {
            tracing::warn!(error = %e, "failed to read the images form");
        }
        let (status, message) = if too_large {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                "The files are too large. A logo may be at most 512 KB, a header image 4 MB and \
                 a favicon 256 KB. Go back and choose smaller files.",
            )
        } else {
            (
                StatusCode::BAD_REQUEST,
                "The files could not be read. Go back and try again.",
            )
        };
        crate::error::AppError::with_status(status, message).into_response()
    };
    let mut submitted = Submitted::default();
    while let Some(part) = parts.next_field().await.map_err(refused)? {
        let name = part.name().unwrap_or_default().to_string();
        let filename = part.file_name().map(str::to_string);
        let mime = part.content_type().map(str::to_string);
        let bytes = part.bytes().await.map_err(refused)?;
        match (Slot::parse(&name), filename) {
            // A file control left empty posts a part with an empty name.
            (Some(slot), Some(filename)) if !filename.is_empty() => {
                if submitted.file(slot).is_none() {
                    submitted.files.push((slot, filename, mime, bytes.to_vec()));
                }
            }
            (Some(_), _) | (None, Some(_)) => {}
            (None, None) => submitted
                .fields
                .push((name, String::from_utf8_lossy(&bytes).into_owned())),
        }
    }
    Ok(submitted)
}

/// What `submitted` asks of each slot the theme offers, and what is wrong
/// with it, each problem at the control it is about.
fn wanted(
    submitted: &Submitted,
    options: &crate::theme::settings::ThemeOptions,
    images: &uploads::ThemeImages,
    decorative_now: bool,
) -> (Vec<ThemeImageChange>, Vec<ValidationError>) {
    let (mut changes, mut errors) = (Vec::new(), Vec::new());
    for slot in Slot::ALL {
        let file = submitted.file(slot);
        if !slot.offered(options) {
            if file.is_some() {
                errors.push(ValidationError::form(slot.not_offered()));
            }
            continue;
        }
        let (alt, decorative) = (submitted.alt(slot), submitted.decorative(slot));
        let change = |remove| ThemeImageChange {
            slot,
            file: None,
            alt: alt.to_string(),
            decorative,
            remove,
        };
        let now = images.get(slot);
        if let Some((.., data)) = file {
            if let Err(message) = slot.check_upload(data) {
                errors.push(ValidationError::field(slot.key(), message));
            }
        } else if submitted.remove(slot) {
            if now.is_some() {
                changes.push(change(true));
            }
            continue;
        } else if now.is_none_or(|i| {
            i.alt == alt && (slot != Slot::HeaderImage || decorative == decorative_now)
        }) {
            // No image there, or nothing said of it that is new.
            continue;
        }
        if let Err(message) = slot.check_alt(alt, decorative) {
            errors.push(ValidationError::field(
                format!("{}_alt", slot.key()),
                message,
            ));
        }
        changes.push(change(false));
    }
    (changes, errors)
}

/// Store the chosen files as the person's temporary uploads and name each in
/// its change. The ids stored so far are in `stored` whatever happens.
async fn store(
    state: &AppState,
    who: &Themer,
    submitted: &Submitted,
    changes: &mut [ThemeImageChange],
    stored: &mut Vec<Uuid>,
) -> Result<(), Result<ValidationError, Response>> {
    for change in changes {
        let slot = change.slot;
        let Some((_, filename, mime, data)) = submitted.file(slot) else {
            continue;
        };
        let mime = resolve_mime_type(mime.as_deref(), filename);
        match state
            .files()
            .upload(who.user.id, filename, &mime, data)
            .await
        {
            Ok(file) => {
                stored.push(file.id);
                change.file = Some(file.id);
            }
            Err(e) => {
                if super::file::upload_error_status(&e) == StatusCode::INTERNAL_SERVER_ERROR {
                    tracing::error!(error = %e, "failed to store a theme image");
                    return Err(Err(super::helpers::render_server_error(
                        "The image could not be stored.",
                    )));
                }
                return Err(Ok(ValidationError::field(slot.key(), e.to_string())));
            }
        }
    }
    Ok(())
}

/// Delete the uploads of a save that was refused.
async fn discard(state: &AppState, stored: &[Uuid]) {
    for id in stored {
        if let Err(error) = state.files().delete(*id).await {
            // Temporary, so the file cleanup takes it later.
            tracing::warn!(%error, file = %id, "a refused theme image was not deleted");
        }
    }
}

/// POST /admin/appearance/images
async fn submit(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    parts: Multipart,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let submitted = match read(parts).await {
        Ok(submitted) => submitted,
        Err(refusal) => return refusal,
    };
    let site = state.theme().site_theme(who.tenant);
    let Some(theme) = state.theme().theme(&site.theme) else {
        return super::helpers::render_not_found();
    };
    let (mut changes, mut errors) = wanted(
        &submitted,
        &theme.schema.options,
        &site.images,
        site.settings.header_image_decorative,
    );
    if submitted.text("theme") != Some(theme.machine_name.as_str()) {
        // The controls were another theme's: what was typed is kept, and the
        // form now shown is the current theme's.
        errors = vec![ValidationError::form(
            "The site's theme changed since this page was opened. Check the images and save again.",
        )];
    }
    let posted = PostedForm(submitted.fields.clone());
    let form_state =
        match admin_form::check(&state, &session, &who.user, &posted, FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return again(&state, &session, &who, &submitted, &errors).await,
            Err(Err(refusal)) => return refusal,
        };

    let mut stored = Vec::new();
    if let Err(refusal) = store(&state, &who, &submitted, &mut changes, &mut stored).await {
        discard(&state, &stored).await;
        return match refusal {
            Ok(error) => again(&state, &session, &who, &submitted, &[error]).await,
            Err(response) => response,
        };
    }
    if !changes.is_empty() {
        let input = serde_json::json!(ThemeImagesSetInput {
            theme: theme.machine_name.clone(),
            images: changes,
        });
        if let Err(error) = web_tool::run(&state, who.user.id, THEME_IMAGES_SET, input).await {
            discard(&state, &stored).await;
            return match web_tool::form_errors(&error) {
                Some(errors) => again(&state, &session, &who, &submitted, &errors).await,
                None => web_tool::failure(&error, "The images could not be saved."),
            };
        }
    }
    admin_form::submitted(&state, &who.user, &form_state, &posted).await;
    if submitted.on_customise() {
        return Redirect::to(&customise_url(&theme.machine_name, "images")).into_response();
    }
    flash::set(&session, flash::Level::Status, "The images were saved.").await;
    Redirect::to(APPEARANCE).into_response()
}

/// The page the form was sent from again, with the submission and its errors.
async fn again(
    state: &AppState,
    session: &Session,
    who: &Themer,
    submitted: &Submitted,
    errors: &[ValidationError],
) -> Response {
    if submitted.on_customise() {
        return images_refused(state, session, who, submitted, errors).await;
    }
    let active = state.theme().active();
    let mut response =
        admin_appearance::render(state, session, who, &active, &[], Some((submitted, errors)))
            .await;
    if response.status() == StatusCode::OK {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}
