//! Admin routes for plugin management (enable/disable), and, for a plugin
//! that declares one, its own settings screen (B358).
//!
//! The listing's enable and disable buttons all submit one form, built and
//! checked through `FormService`: each button is named for what it does and
//! carries its plugin's name.
//!
//! # Settings
//!
//! `/admin/plugins/{name}/settings` renders only the settings `name`'s
//! manifest declares under `[config.settings]`, and reads and writes only
//! `plugin.{name}.{key}` for those keys: an undeclared key in the posted body
//! is never read. A `secret` setting never renders its stored value, only
//! whether one is set; submitting it empty keeps the stored value, and a
//! "Clear" checkbox removes it. See [`crate::plugin::PluginSettingDecl`].

use std::collections::HashMap;

use super::flash;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::config_storage::plugin_config;
use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::{SiteConfig, User};
use crate::plugin::runtime::PluginRuntime;
use crate::plugin::status::{self, STATUS_DISABLED, STATUS_ENABLED};
use crate::plugin::{PluginInfo, PluginSettingDecl, SettingType};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{render_admin_template, render_not_found, require_admin};

/// The one form the listing's enable and disable buttons submit.
const TOGGLE_FORM_ID: &str = "plugin_toggle_form";

/// When an enable or disable reaches the running site.
const RESTART_NOTICE: &str =
    "Changes take effect when the server restarts (all servers, if more than one).";

// =============================================================================
// Template data
// =============================================================================

#[derive(Debug, Serialize)]
struct PluginRow {
    name: String,
    description: String,
    version: String,
    dependencies: String,
    status: String,
    is_installed: bool,
    default_enabled: bool,
    /// The manifest grants `raw_sql`; the listing marks it.
    raw_sql: bool,
    /// The stored status differs from what this server is running: the
    /// change waits for a restart.
    pending_restart: bool,
    /// The plugin's state, as every listing shows one (`ListState`).
    state: super::admin_list::StateView,
    /// Whether the manifest declares at least one `[config.settings]` entry,
    /// so the listing links its settings screen.
    has_settings: bool,
    /// The names of the tools the plugin has registered, live now.
    tools: Vec<String>,
}

/// A declaration the kernel dropped at startup, and why.
#[derive(Debug, Serialize)]
struct DroppedDeclaration {
    plugin: String,
    declaration: String,
    reason: String,
}

/// What a toggle submission asks: the plugin and `enable` or `disable`.
///
/// A listing button posts its action as its name and the plugin as its
/// value (`enable=site`); `plugin_name` and `action` say the same in two
/// fields.
fn toggle_request(posted: &PostedForm) -> (String, String) {
    if let (Some(name), Some(action)) = (posted.get("plugin_name"), posted.get("action")) {
        return (name.to_string(), action.to_string());
    }
    ["enable", "disable"]
        .iter()
        .find_map(|action| {
            posted
                .get(action)
                .map(|name| (name.to_string(), (*action).to_string()))
        })
        .unwrap_or_default()
}

// =============================================================================
// Handlers
// =============================================================================

/// Every tool declaration, Assistant scope and route a plugin declared that the
/// kernel dropped at startup, with the reason: a bad declaration is loud here
/// without failing the boot.
fn dropped_declarations(state: &AppState) -> Vec<DroppedDeclaration> {
    let mut dropped: Vec<DroppedDeclaration> = state
        .plugin_tools()
        .rejections()
        .into_iter()
        .map(|r| DroppedDeclaration {
            plugin: r.plugin,
            declaration: format!("tool {}", r.tool),
            reason: r.reason,
        })
        .collect();
    dropped.extend(
        state
            .assistant_scopes()
            .rejections()
            .iter()
            .map(|r| DroppedDeclaration {
                plugin: r.plugin.clone(),
                declaration: format!("assistant scope {}", r.scope),
                reason: r.reason.clone(),
            }),
    );
    dropped.extend(
        state
            .menu_registry()
            .rejections()
            .iter()
            .map(|r| DroppedDeclaration {
                plugin: r.plugin.clone(),
                declaration: format!("route {}", r.path),
                reason: r.reason.clone(),
            }),
    );
    dropped
}

