//! Appearance (B108): `/admin/appearance`.
//!
//! Lists the themes (`theme::registry`: the stock theme and every theme the
//! deployment provides), and sets the default theme and the admin theme. The
//! choice is stored in `site_config`, applied by the theme engine at once and
//! on every other server through the `Themes` cache generation: no restart.
//! Every route takes `administer themes`; the form goes through `FormService`.

use super::flash;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::tenant::TenantContext;
use crate::state::AppState;
use crate::theme::ActiveThemes;
use crate::theme::choice::{self, Writer};
use crate::theme::registry::{self, STOCK};
use crate::theme::settings::{DEFAULT_FONT_BUDGET_KB, font_kb};

use super::admin_customise::{Themer, require_themer};
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};
use super::{admin_form, admin_theme_images};

/// The permission every route here takes.
pub const PERMISSION: &str = "administer themes";

/// The appearance page.
pub(super) const BASE: &str = "/admin/appearance";
const FORM_ID: &str = "appearance_form";

pub fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(appearance).post(appearance_submit))
        .route(&format!("{BASE}/{{theme}}/screenshot"), get(screenshot))
}

#[derive(Debug, Serialize)]
struct ThemeCard {
    machine_name: String,
    name: String,
    description: String,
    for_line: String,
    has_screenshot: bool,
    has_dark_screenshot: bool,
    is_current: bool,
    is_admin: bool,
    /// The fonts it loads by default, in KB, when over the default budget.
    heavy_kb: Option<u32>,
    /// Why the theme cannot be activated, for a theme whose templates do not
    /// load (B138).
    refused: Option<String>,
}

fn appearance_form(state: &AppState, active: &ActiveThemes) -> crate::form::Form {
    // A refused theme is offered too, marked, so choosing it is answered with
    // why it cannot be activated rather than "there is no theme".
    let options: Vec<(String, String)> = state
        .theme()
        .themes()
        .into_iter()
        .map(|t| (t.machine_name, t.name))
        .chain(state.theme().refused_themes().iter().map(|(t, _)| {
            (
                t.machine_name.clone(),
                format!("{} (cannot be activated)", t.name),
            )
        }))
        .collect();
    crate::form::Form::new(FORM_ID)
        .action(BASE)
        .element(
            "default_theme",
            FormElement::radio(options.clone())
                .title("Default theme")
                .description("Every page outside the administration section.")
                .default_value(active.default.clone())
                .required()
                .weight(0),
        )
        .element(
            "admin_theme",
            FormElement::select(options)
                .title("Administration theme")
                .description(
                    "Pages under /admin. The stock theme is the one the administration \
                     screens are built for.",
                )
                .default_value(active.admin.clone())
                .required()
                .weight(1),
        )
        .element("op", FormElement::submit("Save appearance").weight(10))
}

fn card(t: &crate::theme::registry::ThemeInfo, current: &str, admin: &str) -> ThemeCard {
    let d = &t.schema.defaults;
    let kb = font_kb(d.font_heading, d.font_body, t.schema.font_code);
    ThemeCard {
        has_screenshot: t.screenshot_path().is_some(),
        has_dark_screenshot: t.screenshot_dark_path().is_some(),
        is_current: t.machine_name == current,
        is_admin: t.machine_name == admin,
        heavy_kb: (kb > DEFAULT_FONT_BUDGET_KB).then_some(kb),
        refused: None,
        machine_name: t.machine_name.clone(),
        name: t.name.clone(),
        description: t.description.clone(),
        for_line: t.for_line.clone(),
    }
}

/// The page. `errors` are the theme choice form's; `images` is a submission of
/// the images form to show again, with its errors.
pub(super) async fn render(
    state: &AppState,
    session: &Session,
    who: &Themer,
    shown: &ActiveThemes,
    errors: &[ValidationError],
    images: Option<(&admin_theme_images::Submitted, &[ValidationError])>,
) -> Response {
    let active = state.theme().active();
    let current = state.theme().site_theme(who.tenant).theme;
    let themes = state.theme().themes();
    let offered = match choice::available_stored(state.db(), &themes, who.tenant).await {
        Ok(offered) => offered,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the themes offered");
            return render_server_error("The themes offered could not be read.");
        }
    };
    let network = who.writer == Writer::NetworkAdmin;
    let mut cards: Vec<ThemeCard> = themes
        .iter()
        .filter(|t| offered.contains(&t.machine_name))
        .map(|t| card(t, &current, &active.admin))
        .collect();
    if network {
        cards.extend(
            state
                .theme()
                .refused_themes()
                .iter()
                .map(|(t, reason)| ThemeCard {
                    refused: Some(reason.clone()),
                    ..card(t, &current, &active.admin)
                }),
        );
    }
    let mut context = tera::Context::new();
    context.insert("themes", &cards);
    if network {
        let form = match admin_form::render(
            state,
            session,
            &who.user,
            appearance_form(state, shown),
            errors,
        )
        .await
        {
            Ok(html) => html,
            Err(response) => return response,
        };
        context.insert("form", &form);
    }
    let (submitted, wrong) = images.map_or((None, &[][..]), |(s, e)| (Some(s), e));
    match admin_theme_images::form(state, session, who, submitted, wrong).await {
        Ok(form) => context.insert("images_form", &form),
        Err(response) => return response,
    }
    let token = crate::form::csrf::generate_csrf_token(session).await;
    context.insert("csrf_token", &token);
    let viewer = super::helpers::user_context_for(state, &who.user).await;
    context.insert("path", BASE);
    render_admin_template(state, &viewer, "admin/appearance.html", context).await
}

