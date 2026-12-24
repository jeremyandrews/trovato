//! The customise screen, `/admin/appearance/customise` (themes part (k),
//! first half), and "Use this theme" from the gallery.
//!
//! Who may use these screens: a network administrator (`administer themes`)
//! or the owner of the site the request is for. Every save is one
//! [`choice::write`], with the writer that matches, so the screen can never
//! store what a direct write would refuse.

use crate::content::submission::PostedForm;
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tower_sessions::Session;
use uuid::Uuid;

use crate::form::{FormElement, ValidationError};
use crate::models::tenant::{DEFAULT_TENANT_ID, TenantContext};
use crate::models::{SiteConfig, User};
use crate::state::AppState;
use crate::theme::accent;
use crate::theme::choice::{self, SETTINGS_PREFIX, SiteTheme, WriteError, Writer};
use crate::theme::colour_name;
use crate::theme::derive;
use crate::theme::palette::Mode;
use crate::theme::registry::{DEFAULT_THEME_KEY, ThemeInfo};
use crate::theme::settings::{CustomPalette, Scheme, ThemeSettings};
use crate::theme::uploads;

use super::admin_appearance::PERMISSION;
use super::admin_form;
use super::helpers::{
    render_admin_template, render_error, render_forbidden, render_not_found, render_server_error,
    require_csrf, require_csrf_header, require_login,
};

const BASE: &str = "/admin/appearance";
const FORM_ID: &str = "customise_form";
const RESET_FORM_ID: &str = "customise_reset_form";

pub fn router() -> Router<AppState> {
    Router::new()
        .route(&format!("{BASE}/use"), post(use_theme))
        .route(
            &format!("{BASE}/customise"),
            get(customise).post(customise_submit),
        )
        .route(&format!("{BASE}/customise/accent"), get(accent_fragment))
        .route(&format!("{BASE}/preview"), post(preview))
}

/// Who is asking, and for which site.
pub(super) struct Themer {
    pub user: User,
    pub tenant: Uuid,
    pub writer: Writer,
}

/// A network administrator, or an owner of this request's site; anyone else
/// is refused.
pub(super) async fn require_themer(
    state: &AppState,
    session: &Session,
    tenant: Option<Extension<TenantContext>>,
) -> Result<Themer, Response> {
    let user = require_login(state, session).await?;
    let tenant = tenant.map_or(DEFAULT_TENANT_ID, |Extension(t)| t.id);
    let network = state
        .permissions()
        .user_has_permission(&user, PERMISSION)
        .await
        .unwrap_or(false);
    let owner = !network
        && crate::models::Role::site_assignments(state.db(), user.id, tenant)
            .await
            .is_ok_and(|a| {
                a.roles
                    .iter()
                    .any(|r| r == crate::services::site_roles::OWNER)
            });
    let writer = match (network, owner) {
        (true, _) => Writer::NetworkAdmin,
        (_, true) => Writer::SiteRole,
        _ => {
            return Err(render_forbidden(
                "You do not have permission to view this page.",
            ));
        }
    };
    Ok(Themer {
        user,
        tenant,
        writer,
    })
}

/// A theme this site may choose, as the gallery and every route here see it.
async fn available(state: &AppState, who: &Themer, name: &str) -> Option<ThemeInfo> {
    let themes = state.theme().themes();
    let names = choice::available_stored(state.db(), &themes, who.tenant)
        .await
        .ok()?;
    if !names.iter().any(|n| n == name) {
        return None;
    }
    themes.into_iter().find(|t| t.machine_name == name)
}

/// The outcomes a redirect can ask the next page to speak, by key.
fn said(key: &str) -> Option<&'static str> {
    Some(match key {
        "saved" => "Your changes are saved.",
        "used" => "This theme is now in use.",
        "discarded" => "Your changes were discarded. The controls show what is saved.",
        "reset" => "The theme's own colours and settings are back.",
        _ => return None,
    })
}