/// List all plugins.
///
/// GET /admin/plugins
async fn list_plugins(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let discovered = PluginRuntime::discover_plugins(state.plugins_dirs()).await;
    let statuses = match status::get_all_statuses(state.db()).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "failed to get plugin statuses");
            return render_plugin_error(&state, &session, "Failed to load plugin statuses.").await;
        }
    };
    let status_map: std::collections::HashMap<String, &status::PluginStatus> =
        statuses.iter().map(|s| (s.name.clone(), s)).collect();

    let live_tools = state.plugin_tools().live_names_by_plugin();
    let mut rows: Vec<PluginRow> = Vec::new();

    // All discovered plugins
    let mut names: Vec<&String> = discovered.keys().collect();
    names.sort();
    for name in names {
        let (info, _dir) = &discovered[name];
        let (status_str, is_installed) = match status_map.get(name) {
            Some(s) if s.status == STATUS_ENABLED => ("Enabled".to_string(), true),
            Some(_) => ("Disabled".to_string(), true),
            None => ("Not installed".to_string(), false),
        };

        rows.push(PluginRow {
            name: name.clone(),
            description: info.description.clone(),
            version: info.version.clone(),
            dependencies: if info.dependencies.is_empty() {
                "None".to_string()
            } else {
                info.dependencies.join(", ")
            },
            state: super::admin_list::ListState::of_plugin(is_installed, status_str == "Enabled")
                .view(),
            status: status_str,
            is_installed,
            default_enabled: info.default_enabled,
            raw_sql: info.holds_raw_sql(),
            pending_restart: status_map
                .get(name)
                .is_some_and(|s| (s.status == STATUS_ENABLED) != state.is_plugin_enabled(name)),
            has_settings: enabled_plugin_with_settings(&state, name).is_some(),
            tools: live_tools.get(name).cloned().unwrap_or_default(),
        });
    }

    // Installed plugins not on disk
    for ps in &statuses {
        if !discovered.contains_key(&ps.name) {
            let status_str = if ps.status == STATUS_ENABLED {
                "Enabled"
            } else {
                "Disabled"
            };
            rows.push(PluginRow {
                name: ps.name.clone(),
                description: "Not found on disk".to_string(),
                version: ps.version.clone(),
                dependencies: "?".to_string(),
                state: super::admin_list::ListState::of_plugin(true, status_str == "Enabled")
                    .view(),
                status: status_str.to_string(),
                is_installed: true,
                default_enabled: true,
                raw_sql: false,
                pending_restart: (ps.status == STATUS_ENABLED) != state.is_plugin_enabled(&ps.name),
                has_settings: false,
                tools: Vec::new(),
            });
        }
    }

    // The buttons' form, only where there are buttons.
    let toggle_form = if rows.iter().any(|row| row.is_installed) {
        let form = crate::form::Form::new(TOGGLE_FORM_ID)
            .action("/admin/plugins/toggle")
            .attribute("hidden", "hidden");
        match admin_form::render(&state, &session, &user, form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        }
    } else {
        String::new()
    };

    let dropped = dropped_declarations(&state);
    let mut context = tera::Context::new();
    context.insert("dropped", &dropped);
    let raw_sql_count = rows.iter().filter(|row| row.raw_sql).count();
    context.insert("plugins", &rows);
    context.insert("raw_sql_count", &raw_sql_count);
    context.insert("toggle_form", &toggle_form);
    context.insert("toggle_form_id", TOGGLE_FORM_ID);
    context.insert("restart_notice", RESTART_NOTICE);
    context.insert("path", "/admin/plugins");

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/plugin-list.html",
        context,
    )
    .await
}