/// GET /admin/appearance
async fn appearance(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let active = state.theme().active();
    render(&state, &session, &who, &active, &[], None).await
}

/// POST /admin/appearance
async fn appearance_submit(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let wanted = ActiveThemes {
        default: posted.get("default_theme").unwrap_or(STOCK).to_string(),
        admin: posted.get("admin_theme").unwrap_or(STOCK).to_string(),
    };
    let mut errors = Vec::new();
    for (field, name) in [
        ("default_theme", &wanted.default),
        ("admin_theme", &wanted.admin),
    ] {
        if let Some((theme, reason)) = state
            .theme()
            .refused_themes()
            .iter()
            .find(|(t, _)| t.machine_name == *name)
        {
            // B138: refused at start because its templates do not load.
            // Nothing is saved, so the active theme stays as it was.
            errors.push(ValidationError::field(
                field,
                format!("The theme {} cannot be activated: {reason}", theme.name),
            ));
        } else if state.theme().theme(name).is_none() {
            errors.push(ValidationError::field(
                field,
                format!("There is no theme named {name}."),
            ));
        } else if field == "default_theme" {
            // Themes part (b): the default tenant is a site like any other,
            // so its theme must be offered to it (`themes_offered`, or its
            // own `themes_extra`). With neither stored, every theme but an
            // `extra_only` one is, as before.
            match choice::check_stored_choice(
                state.db(),
                &state.theme().themes(),
                crate::models::tenant::DEFAULT_TENANT_ID,
                name,
            )
            .await
            {
                Ok(()) => {}
                Err(choice::WriteError::Storage(e)) => {
                    // Never saved unchecked: a store that cannot be read is
                    // not a list that offers every theme.
                    tracing::error!(error = %e, "failed to read the themes offered");
                    errors.push(ValidationError::field(
                        field,
                        "The themes offered could not be read, so the theme was not saved. \
                         Try again.",
                    ));
                }
                Err(e) => {
                    let message = e.to_string();
                    errors.push(ValidationError::field(field, message));
                }
            }
        }
    }
    let form_state = match admin_form::check(&state, &session, &user, &posted, FORM_ID, errors)
        .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            let who = Themer {
                tenant: tenant.map_or(crate::models::tenant::DEFAULT_TENANT_ID, |Extension(t)| {
                    t.id
                }),
                writer: Writer::NetworkAdmin,
                user,
            };
            return render(&state, &session, &who, &wanted, &errors, None).await;
        }
        Err(Err(response)) => return response,
    };
    if let Err(e) = registry::save_active(state.db(), state.theme(), &wanted).await {
        tracing::error!(error = %e, "failed to save the theme setting");
        return render_server_error("The appearance settings could not be saved.");
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(
        log_type = "config",
        user_id = %user.id,
        default_theme = %wanted.default,
        admin_theme = %wanted.admin,
        "themes changed"
    );
    flash::set(
        &session,
        flash::Level::Status,
        "The appearance settings were saved.",
    )
    .await;
    Redirect::to(BASE).into_response()
}

/// GET /admin/appearance/{theme}/screenshot
#[derive(serde::Deserialize)]
struct Shot {
    mode: Option<String>,
}

async fn screenshot(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Path(theme): Path<String>,
    Query(shot): Query<Shot>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let themes = state.theme().themes();
    let offered = choice::available_stored(state.db(), &themes, who.tenant)
        .await
        .unwrap_or_default();
    // A network administrator also sees a theme that failed to load.
    let seen = offered.contains(&theme) || who.writer == Writer::NetworkAdmin;
    let Some(path) =
        state
            .theme()
            .theme(&theme)
            .filter(|_| seen)
            .and_then(|t| match shot.mode.as_deref() {
                Some("dark") => t.screenshot_dark_path(),
                _ => t.screenshot_path(),
            })
    else {
        return render_not_found();
    };
    let content_type = match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => return render_not_found(),
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "private, max-age=3600"),
            ],
            Body::from(bytes),
        )
            .into_response(),
        Err(_) => render_not_found(),
    }
}
