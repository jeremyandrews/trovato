//! The customise screen, `/admin/appearance/customise` (themes part (k)), and
//! "Use this theme" from the gallery.
//!
//! Who may use these screens: a network administrator (`administer themes`)
//! or the owner of the site the request is for. Every save is one
//! [`choice::write`], with the writer that matches, so the screen can never
//! store what a direct write would refuse. The images are
//! `admin_theme_images`' form, drawn here and posted to its own route.

use crate::content::submission::PostedForm;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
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
use crate::theme::settings::{
    self, CustomPalette, Density, FeaturedImages, FontId, HeaderStyle, LineLength, PostList,
    Scheme, Sidebar, TextSize, ThemeSchema, ThemeSettings,
};
use crate::theme::{uploads, webfont};

use super::admin_appearance::PERMISSION;
use super::admin_nav::AdminText;
use super::admin_theme_images::Submitted;
use super::helpers::{
    render_admin_template, render_error, render_forbidden, render_not_found, render_server_error,
    require_csrf, require_csrf_header, require_login,
};
use super::{admin_form, admin_theme_images};
use crate::middleware::language::text_direction_for_language;

const BASE: &str = "/admin/appearance";
const FORM_ID: &str = "customise_form";
const RESET_FORM_ID: &str = "customise_reset_form";

pub fn router() -> Router<AppState> {
    Router::new()
        .route(&format!("{BASE}/use"), post(use_theme))
        .route(
            &format!("{BASE}/customise"),
            get(customise).post(customise_submit.erased()),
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
        "images" => "The images were saved.",
        _ => return None,
    })
}