fn customise_url(theme: &str, said: &str) -> String {
    format!(
        "{BASE}/customise?theme={}&said={said}",
        urlencoding::encode(theme)
    )
}

#[derive(Deserialize)]
struct UseForm {
    #[serde(rename = "_token")]
    token: String,
    theme: String,
}

/// POST /admin/appearance/use
async fn use_theme(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Form(form): Form<UseForm>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = require_csrf(&session, &form.token).await {
        return refusal;
    }
    match write(&state, &who, DEFAULT_THEME_KEY, json!(form.theme)).await {
        Ok(()) => Redirect::to(&customise_url(&form.theme, "used")).into_response(),
        Err(refusal) => refusal,
    }
}

/// One [`choice::write`] for the asker's site, its refusal as a response.
async fn write(state: &AppState, who: &Themer, key: &str, value: Value) -> Result<(), Response> {
    try_write(state, who, key, value)
        .await
        .map_err(|e| refused(e, key))
}

/// One [`choice::write`] for the asker's site.
async fn try_write(
    state: &AppState,
    who: &Themer,
    key: &str,
    value: Value,
) -> Result<(), WriteError> {
    choice::write_by(
        state.db(),
        state.theme(),
        who.tenant,
        who.writer,
        Some(who.user.id),
        key,
        value,
    )
    .await?;
    tracing::info!(log_type = "config", user_id = %who.user.id, key, "theme changed");
    Ok(())
}

fn refused(e: WriteError, key: &str) -> Response {
    match e {
        WriteError::NotAllowed(m) => render_forbidden(&m),
        WriteError::Refused(m) => render_error(&m),
        WriteError::Storage(e) => {
            tracing::error!(error = %e, key, "failed to check or save a theme choice");
            render_server_error("The theme could not be saved.")
        }
    }
}

/// What the controls hold: the saved settings, or what a request asks for.
struct Wanted {
    palette: Option<String>,
    accent: Option<String>,
    scheme: Scheme,
    own: Option<CustomPalette>,
    /// The sticky bar (Menu and Back to top once the header has gone).
    sticky_bar: bool,
}

impl Wanted {
    fn saved(saved: &ThemeSettings) -> Self {
        Self {
            palette: saved.palette.clone(),
            accent: saved.accent.clone(),
            scheme: saved.scheme,
            own: saved.custom_palette.clone(),
            sticky_bar: saved.sticky_bar,
        }
    }

    /// The settings to store: what is saved, with the screen's own options
    /// replaced.
    fn values(&self, saved: &ThemeSettings) -> Value {
        let mut values = saved.to_stored()["values"].clone();
        values["scheme"] = json!(self.scheme.as_str());
        if let Some(palette) = &self.palette {
            values["palette"] = json!(palette);
        }
        values["accent"] = json!(self.accent.clone().unwrap_or_default());
        values["custom_palette"] = self.own.as_ref().map_or(json!(""), |own| json!(own));
        // Stored either way: a theme may default it on, and the owner's
        // "off" must hold over that default.
        values["sticky_bar"] = json!(self.sticky_bar);
        values
    }
}

/// The fields of the form, and of the accent fragment's query.
#[derive(Deserialize, Default)]
struct Fields {
    theme: String,
    palette: Option<String>,
    /// `""` (the palette's own), a suggested `#rrggbb`, or `custom`.
    accent: Option<String>,
    accent_custom: Option<String>,
    scheme: Option<String>,
    /// `theme` (the palettes) or `own` (`own_page`, `own_text`, `own_accent`).
    colours: Option<String>,
    own_page: Option<String>,
    own_text: Option<String>,
    own_accent: Option<String>,
    /// `on` when the sticky bar box is ticked; absent when it is not.
    sticky_bar: Option<String>,
    /// Set by the form that shows the box, so an unticked box (absent)
    /// means off, and a request without it (the accent fragment) keeps
    /// what is saved.
    sticky_bar_shown: Option<String>,
}

