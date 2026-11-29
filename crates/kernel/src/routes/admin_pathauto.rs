//! Admin routes for pathauto (automatic path alias) configuration.
//!
//! Provides settings and bulk-regeneration endpoints for the pathauto
//! pattern system. Patterns are stored as a JSON object in `site_config`
//! under the key `pathauto_patterns`. Every form here goes through
//! `FormService` (`admin_form`): the patterns form and each type's
//! Regenerate button.

use std::collections::HashMap;

use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::{Item, SiteConfig, User};
use crate::services::pathauto::update_alias_item;
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_nav::AdminText;
use super::helpers::{
    is_valid_machine_name, render_admin_template, render_error, render_server_error,
    require_permission,
};

/// The patterns form.
const PATHAUTO_FORM_ID: &str = "pathauto_form";

/// Session key for flash messages on the pathauto settings page.
const FLASH_KEY: &str = "pathauto_flash";

/// Maximum number of items to regenerate aliases for in a single request.
///
/// Regeneration is synchronous and runs one DB round-trip per item, so an
/// unbounded operation would block an Axum worker thread for an arbitrary
/// amount of time and exhaust memory on large datasets. Administrators with
/// sites that exceed this limit should run regeneration via the CLI.
const MAX_REGENERATE_ITEMS: usize = 10_000;

/// Path prefixes that the alias middleware explicitly skips.
///
/// Patterns that expand to one of these prefixes generate aliases that are
/// never resolved by the middleware, and may shadow system routes. They are
/// rejected at save time to prevent administrator confusion.
const RESERVED_PATTERN_PREFIXES: &[&str] = &[
    "admin/", "api/", "user/", "item/", "static/", "install/", "system/", "health",
];

/// One content type's row in the patterns table.
#[derive(Debug, Serialize)]
struct PatternRow {
    machine_name: String,
    label: String,
    /// The saved pattern; empty when the type has none.
    pattern: String,
    /// The type's Regenerate button, drawn by the form templates.
    regenerate: String,
}

// =============================================================================
// Handlers
// =============================================================================

/// The patterns form: one field per content type, `pattern.{machine_name}`,
/// holding `patterns`.
fn pathauto_form(
    types: &[(String, String)],
    patterns: &HashMap<String, String>,
    text: &AdminText,
) -> crate::form::Form {
    let mut form = crate::form::Form::new(PATHAUTO_FORM_ID).action("/admin/config/pathauto");
    for (weight, (machine_name, label)) in types.iter().enumerate() {
        form = form.element(
            format!("pattern.{machine_name}"),
            FormElement::textfield()
                .title(text.text("URL pattern for {type}", &[("type", label)]))
                .placeholder(text.text(
                    "e.g. {example}",
                    &[("example", &format!("{machine_name}s/[title]"))],
                ))
                .default_value(patterns.get(machine_name).cloned().unwrap_or_default())
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "none")
                .weight(weight as i32),
        );
    }
    form.element(
        "op",
        FormElement::submit("Save configuration").weight(i32::MAX),
    )
}

/// The saved patterns, by content type machine name.
async fn saved_patterns(state: &AppState) -> Result<serde_json::Value, Response> {
    match SiteConfig::get(state.db(), "pathauto_patterns").await {
        Ok(v) => Ok(v.unwrap_or(serde_json::json!({}))),
        Err(e) => {
            tracing::error!(error = %e, "failed to load pathauto patterns");
            Err(render_server_error(
                "Failed to load pathauto configuration.",
            ))
        }
    }
}