/// Toggle a plugin's enabled/disabled status.
///
/// POST /admin/plugins/toggle
async fn toggle_plugin(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, TOGGLE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let (plugin_name, action) = toggle_request(&posted);

    // Validate plugin name (alphanumeric + underscore only)
    if plugin_name.is_empty()
        || !plugin_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return render_plugin_error(&state, &session, "Invalid plugin name.").await;
    }

    // Check plugin is installed
    let installed = match status::is_installed(state.db(), &plugin_name).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "failed to check plugin install status");
            return render_plugin_error(&state, &session, "Failed to check plugin status.").await;
        }
    };

    if !installed {
        return render_plugin_error(
            &state,
            &session,
            "Plugin is not installed. Use the CLI to install it first: trovato plugin install",
        )
        .await;
    }

    let (new_status, action_word) = match action.as_str() {
        "enable" => (STATUS_ENABLED, "enabled"),
        "disable" => (STATUS_DISABLED, "disabled"),
        _ => return render_plugin_error(&state, &session, "Invalid action.").await,
    };

    // A plugin the operator put in a slot cannot be disabled out from under it.
    if new_status == STATUS_DISABLED
        && let Some(refusal) = state.slots().disable_refusal(&plugin_name)
    {
        flash::set(
            &session,
            flash::Level::Error,
            crate::i18n::UiMessage::new("{reason}").arg("reason", refusal),
        )
        .await;
        return Redirect::to("/admin/plugins").into_response();
    }

    // Check dependencies before enabling: every declared dependency must be
    // enabled in the stored statuses (mirrors the CLI's install-time check).
    if new_status == STATUS_ENABLED {
        let discovered = PluginRuntime::discover_plugins(state.plugins_dirs()).await;
        if let Some((info, _)) = discovered.get(&plugin_name) {
            let enabled = match status::get_enabled_names(state.db()).await {
                Ok(names) => names,
                Err(e) => {
                    tracing::error!(error = %e, "failed to read enabled plugins");
                    return render_plugin_error(&state, &session, "Failed to check plugin status.")
                        .await;
                }
            };
            for dep in &info.dependencies {
                if !enabled.contains(dep) {
                    let msg = crate::i18n::UiMessage::new(
                        "Cannot enable {plugin}: it depends on {dependency}, which is not enabled.",
                    )
                    .arg("plugin", plugin_name.clone())
                    .arg("dependency", dep.clone())
                    .error();
                    flash::set(&session, flash::Level::Status, msg).await;
                    return Redirect::to("/admin/plugins").into_response();
                }
            }
        }
    }

    // Only the stored status changes. The running server keeps the plugins it
    // started with: every server loads the enabled set once at boot, so a
    // change made here takes effect on each server when it restarts.
    match status::set_status(state.db(), &plugin_name, new_status).await {
        Ok(true) => {
            // A plugin loaded at boot gains or loses its tools at once; a
            // plugin that was not loaded needs the restart the notice names.
            state
                .plugin_tools()
                .set_plugin_live(&plugin_name, new_status == STATUS_ENABLED);
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(
                log_type = "plugin",
                plugin = %plugin_name,
                "plugin {action_word}"
            );
            // Status messages are escaped when they are shown, so this is
            // not escaped here.
            let msg = format!("Plugin '{plugin_name}' {action_word}. {RESTART_NOTICE}");
            flash::set(&session, flash::Level::Status, msg).await;
        }
        Ok(false) => {
            flash::set(
                &session,
                flash::Level::Error,
                crate::i18n::UiMessage::new("Plugin not found."),
            )
            .await;
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to toggle plugin status");
            flash::set(
                &session,
                flash::Level::Error,
                crate::i18n::UiMessage::new("Failed to update plugin status."),
            )
            .await;
        }
    }

    Redirect::to("/admin/plugins").into_response()
}

// =============================================================================
// Helper functions
// =============================================================================

/// `response` with the status of a failed server side operation: the error
/// page renders through the same helper as any admin page, which answers 200.
fn as_server_error(mut response: Response) -> Response {
    *response.status_mut() = axum::http::StatusCode::INTERNAL_SERVER_ERROR;
    response
}

/// Render an error within the admin layout.
///
/// Unlike `helpers::render_error` (bare 400 page) this renders the error
/// inside the full admin chrome using the `admin/plugin-error.html` template.
///
/// The message is inserted raw into the Tera context because the template uses
/// Tera's default autoescape for `.html` files. Pre-escaping would cause
/// double-escaped output (e.g. `&amp;amp;`).
async fn render_plugin_error(state: &AppState, session: &Session, message: &str) -> Response {
    let mut context = tera::Context::new();
    context.insert("error_message", message);
    context.insert("path", "/admin/plugins");
    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/plugin-error.html",
        context,
    )
    .await
}