impl Fields {
    fn posted(posted: &PostedForm) -> Self {
        let field = |name: &str| posted.get(name).map(str::to_string);
        Self {
            theme: field("theme").unwrap_or_default(),
            palette: field("palette"),
            accent: field("accent"),
            accent_custom: field("accent_custom"),
            scheme: field("scheme"),
            colours: field("colours"),
            own_page: field("own_page"),
            own_text: field("own_text"),
            own_accent: field("own_accent"),
            sticky_bar: field("sticky_bar"),
            sticky_bar_shown: field("sticky_bar_shown"),
        }
    }

    fn wanted(&self, saved: &ThemeSettings) -> Result<Wanted, &'static str> {
        let own = match self.colours.as_deref() {
            None => saved.custom_palette.clone(),
            Some("theme") => None,
            Some("own") => {
                let colour = |c: &Option<String>| c.clone().ok_or("Choose all three colours.");
                Some(CustomPalette {
                    page: colour(&self.own_page)?,
                    text: colour(&self.own_text)?,
                    accent: colour(&self.own_accent)?,
                })
            }
            Some(_) => return Err("Unknown choice of colours."),
        };
        // Own colours carry their own accent; another on top would hide it.
        let accent = match self.accent.as_deref() {
            _ if own.is_some() => None,
            None => saved.accent.clone(),
            Some("") => None,
            Some("custom") => self.accent_custom.clone(),
            Some(hex) => Some(hex.to_string()),
        };
        let scheme = match self.scheme.as_deref() {
            None => saved.scheme,
            Some(s) => Scheme::parse(s).ok_or("Unknown colour scheme.")?,
        };
        Ok(Wanted {
            palette: self.palette.clone().or_else(|| saved.palette.clone()),
            accent,
            scheme,
            own,
            sticky_bar: match self.sticky_bar_shown {
                Some(_) => self.sticky_bar.is_some(),
                None => saved.sticky_bar,
            },
        })
    }
}

/// The saved settings, without an uploaded image that stopped being usable,
/// which a save would be refused for. A failed read is an error, never the
/// defaults, so a save cannot overwrite what it could not see.
async fn saved_settings(
    state: &AppState,
    tenant: Uuid,
    theme: &ThemeInfo,
) -> Result<ThemeSettings, Response> {
    let key = format!("{SETTINGS_PREFIX}{}", theme.machine_name);
    let read = async {
        match SiteConfig::get_own_for_tenant(state.db(), &key, tenant).await? {
            Some(stored) => {
                let mut settings = ThemeSettings::read(&theme.schema, &stored).0;
                uploads::retain_valid(state.db(), tenant, &mut settings).await?;
                anyhow::Ok(settings)
            }
            None => Ok(theme.schema.defaults.clone()),
        }
    };
    match read.await {
        Ok(settings) => Ok(settings),
        Err(e) => {
            tracing::error!(error = %e, key, "failed to read theme settings");
            Err(render_server_error("The theme settings could not be read."))
        }
    }
}

#[derive(Serialize)]
struct Pick {
    value: String,
    hex: String,
    name: &'static str,
    checked: bool,
}

#[derive(Serialize)]
struct Compare {
    mode: &'static str,
    asked_hex: String,
    asked_name: &'static str,
    shown_hex: String,
    shown_name: &'static str,
    /// The palette's own accent stands in: nothing readable was near.
    fallback: bool,
    /// Which own colour this is; its sentence is among `derive`'s.
    own: Option<&'static str>,
}