/// Draw the settings page. `shown` are the patterns the form holds (the
/// saved ones, or a submission shown again with `errors`).
async fn render_page(
    state: &AppState,
    session: &Session,
    user: &User,
    shown: Option<HashMap<String, String>>,
    errors: &[ValidationError],
) -> Response {
    let content_types = state.content_types().list_all().await;
    let saved = match saved_patterns(state).await {
        Ok(saved) => saved,
        Err(response) => return response,
    };
    let saved: HashMap<String, String> = content_types
        .iter()
        .map(|ct| {
            let pat = saved
                .get(&ct.machine_name)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            (ct.machine_name.clone(), pat)
        })
        .collect();
    let shown = shown.unwrap_or_else(|| saved.clone());

    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let text = AdminText::for_page(state, &viewer, "/admin/").await;
    let types: Vec<(String, String)> = content_types
        .iter()
        .map(|ct| (ct.machine_name.clone(), ct.label.clone()))
        .collect();

    let form = if types.is_empty() {
        String::new()
    } else {
        match admin_form::render(
            state,
            session,
            user,
            pathauto_form(&types, &shown, &text),
            errors,
        )
        .await
        {
            Ok(html) => html,
            Err(response) => return response,
        }
    };

    let buttons = types
        .iter()
        .map(|(machine_name, label)| RowForm {
            action: "/admin/config/pathauto/regenerate".to_string(),
            label: text.text("Regenerate aliases for {type}", &[("type", label)]),
            question: Some(text.text(
                "Save pattern changes first. Regenerate aliases for all {type} items using the saved pattern?",
                &[("type", label)],
            )),
            class: "button button--secondary button--small".to_string(),
            hidden: vec![("item_type".to_string(), machine_name.clone())],
        })
        .collect();
    let buttons = match admin_form::row_forms(state, session, user, buttons).await {
        Ok(buttons) => buttons,
        Err(response) => return response,
    };
    let rows: Vec<PatternRow> = types
        .into_iter()
        .zip(buttons)
        .map(|((machine_name, label), regenerate)| PatternRow {
            pattern: saved.get(&machine_name).cloned().unwrap_or_default(),
            machine_name,
            label,
            regenerate,
        })
        .collect();

    let flash: Option<String> = session.remove(FLASH_KEY).await.ok().flatten();

    let mut context = tera::Context::new();
    context.insert("form", &form);
    context.insert("rows", &rows);
    context.insert("path", "/admin/config/pathauto");
    if let Some(msg) = flash {
        context.insert("flash", &msg);
    }

    render_admin_template(state, &viewer, "admin/pathauto.html", context).await
}

/// Pathauto configuration page.
///
/// Renders a form with a text field for each registered content type's URL
/// pattern, pre-populated from `site_config`, and a table of the saved
/// patterns with each type's Regenerate button.
///
/// GET /admin/config/pathauto
async fn pathauto_config_page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_page(&state, &session, &user, None, &[]).await
}

/// Save pathauto patterns.
///
/// Accepts form fields named `pattern.{machine_name}` (one per content type).
/// Empty patterns are dropped (removing a pattern disables alias generation
/// for that type going forward; existing aliases are not deleted).
///
/// Keys that are not valid machine names are silently ignored — they cannot
/// originate from the admin UI and indicate a crafted request. Patterns whose
/// leading path segment collides with a reserved system prefix (e.g. `admin/`,
/// `api/`) are rejected with a 400 error, since the alias middleware skips
/// those paths and such patterns would generate unreachable aliases.
///
/// POST /admin/config/pathauto
async fn save_pathauto_config(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        PATHAUTO_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let shown = posted
                .0
                .iter()
                .filter_map(|(k, v)| {
                    k.strip_prefix("pattern.")
                        .map(|name| (name.to_string(), v.clone()))
                })
                .collect();
            return render_page(&state, &session, &user, Some(shown), &errors).await;
        }
        Err(Err(response)) => return response,
    }

    // Collect non-empty patterns from fields prefixed with "pattern.".
    let mut patterns = serde_json::Map::new();
    for (key, value) in &posted.0 {
        let Some(type_name) = key.strip_prefix("pattern.") else {
            continue;
        };

        // Guard: a field literally named "pattern." yields an empty suffix.
        if type_name.is_empty() {
            continue;
        }

        // Only accept keys that are valid content type machine names. This
        // prevents crafted requests from polluting site_config with arbitrary
        // JSON keys. Our own form only ever generates valid machine names.
        if !is_valid_machine_name(type_name) {
            continue;
        }

        let trimmed = value.trim();
        if trimmed.is_empty() {
            // Empty pattern = remove alias generation for this type.
            continue;
        }

        // Reject patterns whose leading segment collides with a system prefix.
        // The alias middleware never resolves paths starting with these prefixes,
        // so such patterns would create unreachable aliases and could shadow
        // system routes.
        if RESERVED_PATTERN_PREFIXES
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
        {
            return render_error(&format!(
                "Pattern for '{type_name}' begins with a reserved path prefix (e.g. admin/, api/, user/). \
                 The alias middleware skips these paths, so the alias would never resolve. \
                 Choose a different prefix."
            ));
        }

        patterns.insert(
            type_name.to_string(),
            serde_json::Value::String(trimmed.to_string()),
        );
    }

    if let Err(e) = SiteConfig::set(
        state.db(),
        "pathauto_patterns",
        serde_json::Value::Object(patterns),
    )
    .await
    {
        tracing::error!(error = %e, "failed to save pathauto patterns");
        return render_server_error("Failed to save pathauto configuration.");
    }

    let _ = session.insert(FLASH_KEY, "Pathauto patterns saved.").await;
    Redirect::to("/admin/config/pathauto").into_response()
}