// =============================================================================
// Router
// =============================================================================

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/plugins", get(list_plugins))
        .route("/admin/plugins/toggle", post(toggle_plugin))
        .route(
            "/admin/plugins/{name}/settings",
            get(plugin_settings_form).post(plugin_settings_submit),
        )
}

// =============================================================================
// Plugin settings (B358)
// =============================================================================

/// The form id of one plugin's settings form, unique per plugin so more than
/// one can be open in the same session.
fn settings_form_id(plugin: &str) -> String {
    format!("plugin_settings_form__{plugin}")
}

/// The `site_config` key one of `plugin`'s declared settings is stored under.
fn setting_key(plugin: &str, name: &str) -> String {
    format!("plugin.{plugin}.{name}")
}

/// The posted field name of a `secret` setting's "Clear" checkbox.
fn clear_field_name(name: &str) -> String {
    format!("{name}__clear")
}

/// `name`'s running plugin, only when it is enabled on this server and
/// declares at least one setting; `None` either way is the screen's 404, and
/// the listing shows its "Settings" link on exactly the same answer.
///
/// Reads the manifest already compiled into `state.plugin_runtime()` at
/// startup rather than rediscovering every plugin's `.info.toml` from disk.
fn enabled_plugin_with_settings(
    state: &AppState,
    name: &str,
) -> Option<std::sync::Arc<crate::plugin::CompiledPlugin>> {
    if !state.is_plugin_enabled(name) {
        return None;
    }
    state
        .plugin_runtime()
        .get_plugin(name)
        .filter(|p| !p.info.config.settings.is_empty())
}

/// The stored value of every setting `settings` declares, keyed by its own
/// name (not the namespaced `site_config` key), in one query.
///
/// A failed read is returned as an error rather than an empty map: an empty
/// map reads as "nothing stored", which would show a secret as unset and let
/// a Clear submission report success without actually deleting anything.
async fn load_setting_values(
    pool: &sqlx::PgPool,
    plugin: &str,
    settings: &std::collections::BTreeMap<String, PluginSettingDecl>,
) -> anyhow::Result<HashMap<String, serde_json::Value>> {
    let keys: Vec<String> = settings
        .keys()
        .map(|name| setting_key(plugin, name))
        .collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let stored = SiteConfig::get_many(pool, &key_refs).await?;
    Ok(settings
        .keys()
        .filter_map(|name| {
            stored
                .get(&setting_key(plugin, name))
                .map(|value| (name.clone(), value.clone()))
        })
        .collect())
}