/// What the Colours group shows for `wanted`.
fn colours(theme: &ThemeInfo, wanted: &Wanted) -> Value {
    let schema = &theme.schema;
    let mode = if wanted.scheme == Scheme::Dark {
        Mode::Dark
    } else {
        Mode::Light
    };
    let palette = wanted
        .palette
        .as_deref()
        .and_then(|id| schema.palettes.iter().find(|p| p.id == id))
        .or_else(|| schema.palettes.first());
    let palettes: Vec<Value> = schema
        .palettes
        .iter()
        .map(|p| {
            let swatch: Vec<String> = Mode::ALL
                .iter()
                .flat_map(|m| {
                    let t = p.tokens(*m);
                    [t.page, t.surface, t.text, t.accent]
                })
                .map(colour_name::hex)
                .collect();
            json!({
                "id": p.id, "name": p.name, "swatch": swatch,
                "checked": palette.is_some_and(|c| c.id == p.id),
            })
        })
        .collect();

    let mut picks: Vec<Pick> = Vec::new();
    let mut compare: Vec<Compare> = Vec::new();
    if let Some(palette) = palette {
        let own = palette.tokens(mode).accent;
        let mut shown = vec![(String::new(), own)];
        shown.extend(
            schema
                .palettes
                .iter()
                .filter(|p| p.id != palette.id)
                .map(|p| {
                    (
                        colour_name::hex(p.tokens(mode).accent),
                        p.tokens(mode).accent,
                    )
                }),
        );
        let custom = wanted.accent.as_deref();
        picks = shown
            .into_iter()
            .take(3)
            .map(|(value, colour)| Pick {
                checked: match custom {
                    None => value.is_empty(),
                    Some(hex) => value == hex,
                },
                hex: colour_name::hex(colour),
                name: colour_name::name(colour),
                value,
            })
            .collect();
        if let Some(asked) = custom.and_then(accent::from_hex) {
            let adjusted = accent::adjust(palette, custom);
            for m in Mode::ALL {
                let got = adjusted.mode(m);
                if got.moved {
                    compare.push(Compare {
                        mode: m.as_str(),
                        asked_hex: colour_name::hex(asked),
                        asked_name: colour_name::name(asked),
                        shown_hex: colour_name::hex(got.accent),
                        shown_name: colour_name::name(got.accent),
                        fallback: got.fallback.is_some(),
                        own: None,
                    });
                }
            }
        }
    }
    let in_picks = picks.iter().any(|p| p.checked);
    let custom_hex = wanted
        .accent
        .clone()
        .filter(|a| accent::from_hex(a).is_some())
        .unwrap_or_else(|| {
            palette.map_or("#000000".into(), |p| {
                colour_name::hex(p.tokens(mode).accent)
            })
        });
    let custom_name = accent::from_hex(&custom_hex).map_or("grey", colour_name::name);
    let own = own_colours(palette, wanted.own.as_ref(), &mut compare);
    json!({
        "palettes": palettes,
        "picks": picks,
        "custom": {
            "hex": custom_hex, "name": custom_name,
            "checked": wanted.accent.is_some() && !in_picks,
        },
        "own": own,
        "compare": compare,
        "schemes": Scheme::ALL.iter().map(|s| json!({
            "value": s.as_str(), "checked": *s == wanted.scheme,
        })).collect::<Vec<_>>(),
    })
}