/// Regenerate path aliases for all items of a given content type.
///
/// Validates that the requested content type is registered, then iterates
/// every item of that type (up to [`MAX_REGENERATE_ITEMS`]), calls
/// [`update_alias_item`] for each, and counts how many aliases were created
/// or updated. Items whose alias already matches the current pattern are
/// skipped automatically.
///
/// Returns a 400 error if the content type is unrecognized or the item
/// count exceeds the per-request limit.
///
/// POST /admin/config/pathauto/regenerate
async fn regenerate_aliases(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_error(
                errors
                    .first()
                    .map_or("The form could not be submitted.", |e| e.message.as_str()),
            );
        }
        Err(Err(response)) => return response,
    }
    let item_type = posted.get("item_type").unwrap_or_default().to_string();

    // Validate that the requested type is actually registered. This prevents
    // log noise and accidental regeneration calls for non-existent types from
    // crafted requests.
    let content_types = state.content_types().list_all().await;
    if !content_types.iter().any(|ct| ct.machine_name == item_type) {
        return render_error("Unknown content type. Select a type from the list.");
    }

    let items = match Item::list_by_type(state.db(), &item_type).await {
        Ok(items) => items,
        Err(e) => {
            tracing::error!(error = %e, item_type = %item_type, "failed to list items for regeneration");
            return render_server_error("Failed to load items for alias regeneration.");
        }
    };

    // Guard against accidentally blocking a worker thread for an unbounded
    // duration. Sites that exceed this limit should run regeneration offline.
    if items.len() > MAX_REGENERATE_ITEMS {
        return render_error(&format!(
            "Too many items to regenerate in one request ({} found; limit is {}). \
             Run regeneration from the command line for large datasets.",
            items.len(),
            MAX_REGENERATE_ITEMS
        ));
    }

    let mut count: u64 = 0;
    for item in &items {
        match update_alias_item(state.db(), item).await {
            Ok(Some(_)) => count += 1,
            Ok(None) => {} // alias already matches or no pattern configured
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    item_id = %item.id,
                    "failed to update alias during pathauto regeneration"
                );
            }
        }
    }

    tracing::info!(
        item_type = %item_type,
        aliases_updated = count,
        "pathauto regeneration complete"
    );

    let msg = match count {
        1 => format!("1 alias created or updated for '{item_type}'."),
        n => format!("{n} aliases created or updated for '{item_type}'."),
    };
    let _ = session.insert(FLASH_KEY, msg).await;
    Redirect::to("/admin/config/pathauto").into_response()
}

// =============================================================================
// Router
// =============================================================================

/// Build the pathauto admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/admin/config/pathauto",
            get(pathauto_config_page).post(save_pathauto_config),
        )
        .route(
            "/admin/config/pathauto/regenerate",
            post(regenerate_aliases),
        )
}