/// A stored boolean. `host::variables_set` stores every value as a JSON string,
/// so `"true"` and `"false"` read the same as the JSON booleans this screen
/// writes.
fn stored_bool(value: Option<&serde_json::Value>) -> Option<bool> {
    match value? {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A stored whole number, from a JSON number or a numeric JSON string (see
/// [`stored_bool`]).
fn stored_i64(value: Option<&serde_json::Value>) -> Option<i64> {
    match value? {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A `bool` setting's effective value: what is stored, or the manifest's
/// `default` when nothing is, or `false` when neither says. The GET form and
/// the save comparison both call this, so a setting whose default is `true`
/// and has never been saved reads the same both places: checked on the form,
/// and "on" for the purpose of noticing a submission that unchecks it.
fn effective_bool(value: Option<&serde_json::Value>, decl: &PluginSettingDecl) -> bool {
    stored_bool(value)
        .or_else(|| decl.default.as_ref().and_then(|d| d.as_bool()))
        .unwrap_or(false)
}

/// What one setting's field shows: `stored` is this plugin's settings by
/// name (as [`load_setting_values`] returns), `posted` is `Some` only when
/// redisplaying a submission that failed validation.
///
/// A `secret` setting ignores `posted` even then: its "set" status always
/// reflects what is stored, because nothing was saved, and its password
/// input is always left blank so a typed secret is never echoed back into
/// the page.
fn build_setting_element(
    name: &str,
    decl: &PluginSettingDecl,
    stored: &HashMap<String, serde_json::Value>,
    posted: Option<&PostedForm>,
) -> FormElement {
    let value = stored.get(name);
    let element = match decl.kind() {
        Some(SettingType::Bool) => {
            let checked = match posted {
                Some(p) => p.contains(name),
                None => effective_bool(value, decl),
            };
            FormElement::checkbox().default_value(checked)
        }
        Some(SettingType::Integer) => {
            let text = match posted {
                Some(p) => p.get(name).unwrap_or_default().to_string(),
                None => stored_i64(value)
                    .or_else(|| decl.default.as_ref().and_then(|d| d.as_integer()))
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
            };
            let mut el = FormElement::input("number").default_value(text);
            if let Some(min) = decl.min {
                el = el.attribute("min", min.to_string());
            }
            if let Some(max) = decl.max {
                el = el.attribute("max", max.to_string());
            }
            el
        }
        Some(SettingType::Text) => {
            let text = match posted {
                Some(p) => p.get(name).unwrap_or_default().to_string(),
                None => value
                    .and_then(|v| v.as_str())
                    .or_else(|| decl.default.as_ref().and_then(|d| d.as_str()))
                    .unwrap_or_default()
                    .to_string(),
            };
            FormElement::textarea(6).default_value(text)
        }
        Some(SettingType::Secret) => {
            let set = !plugin_config::is_empty_secret(value);
            let status = if set {
                "Currently set."
            } else {
                "Not currently set."
            };
            FormElement::fieldset()
                .child(
                    format!("{name}__status"),
                    FormElement::markup(format!(r#"<p class="description">{status}</p>"#)),
                )
                .child(name, {
                    let mut password = FormElement::password()
                        .title("New value")
                        .description("Leave blank to keep the current value.");
                    if let Some(max_length) = decl.effective_max_length() {
                        password = password.attribute("maxlength", max_length.to_string());
                    }
                    password
                })
                .child(
                    clear_field_name(name),
                    FormElement::checkbox()
                        .title("Clear")
                        .description("Remove the stored value."),
                )
        }
        // "string" and any other value `kind()` has already refused at
        // manifest parse; only `string` reaches here in practice.
        None | Some(SettingType::String) => {
            let text = match posted {
                Some(p) => p.get(name).unwrap_or_default().to_string(),
                None => value
                    .and_then(|v| v.as_str())
                    .or_else(|| decl.default.as_ref().and_then(|d| d.as_str()))
                    .unwrap_or_default()
                    .to_string(),
            };
            let mut el = FormElement::textfield().default_value(text);
            if let Some(max_length) = decl.effective_max_length() {
                el = el.attribute("maxlength", max_length.to_string());
            }
            el
        }
    };
    let element = element.title(decl.label.clone());
    match &decl.help {
        Some(help) => element.description(help.clone()),
        None => element,
    }
}

/// Build the settings form for `plugin`'s declared settings.
fn settings_form(plugin: &str, info: &PluginInfo, values: &SettingsDisplay) -> crate::form::Form {
    let mut form = crate::form::Form::new(settings_form_id(plugin))
        .action(format!("/admin/plugins/{plugin}/settings"));
    for (weight, (name, decl)) in info.config.settings.iter().enumerate() {
        let element =
            build_setting_element(name, decl, &values.stored, values.posted).weight(weight as i32);
        form = form.element(name.clone(), element);
    }
    form.element("op", FormElement::submit("Save settings").weight(1000))
}

/// What [`build_setting_element`] needs for every declared setting at once.
struct SettingsDisplay<'a> {
    stored: HashMap<String, serde_json::Value>,
    posted: Option<&'a PostedForm>,
}

/// Render the settings screen: the form, with `errors` beside it.
async fn render_settings(
    state: &AppState,
    session: &Session,
    user: &User,
    plugin: &str,
    info: &PluginInfo,
    values: &SettingsDisplay<'_>,
    errors: &[ValidationError],
) -> Response {
    let form = settings_form(plugin, info, values);
    let html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("settings_form", &html);
    context.insert("plugin_name", plugin);
    context.insert("path", &format!("/admin/plugins/{plugin}/settings"));
    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/plugin-settings.html",
        context,
    )
    .await
}

/// Render the settings form for an enabled plugin that declares at least one
/// setting.
///
/// GET /admin/plugins/{name}/settings
async fn plugin_settings_form(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
) -> Response {
    let user = match require_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(compiled) = enabled_plugin_with_settings(&state, &name) else {
        return render_not_found();
    };
    let info = &compiled.info;
    let stored = match load_setting_values(state.db(), &name, &info.config.settings).await {
        Ok(stored) => stored,
        Err(e) => {
            tracing::error!(error = %e, plugin = %name, "failed to read plugin settings");
            return as_server_error(
                render_plugin_error(&state, &session, "Failed to load settings.").await,
            );
        }
    };
    let values = SettingsDisplay {
        stored,
        posted: None,
    };
    render_settings(&state, &session, &user, &name, info, &values, &[]).await
}

/// Check what was posted for `info`'s declared settings: each `string`,
/// `text` and `secret` against its `max_length`, each `integer` as a whole
/// number inside its `min`/`max`. An undeclared posted field is never looked
/// at, because this walks the declarations, not the post body.
fn validate_settings(info: &PluginInfo, posted: &PostedForm) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    for (name, decl) in &info.config.settings {
        match decl.kind() {
            Some(SettingType::Integer) => {
                let raw = posted.get(name).unwrap_or_default().trim();
                if raw.is_empty() {
                    continue;
                }
                match raw.parse::<i64>() {
                    Ok(n) => {
                        if decl.min.is_some_and(|min| n < min)
                            || decl.max.is_some_and(|max| n > max)
                        {
                            errors.push(ValidationError::field(
                                name.clone(),
                                format!(
                                    "{} must be a whole number between {} and {}.",
                                    decl.label,
                                    decl.min.map(|m| m.to_string()).unwrap_or_default(),
                                    decl.max.map(|m| m.to_string()).unwrap_or_default()
                                ),
                            ));
                        }
                    }
                    Err(_) => errors.push(ValidationError::field(
                        name.clone(),
                        format!("{} must be a whole number.", decl.label),
                    )),
                }
            }
            Some(SettingType::String | SettingType::Text | SettingType::Secret) => {
                let raw = posted.get(name).unwrap_or_default();
                if let Some(limit) = decl.effective_max_length()
                    && raw.chars().count() > limit as usize
                {
                    errors.push(ValidationError::field(
                        name.clone(),
                        format!("{} must be at most {limit} characters.", decl.label),
                    ));
                }
            }
            Some(SettingType::Bool) | None => {}
        }
    }
    errors
}

/// What [`save_settings`] did.
struct SaveOutcome {
    /// The settings whose effective value changed, for the audit log, which
    /// never carries a value.
    changed: Vec<String>,
    /// Whether any row was written or removed, which is what other servers
    /// and the field access cache must be told about.
    wrote: bool,
}

/// Save the submission: only the keys `info` declares, by their declared
/// type.
///
/// Every write runs on one transaction, committed only once every declared
/// setting has been written: a submission that changes several settings at
/// once must not leave readers seeing some of them applied and others not,
/// nor let the audit log name a change that a later write in the same
/// submission then failed to make.
///
/// A `bool` with no stored row is written even when the submission leaves it
/// at the form's default: `host::variables_get` answers a missing row with
/// the plugin's own fallback and never reads the manifest's `default`, so the
/// value the administrator saw has to be stored for the plugin to read it.
async fn save_settings(
    pool: &sqlx::PgPool,
    plugin: &str,
    info: &PluginInfo,
    posted: &PostedForm,
    stored: &HashMap<String, serde_json::Value>,
) -> anyhow::Result<SaveOutcome> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    let mut changed = Vec::new();
    let mut written = Vec::new();
    // One pass over the post body, so each setting looks its value up in a
    // map rather than scanning every posted pair.
    let mut index: HashMap<&str, &str> = HashMap::new();
    for (k, v) in &posted.0 {
        index.entry(k.as_str()).or_insert(v.as_str());
    }
    let mut tx = pool.begin().await?;
    for (name, decl) in &info.config.settings {
        let full_key = setting_key(plugin, name);
        match decl.kind() {
            Some(SettingType::Bool) => {
                let new = index.contains_key(name.as_str());
                let old = effective_bool(stored.get(name), decl);
                if new != old || !stored.contains_key(name) {
                    SiteConfig::set_in(
                        &mut *tx,
                        &full_key,
                        serde_json::json!(new),
                        DEFAULT_TENANT_ID,
                    )
                    .await?;
                    written.push(full_key);
                    if new != old {
                        changed.push(name.clone());
                    }
                }
            }
            Some(SettingType::Integer) => {
                let raw = index.get(name.as_str()).copied().unwrap_or_default().trim();
                if raw.is_empty() {
                    if stored.contains_key(name) {
                        SiteConfig::delete_in(&mut *tx, &full_key).await?;
                        written.push(full_key);
                        changed.push(name.clone());
                    }
                } else if let Ok(n) = raw.parse::<i64>()
                    && stored_i64(stored.get(name)) != Some(n)
                {
                    SiteConfig::set_in(
                        &mut *tx,
                        &full_key,
                        serde_json::json!(n),
                        DEFAULT_TENANT_ID,
                    )
                    .await?;
                    written.push(full_key);
                    changed.push(name.clone());
                }
            }
            Some(SettingType::String | SettingType::Text) => {
                let raw = index.get(name.as_str()).copied().unwrap_or_default();
                if stored.get(name).and_then(|v| v.as_str()) != Some(raw) {
                    SiteConfig::set_in(
                        &mut *tx,
                        &full_key,
                        serde_json::json!(raw),
                        DEFAULT_TENANT_ID,
                    )
                    .await?;
                    written.push(full_key);
                    changed.push(name.clone());
                }
            }
            Some(SettingType::Secret) => {
                let clear = index.contains_key(clear_field_name(name).as_str());
                let raw = index.get(name.as_str()).copied().unwrap_or_default();
                if clear {
                    if stored.contains_key(name) {
                        SiteConfig::delete_in(&mut *tx, &full_key).await?;
                        written.push(full_key);
                        changed.push(name.clone());
                    }
                } else if !raw.is_empty() && stored.get(name).and_then(|v| v.as_str()) != Some(raw)
                {
                    SiteConfig::set_in(
                        &mut *tx,
                        &full_key,
                        serde_json::json!(raw),
                        DEFAULT_TENANT_ID,
                    )
                    .await?;
                    written.push(full_key);
                    changed.push(name.clone());
                }
                // Posted empty with no Clear, or the value already stored:
                // nothing to do.
            }
            None => {}
        }
    }
    tx.commit().await?;
    // Every server drops its in-memory site config, as `SiteConfig::set` does,
    // once the writes above are visible to a fresh read.
    for full_key in &written {
        crate::models::site_config::bump_for_key(full_key);
        crate::models::site_config::purge_for_key(full_key);
    }
    Ok(SaveOutcome {
        changed,
        wrote: !written.is_empty(),
    })
}

/// Save the submitted settings.
///
/// POST /admin/plugins/{name}/settings
async fn plugin_settings_submit(
    State(state): State<AppState>,
    session: Session,
    Path(name): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_admin(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let Some(compiled) = enabled_plugin_with_settings(&state, &name) else {
        return render_not_found();
    };
    let info = &compiled.info;
    let stored = match load_setting_values(state.db(), &name, &info.config.settings).await {
        Ok(stored) => stored,
        Err(e) => {
            tracing::error!(error = %e, plugin = %name, "failed to read plugin settings");
            return as_server_error(
                render_plugin_error(&state, &session, "Failed to load settings.").await,
            );
        }
    };
    let errors = validate_settings(info, &posted);
    let form_id = settings_form_id(&name);
    let form_state = match admin_form::check(&state, &session, &user, &posted, &form_id, errors)
        .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            let values = SettingsDisplay {
                stored,
                posted: Some(&posted),
            };
            return render_settings(&state, &session, &user, &name, info, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    };

    let outcome = match save_settings(state.db(), &name, info, &posted, &stored).await {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::error!(error = %e, plugin = %name, "failed to save plugin settings");
            return as_server_error(
                render_admin_template(
                    &state,
                    &crate::routes::helpers::get_user_context(&session, &state).await,
                    "admin/plugin-error.html",
                    {
                        let mut context = tera::Context::new();
                        context.insert("error_message", "Failed to save settings.");
                        context.insert("path", &format!("/admin/plugins/{name}/settings"));
                        context
                    },
                )
                .await,
            );
        }
    };
    if outcome.wrote {
        // A setting may feed a `tap_field_access` plugin's rules, as a
        // variable written by the plugin itself can (`host/variables.rs`):
        // flush this server's field access decisions now and tell the others.
        state.items().flush_field_access_cache();
        crate::cache::generation::bump(crate::cache::generation::CacheKind::FieldAccess);
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(
        log_type = "plugin",
        plugin = %name,
        settings = ?outcome.changed,
        "plugin settings updated"
    );
    flash::set(&session, flash::Level::Status, "Settings saved.").await;
    Redirect::to(&format!("/admin/plugins/{name}/settings")).into_response()
}

#[cfg(test)]
// Tests may panic on a broken fixture, as the other unit test modules allow.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::Path as FsPath;

    fn info(settings: &str) -> PluginInfo {
        PluginInfo::parse_str(
            &format!("name = \"demo\"\ndescription = \"d\"\nversion = \"1.0.0\"\n{settings}"),
            FsPath::new("demo.info.toml"),
        )
        .expect("manifest parses")
    }

    fn posted(pairs: &[(&str, &str)]) -> PostedForm {
        PostedForm(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }

    fn errored(errors: &[ValidationError]) -> Vec<String> {
        errors.iter().map(|e| format!("{e:?}")).collect()
    }

    /// Each declared type is checked on the server by its own rule, and a
    /// field that is not declared is never looked at.
    #[test]
    fn validation_follows_the_declared_type() {
        let info = info(
            "[config.settings.count]\nlabel = \"Count\"\ntype = \"integer\"\nmin = 1\nmax = 10\n\
             [config.settings.name]\nlabel = \"Name\"\ntype = \"string\"\nmax_length = 5\n\
             [config.settings.notes]\nlabel = \"Notes\"\ntype = \"text\"\nmax_length = 8\n\
             [config.settings.token]\nlabel = \"Token\"\ntype = \"secret\"\nmax_length = 4\n\
             [config.settings.flag]\nlabel = \"Flag\"\ntype = \"bool\"\n",
        );
        let ok = posted(&[
            ("count", "10"),
            ("name", "abcde"),
            ("notes", "12345678"),
            ("token", "abcd"),
            ("undeclared", "anything at all, however long"),
        ]);
        assert!(validate_settings(&info, &ok).is_empty());
        for (field, value) in [
            ("count", "0"),
            ("count", "11"),
            ("count", "ten"),
            ("count", "1.5"),
            ("name", "abcdef"),
            ("notes", "123456789"),
            ("token", "abcde"),
        ] {
            let errors = validate_settings(&info, &posted(&[(field, value)]));
            assert_eq!(
                errors.len(),
                1,
                "{field}={value} must be refused: {:?}",
                errored(&errors)
            );
        }
        // An empty integer is allowed: it removes the stored value.
        assert!(validate_settings(&info, &posted(&[("count", "")])).is_empty());
    }

    /// `host::variables_set` stores every value as a JSON string, so the
    /// screen reads `"true"` and `"5"` as the boolean and the number they say.
    #[test]
    fn stored_values_written_as_strings_read_back() {
        use serde_json::json;
        assert_eq!(stored_bool(Some(&json!(true))), Some(true));
        assert_eq!(stored_bool(Some(&json!("true"))), Some(true));
        assert_eq!(stored_bool(Some(&json!("false"))), Some(false));
        assert_eq!(stored_bool(Some(&json!("maybe"))), None);
        assert_eq!(stored_bool(None), None);
        assert_eq!(stored_i64(Some(&json!(5))), Some(5));
        assert_eq!(stored_i64(Some(&json!("5"))), Some(5));
        assert_eq!(stored_i64(Some(&json!("five"))), None);
    }

    /// A boolean with nothing stored is shown as its manifest default, and a
    /// stored string `"false"` wins over a default of true.
    #[test]
    fn effective_bool_prefers_the_stored_value_then_the_default() {
        use serde_json::json;
        let info =
            info("[config.settings.flag]\nlabel = \"Flag\"\ntype = \"bool\"\ndefault = true\n");
        let decl = &info.config.settings["flag"];
        assert!(effective_bool(None, decl));
        assert!(!effective_bool(Some(&json!("false")), decl));
        assert!(effective_bool(Some(&json!("true")), decl));
    }
}