/// The three own colour inputs, prefilled from the palette's light tokens
/// when off; when on, a row in `compare` for each colour `derive` moved, its
/// sentences, or the reason it refused them.
fn own_colours(
    palette: Option<&crate::theme::palette::Palette>,
    own: Option<&CustomPalette>,
    compare: &mut Vec<Compare>,
) -> Value {
    const LABELS: [&str; 3] = ["Page", "Text", "Accent"];
    let asked: [Option<_>; 3] = match (own, palette) {
        (Some(own), _) => [&own.page, &own.text, &own.accent].map(|h| accent::from_hex(h)),
        (None, Some(p)) => [p.light.page, p.light.text, p.light.accent].map(Some),
        (None, None) => [None; 3],
    };
    let inputs: Vec<Value> = LABELS
        .iter()
        .zip(["own_page", "own_text", "own_accent"])
        .zip(asked)
        .map(|((label, field), colour)| {
            json!({
                "label": label, "field": field,
                "hex": colour.map_or("#000000".into(), colour_name::hex),
                "name": colour.map_or("black", colour_name::name),
            })
        })
        .collect();
    let (mut said, mut refusal) = (Vec::new(), None);
    match own.map(derive::derive) {
        Some(Ok(derived)) => {
            let light = &derived.palette.light;
            for ((label, asked), used) in
                LABELS
                    .into_iter()
                    .zip(asked)
                    .zip([light.page, light.text, light.accent])
            {
                let Some(asked) = asked else { continue };
                if colour_name::hex(asked) != colour_name::hex(used) {
                    compare.push(Compare {
                        mode: Mode::Light.as_str(),
                        asked_hex: colour_name::hex(asked),
                        asked_name: colour_name::name(asked),
                        shown_hex: colour_name::hex(used),
                        shown_name: colour_name::name(used),
                        fallback: false,
                        own: Some(label),
                    });
                }
            }
            said = derived.moved;
        }
        Some(Err(reason)) => refusal = Some(reason),
        None => {}
    }
    json!({ "checked": own.is_some(), "inputs": inputs, "said": said, "refused": refusal })
}

#[derive(Deserialize)]
struct Page {
    theme: Option<String>,
    said: Option<String>,
    confirm: Option<String>,
}

/// GET `/admin/appearance/customise?theme=<machine name>`, the current theme without one
async fn customise(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Query(page): Query<Page>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let current = state.theme().site_theme(who.tenant).theme.clone();
    let wanted = page.theme.as_deref().unwrap_or(&current);
    let Some(theme) = available(&state, &who, wanted).await else {
        return render_not_found();
    };
    let saved = match saved_settings(&state, who.tenant, &theme).await {
        Ok(saved) => saved,
        Err(refusal) => return refusal,
    };
    let message = Said::Outcome(page.said.as_deref().and_then(said));
    render(
        &state,
        &session,
        &who,
        &theme,
        &Wanted::saved(&saved),
        message,
        page.confirm.is_some(),
    )
    .await
}