pub(super) fn customise_url(theme: &str, said: &str) -> String {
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

/// The options drawn as one group of radio buttons each, by settings key,
/// which is also the form field.
const LOOK: [&str; 9] = [
    FONT_HEADING,
    "font_body",
    "text_size",
    "post_list",
    "sidebar",
    "line_length",
    "density",
    "header_style",
    "featured_images",
];
const FONT_HEADING: &str = "font_heading";

/// Said when the owner's two fonts leave none for the theme's code font.
const CODE_SWITCHED: &str =
    "Code now uses your device's monospace font, so the page still loads only two fonts.";

/// What the controls hold: the saved settings, or what a request asks for.
struct Wanted {
    palette: Option<String>,
    accent: Option<String>,
    scheme: Scheme,
    own: Option<CustomPalette>,
    /// The sticky bar (Menu and Back to top once the header has gone).
    sticky_bar: bool,
    /// The [`LOOK`] options as settings hold them.
    look: Map<String, Value>,
}

impl Wanted {
    fn saved(saved: &ThemeSettings) -> Self {
        Self {
            palette: saved.palette.clone(),
            accent: saved.accent.clone(),
            scheme: saved.scheme,
            own: saved.custom_palette.clone(),
            sticky_bar: saved.sticky_bar,
            look: saved
                .values()
                .into_iter()
                .filter(|(option, _)| LOOK.contains(&option.as_str()))
                .collect(),
        }
    }

    fn chosen(&self, option: &str) -> Option<&str> {
        self.look.get(option)?.as_str()
    }

    /// The heading and the body font, when both are fonts.
    fn fonts(&self) -> Option<(FontId, FontId)> {
        let font = |option| self.chosen(option).and_then(FontId::parse);
        Some((font(FONT_HEADING)?, font("font_body")?))
    }

    /// Whether the fonts leave none for the code font of `schema`.
    fn switches_code(&self, schema: &ThemeSchema) -> bool {
        self.fonts()
            .zip(schema.font_code)
            .is_some_and(|((heading, body), code)| settings::over_web_families(heading, body, code))
    }

    /// The settings to store: what is saved, with the screen's own options
    /// replaced.
    fn values(&self, schema: &ThemeSchema, saved: &ThemeSettings) -> Value {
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
        for (option, value) in &self.look {
            values[option.as_str()] = value.clone();
        }
        values["system_code_font"] = json!(self.switches_code(schema));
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
    /// The [`LOOK`] options. `font_heading` may be `""`: the text's font.
    #[serde(flatten)]
    look: HashMap<String, String>,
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
            look: LOOK
                .iter()
                .filter_map(|option| Some((option.to_string(), field(option)?)))
                .collect(),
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
        // Only shape here: whether the theme offers a value is `validate`'s.
        let mut look = Wanted::saved(saved).look;
        for option in LOOK {
            let Some(asked) = self.look.get(option) else {
                continue;
            };
            let value = match (option, asked.as_str()) {
                ("text_size", size) => size.parse::<f64>().map_or(json!(size), |n| json!(n)),
                (FONT_HEADING, "") => continue,
                (_, value) => json!(value),
            };
            look.insert(option.to_string(), value);
        }
        if self.look.get(FONT_HEADING).is_some_and(String::is_empty) {
            look.insert(FONT_HEADING.to_string(), look["font_body"].clone());
        }
        Ok(Wanted {
            look,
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

/// One radio button of a [`LOOK`] option.
#[derive(Serialize)]
struct Choice {
    value: String,
    label: &'static str,
    /// The class that shows the label in its own font or size.
    class: String,
    checked: bool,
}

/// The choices of a closed option, none when the theme leaves nothing to
/// choose.
fn choices<T: Copy>(
    offered: &[T],
    text: fn(T) -> &'static str,
    label: impl Fn(T) -> &'static str,
    chosen: Option<&str>,
) -> Vec<Choice> {
    if offered.len() < 2 {
        return Vec::new();
    }
    offered
        .iter()
        .map(|v| Choice {
            value: text(*v).to_string(),
            label: label(*v),
            class: String::new(),
            checked: chosen == Some(text(*v)),
        })
        .collect()
}

fn font_choices(fonts: &[FontId], chosen: Option<&str>) -> Vec<Choice> {
    fonts
        .iter()
        .map(|font| Choice {
            value: font.as_str().to_string(),
            label: match (webfont::family(*font), font) {
                (Some(family), _) => family.name,
                (None, FontId::SystemSerif) => "Your device's serif font",
                (None, _) => "Your device's sans serif font",
            },
            class: format!("font-specimen font-specimen--{}", font.as_str()),
            checked: chosen == Some(font.as_str()),
        })
        .collect()
}

/// What the Type group shows for `wanted`. In a theme with a web code font,
/// one picker sets the text and the headings until they differ.
fn type_group(schema: &ThemeSchema, wanted: &Wanted) -> Value {
    let (heading, body) = (wanted.chosen(FONT_HEADING), wanted.chosen("font_body"));
    let shared = schema.font_code.is_some() && heading == body;
    let mut headings = font_choices(&schema.options.fonts, heading.filter(|_| !shared));
    if schema.font_code.is_some() {
        headings.insert(
            0,
            Choice {
                value: String::new(),
                label: "Same as the text",
                class: String::new(),
                checked: shared,
            },
        );
    }
    let size = wanted.look.get("text_size").and_then(Value::as_f64);
    let sizes: Vec<Choice> = TextSize::STEPS
        .into_iter()
        .zip([
            "Default",
            "A little larger",
            "Larger",
            "Larger still",
            "Very large",
            "Largest",
        ])
        .map(|(step, label)| {
            let step_size = f64::from(step) / 100.0;
            Choice {
                value: step_size.to_string(),
                label,
                class: format!("text-size--{step}"),
                checked: size == Some(step_size),
            }
        })
        .collect();
    json!({
        "shared": shared,
        "headings": headings,
        "bodies": font_choices(&schema.options.fonts, body),
        "sizes": sizes,
        "note": wanted.switches_code(schema).then_some(CODE_SWITCHED),
    })
}

/// A side by its place in the reading order, which a right to left page
/// needs: `left` is the inline start on either.
fn sidebar_label(side: Sidebar, rtl: bool) -> &'static str {
    match (side, rtl) {
        // Its tiles stay on the page: after the text, or above it as
        // Manuale draws its docs tree.
        (Sidebar::None, _) => "In the main column",
        (Sidebar::Left, false) => "On the left",
        (Sidebar::Right, false) => "On the right",
        (Sidebar::Left, true) => "Before the text",
        (Sidebar::Right, true) => "After the text",
    }
}

/// What the Layout group shows for `wanted`.
fn layout_group(theme: &ThemeInfo, wanted: &Wanted, rtl: bool) -> Value {
    let options = &theme.schema.options;
    let sidebars: Vec<&str> = theme
        .regions
        .iter()
        .filter(|r| ["sidebar", "sidebar_second"].contains(&r.name.as_str()))
        .map(|r| r.label.as_str())
        .collect();
    json!({
        "post_list": choices(
            &options.post_list,
            PostList::as_str,
            |v| match v {
                PostList::Log => "Log with small photos",
                PostList::Cards => "Cards",
                PostList::Full => "Whole posts",
                PostList::Dense => "Compact index",
                PostList::Titles => "Titles by year",
                PostList::Sections => "A section for each category",
                PostList::Grid => "Photo grid",
            },
            wanted.chosen("post_list"),
        ),
        "sidebar": choices(
            if sidebars.is_empty() { &[] } else { &options.sidebar },
            Sidebar::as_str,
            |v| sidebar_label(v, rtl),
            wanted.chosen("sidebar"),
        ),
        "sidebars": sidebars,
        "line_length": choices(
            LineLength::ALL,
            LineLength::as_str,
            |v| match v {
                LineLength::Narrow => "Short lines",
                LineLength::Medium => "Medium lines",
                LineLength::Wide => "Long lines",
            },
            wanted.chosen("line_length"),
        ),
        "density": choices(
            Density::ALL,
            Density::as_str,
            |v| match v {
                Density::Airy => "Airy",
                Density::Regular => "Regular",
                Density::Compact => "Compact",
            },
            wanted.chosen("density"),
        ),
        "sticky_bar": wanted.sticky_bar,
    })
}

/// What the Header and images group shows for `wanted`, beside the images.
fn header_group(schema: &ThemeSchema, wanted: &Wanted) -> Value {
    json!({
        "header_style": choices(
            &schema.options.header_style,
            HeaderStyle::as_str,
            |v| match v {
                HeaderStyle::Plain => "Plain",
                HeaderStyle::Photo => "With a photo",
                HeaderStyle::Centered => "Centred",
                HeaderStyle::Bar => "Solid bar",
                HeaderStyle::Masthead => "Masthead",
                HeaderStyle::Compact => "Compact",
                HeaderStyle::Minimal => "Minimal",
            },
            wanted.chosen("header_style"),
        ),
        "featured_images": choices(
            &schema.options.featured_images,
            FeaturedImages::as_str,
            |v| match v {
                FeaturedImages::On => "Show them",
                FeaturedImages::Off => "Hide them",
            },
            wanted.chosen("featured_images"),
        ),
    })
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
    let wanted = Wanted::saved(&saved);
    let opening = Opening {
        said: Said::Outcome(page.said.as_deref().and_then(said)),
        // Beside the outcome of the save that switched it.
        code_switched: wanted.switches_code(&theme.schema)
            && matches!(page.said.as_deref(), Some("saved" | "used")),
        confirm_reset: page.confirm.is_some(),
        images: None,
    };
    render(&state, &session, &who, &theme, &wanted, opening).await
}

/// The screen for the theme the site wears, with a submission of the images
/// form that was refused: its errors stand at their controls and in the one
/// status region.
pub(super) async fn images_refused(
    state: &AppState,
    session: &Session,
    who: &Themer,
    submitted: &Submitted,
    errors: &[ValidationError],
) -> Response {
    let worn = state.theme().site_theme(who.tenant).theme;
    let Some(theme) = state.theme().theme(&worn) else {
        return render_not_found();
    };
    let saved = match saved_settings(state, who.tenant, &theme).await {
        Ok(saved) => saved,
        Err(refusal) => return refusal,
    };
    let reasons: Vec<String> = errors.iter().map(|e| e.message.to_string()).collect();
    let opening = Opening {
        said: Said::Refused(&reasons.join(" ")),
        code_switched: false,
        confirm_reset: false,
        images: Some((submitted, errors)),
    };
    render(state, session, who, &theme, &Wanted::saved(&saved), opening).await
}

/// How the screen opens, beside its controls.
struct Opening<'a> {
    said: Said<'a>,
    /// Say after the outcome that code moved to the device's font.
    code_switched: bool,
    confirm_reset: bool,
    /// A refused submission of the images form, with its errors.
    images: Option<(&'a Submitted, &'a [ValidationError])>,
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
    opening: Opening<'_>,
) -> Response {
    let is_current = state.theme().site_theme(who.tenant).theme == theme.machine_name;
    let viewer = super::helpers::user_context_for(state, &who.user).await;
    // The sides are the site's, whatever language the viewer reads this in.
    let rtl = text_direction_for_language(&state.default_language()) == "rtl";
    let refused = matches!(opening.said, Said::Refused(_));
    let mut context = tera::Context::new();
    context.insert(
        "theme",
        &json!({
            "machine_name": theme.machine_name, "name": theme.name, "for_line": theme.for_line,
        }),
    );
    context.insert("colours", &colours(theme, wanted));
    context.insert("type", &type_group(&theme.schema, wanted));
    context.insert("layout", &layout_group(theme, wanted, rtl));
    context.insert("header", &header_group(&theme.schema, wanted));
    let thumbs = if rtl {
        "look-thumb look-thumb--mirrored"
    } else {
        "look-thumb"
    };
    context.insert("thumbs", thumbs);
    context.insert("form_id", FORM_ID);
    context.insert("code_switched", &opening.code_switched);
    context.insert("is_current", &is_current);
    match opening.said {
        Said::Outcome(message) => context.insert("message", &message),
        Said::Refused(reason) => context.insert("refusal", reason),
    }
    // The Header group's radios and the action bar stand after the form, on
    // either side of the images' own form.
    let customise_form = crate::form::Form::new(FORM_ID)
        .action(format!("{BASE}/customise"))
        .associated_input("header_style")
        .associated_input("featured_images")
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
    if is_current {
        let images = opening.images;
        match admin_theme_images::form(state, session, who, images, true).await {
            Ok(form) => context.insert("images_form", &form),
            Err(refusal) => return refusal,
        }
    }
    if opening.confirm_reset {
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
    let mut page =
        render_admin_template(state, &viewer, "admin/appearance-customise.html", context).await;
    if refused && page.status() == StatusCode::OK {
        *page.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    page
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
    let text = AdminText::for_page(state, &viewer, "/admin/").await;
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
            // Reset puts the choices back, not the owner's own files.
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
            let values = wanted.values(&theme.schema, &saved);
            match try_write(&state, &who, &key, values).await {
                Ok(()) => {}
                // The screen again, as posted, with the reason: nothing was saved.
                Err(WriteError::Refused(reason)) => {
                    let opening = Opening {
                        said: Said::Refused(&reason),
                        code_switched: false,
                        confirm_reset: false,
                        images: None,
                    };
                    return render(&state, &session, &who, &theme, &wanted, opening).await;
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
        Ok(wanted) => wanted.values(&theme.schema, &saved),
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

/// GET /admin/appearance/customise/accent: the accent section and the Type
/// group's note for the controls as they stand, which the script swaps in as
/// they change.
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
    context.insert("type", &type_group(&theme.schema, &wanted));
    let viewer = super::helpers::user_context_for(&state, &who.user).await;
    let text = AdminText::for_page(&state, &viewer, "/admin/").await;
    match text.scope(|| {
        state
            .theme()
            .tera()
            .render("admin/form/customise-fragment.html", &context)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sidebar_is_named_by_side_or_on_a_right_to_left_page_by_reading_order() {
        for (side, ltr, rtl) in [
            (Sidebar::Left, "On the left", "Before the text"),
            (Sidebar::Right, "On the right", "After the text"),
            (Sidebar::None, "In the main column", "In the main column"),
        ] {
            assert_eq!(sidebar_label(side, false), ltr);
            assert_eq!(sidebar_label(side, true), rtl);
        }
    }
}