/// What the status region says as the page opens.
enum Said<'a> {
    /// The outcome of a post, by its fixed sentence.
    Outcome(Option<&'static str>),
    /// Why a save was refused; the controls show what was posted.
    Refused(&'a str),
}

async fn render(
    state: &AppState,
    session: &Session,
    who: &Themer,
    theme: &ThemeInfo,
    wanted: &Wanted,
    said: Said<'_>,
    confirm_reset: bool,
) -> Response {
    let is_current = state.theme().site_theme(who.tenant).theme == theme.machine_name;
    let viewer = super::helpers::user_context_for(state, &who.user).await;
    let mut context = tera::Context::new();
    context.insert(
        "theme",
        &json!({
            "machine_name": theme.machine_name, "name": theme.name, "for_line": theme.for_line,
        }),
    );
    context.insert("colours", &colours(theme, wanted));
    context.insert("layout", &json!({ "sticky_bar": wanted.sticky_bar }));
    context.insert("is_current", &is_current);
    match said {
        Said::Outcome(message) => context.insert("message", &message),
        Said::Refused(reason) => context.insert("refusal", reason),
    }
    let customise_form = crate::form::Form::new(FORM_ID)
        .action(format!("{BASE}/customise"))
        .attribute("class", "customise")
        .attribute("data-accent-url", format!("{BASE}/customise/accent"));
    match draw(
        state,
        session,
        who,
        &context,
        "admin/form/customise-body.html",
        customise_form,
        &[],
    )
    .await
    {
        Ok(html) => context.insert("form", &html),
        Err(refusal) => return refusal,
    }
    if confirm_reset {
        let reset_form = crate::form::Form::new(RESET_FORM_ID).action(format!("{BASE}/customise"));
        match draw(
            state,
            session,
            who,
            &context,
            "admin/form/customise-confirm.html",
            reset_form,
            &[],
        )
        .await
        {
            Ok(html) => context.insert("confirm_form", &html),
            Err(refusal) => return refusal,
        }
    }
    context.insert("path", &format!("{BASE}/customise"));
    render_admin_template(state, &viewer, "admin/appearance-customise.html", context).await
}

/// `partial` as the one markup element of `form`, drawn by the form renderer
/// so the token, build id and CSRF check are the pipeline's.
pub(super) async fn draw(
    state: &AppState,
    session: &Session,
    who: &Themer,
    context: &tera::Context,
    partial: &str,
    form: crate::form::Form,
    errors: &[ValidationError],
) -> Result<String, Response> {
    let viewer = super::helpers::user_context_for(state, &who.user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;
    let html = text
        .scope(|| state.theme().tera().render(partial, context))
        .map_err(|e| {
            tracing::error!(error = %e, partial, "failed to render a customise partial");
            render_server_error("This page could not be displayed.")
        })?;
    let form = form.element("body", FormElement::markup(html));
    admin_form::render(state, session, &who.user, form, errors).await
}

struct Submit {
    op: String,
    fields: Fields,
}

/// POST /admin/appearance/customise
async fn customise_submit(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let form = Submit {
        op: posted.get("op").unwrap_or_default().to_string(),
        fields: Fields::posted(&posted),
    };
    // `admin_form::check` verifies the CSRF token, which is single use: a
    // check here first would leave it spent.
    let form_id = if form.op == "reset" {
        RESET_FORM_ID
    } else {
        FORM_ID
    };
    let form_state =
        match admin_form::check(&state, &session, &who.user, &posted, form_id, vec![]).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(refusal)) => return refusal,
        };
    let Some(theme) = available(&state, &who, &form.fields.theme).await else {
        return render_not_found();
    };
    let key = format!("{SETTINGS_PREFIX}{}", theme.machine_name);
    let outcome = match form.op.as_str() {
        "discard" => "discarded",
        "reset" => {
            // This screen does not show the uploaded images, so putting the
            // theme's own settings back leaves them.
            let saved = match saved_settings(&state, who.tenant, &theme).await {
                Ok(saved) => saved,
                Err(refusal) => return refusal,
            };
            if let Err(refusal) = write(&state, &who, &key, uploads::images_only(&saved)).await {
                return refusal;
            }
            "reset"
        }
        "save" | "save_use" => {
            let saved = match saved_settings(&state, who.tenant, &theme).await {
                Ok(saved) => saved,
                Err(refusal) => return refusal,
            };
            let wanted = match form.fields.wanted(&saved) {
                Ok(wanted) => wanted,
                Err(message) => return render_error(message),
            };
            match try_write(&state, &who, &key, wanted.values(&saved)).await {
                Ok(()) => {}
                // The screen again, as posted, with the reason: nothing was saved.
                Err(WriteError::Refused(reason)) => {
                    let said = Said::Refused(&reason);
                    let mut page =
                        render(&state, &session, &who, &theme, &wanted, said, false).await;
                    if page.status() == StatusCode::OK {
                        *page.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
                    }
                    return page;
                }
                Err(e) => return refused(e, &key),
            }
            if form.op == "save_use" {
                if let Err(refusal) =
                    write(&state, &who, DEFAULT_THEME_KEY, json!(theme.machine_name)).await
                {
                    return refusal;
                }
                "used"
            } else {
                "saved"
            }
        }
        _ => return render_error("Unknown action."),
    };
    // Saved, discarded or reset: what was previewed is gone either way.
    if let Err(e) = session.remove_value(&preview_key(who.tenant)).await {
        tracing::warn!(error = %e, "failed to clear a theme preview");
    }
    admin_form::submitted(&state, &who.user, &form_state, &posted).await;
    Redirect::to(&customise_url(&theme.machine_name, outcome)).into_response()
}

/// The session key of the owner's unsaved settings for `tenant` (themes part
/// (l)): the only place they are kept.
fn preview_key(tenant: Uuid) -> String {
    format!("theme_preview.{tenant}")
}

/// What [`preview`] keeps in the session.
#[derive(Serialize, Deserialize)]
struct Unsaved {
    theme: String,
    /// As [`ThemeSettings::to_stored`] writes them.
    settings: Value,
}

/// POST /admin/appearance/preview: the controls as they stand, checked as a
/// save checks them, kept in the session for `/_theme/preview`. The token
/// comes in the `X-CSRF-Token` header and is spent like any other; the answer
/// carries the next one, which the following preview, or the Save, sends.
async fn preview(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    headers: HeaderMap,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let posted = PostedForm(pairs);
    let fields = Fields::posted(&posted);
    let Some(theme) = available(&state, &who, &fields.theme).await else {
        return render_not_found();
    };
    let saved = match saved_settings(&state, who.tenant, &theme).await {
        Ok(saved) => saved,
        Err(refusal) => return refusal,
    };
    let values = match fields.wanted(&saved) {
        Ok(wanted) => wanted.values(&saved),
        Err(message) => return render_error(message),
    };
    let key = preview_key(who.tenant);
    let settings = match choice::check_settings(
        state.db(),
        &state.theme().themes(),
        who.tenant,
        &theme.machine_name,
        &values,
    )
    .await
    {
        Ok((_, settings)) => settings,
        Err(e) => return refused(e, &key),
    };
    let unsaved = Unsaved {
        theme: theme.machine_name,
        settings: settings.to_stored(),
    };
    match session.insert(&key, unsaved).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to keep a theme preview");
            render_server_error("The preview could not be kept.")
        }
    }
}

/// The theme `tenant` is previewed with in this session: the unsaved one,
/// else the saved one.
pub(super) async fn previewed_theme(
    state: &AppState,
    session: &Session,
    tenant: Uuid,
) -> SiteTheme {
    let unsaved = session
        .get::<Unsaved>(&preview_key(tenant))
        .await
        .ok()
        .flatten();
    match unsaved.and_then(|u| Some((state.theme().theme(&u.theme)?, u.settings))) {
        Some((theme, stored)) => {
            let settings = ThemeSettings::read(&theme.schema, &stored).0;
            let images = uploads::resolve(state.db(), tenant, &settings)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "failed to look up a previewed theme's images");
                    uploads::ThemeImages::default()
                });
            let mut site =
                SiteTheme::unlinked(theme.machine_name, Arc::new(settings), &theme.schema);
            site.images = Arc::new(images);
            site
        }
        None => state.theme().site_theme(tenant),
    }
}

/// GET /admin/appearance/customise/accent: the accent section for the
/// controls as they stand, which the script swaps in as they change.
async fn accent_fragment(
    State(state): State<AppState>,
    session: Session,
    tenant: Option<Extension<TenantContext>>,
    Query(fields): Query<Fields>,
) -> Response {
    let who = match require_themer(&state, &session, tenant).await {
        Ok(who) => who,
        Err(refusal) => return refusal,
    };
    let Some(theme) = available(&state, &who, &fields.theme).await else {
        return render_not_found();
    };
    let saved = match saved_settings(&state, who.tenant, &theme).await {
        Ok(saved) => saved,
        Err(refusal) => return refusal,
    };
    let wanted = match fields.wanted(&saved) {
        Ok(wanted) => wanted,
        Err(message) => return render_error(message),
    };
    let mut context = tera::Context::new();
    context.insert("colours", &colours(&theme, &wanted));
    let viewer = super::helpers::user_context_for(&state, &who.user).await;
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    match text.scope(|| {
        state
            .theme()
            .tera()
            .render("admin/form/customise-accent.html", &context)
    }) {
        Ok(html) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Html(html),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the accent section");
            render_server_error("This page could not be displayed.")
        }
    }
}
