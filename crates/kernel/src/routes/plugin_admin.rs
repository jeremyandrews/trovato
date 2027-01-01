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
//! "Clear" checkbox removes it. See [`crate::settings_schema`].

use super::flash;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use serde_json::{Map, Value};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::{SiteConfig, User};
use crate::plugin::PluginInfo;
use crate::plugin::discovery::{self, Discovery};
use crate::plugin::lifecycle::{self, LifecycleError};
use crate::plugin::status::{self, STATUS_ENABLED};
use crate::settings_schema::form::{build_form, form_errors, posted_values, values_from_post};
use crate::settings_schema::{FieldKind, SettingsSchema, ValidationContext};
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
    /// Installed and set up (enabled at least once since it was installed or
    /// last uninstalled, or holding applied migrations or permissions):
    /// something to uninstall, so a disabled one offers Uninstall.
    set_up: bool,
    default_enabled: bool,
    /// The manifest grants `raw_sql`; the listing marks it.
    raw_sql: bool,
    /// The tables the manifest declares in `db_tables`, beyond the ones the
    /// plugin's own migrations create.
    db_tables: Vec<String>,
    /// The stored status differs from what this server is running: the
    /// change waits for a restart.
    pending_restart: bool,
    /// Why it is enabled and did not load on this server, else `None`.
    failed: Option<String>,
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

/// A field a plugin declared on one of its types and no longer declares: the
/// type keeps it, with its values ([`crate::content::declared`]).
#[derive(Debug, Serialize)]
struct UndeclaredField {
    plugin: String,
    item_type: String,
    field: String,
    label: String,
}

/// Every field a plugin stopped declaring, by plugin, type and field.
async fn undeclared_fields(state: &AppState) -> Vec<UndeclaredField> {
    let types = match crate::models::ItemType::list(state.db()).await {
        Ok(types) => types,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read the item types for the plugin page");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for row in types {
        for field in crate::content::declared::undeclared_fields(&row.settings) {
            let label = row
                .settings
                .get("fields")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .find(|f| f.get("field_name").and_then(serde_json::Value::as_str) == Some(&field))
                .and_then(|f| f.get("label"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(UndeclaredField {
                plugin: row.plugin.clone(),
                item_type: row.type_name.clone(),
                field,
                label,
            });
        }
    }
    out.sort_by(|a, b| {
        (&a.plugin, &a.item_type, &a.field).cmp(&(&b.plugin, &b.item_type, &b.field))
    });
    out
}

/// A plugin on the disk or enabled that does not load, and why.
#[derive(Debug, Serialize)]
struct RefusedPlugin {
    plugin: String,
    reason: String,
}

/// Every plugin that does not load: refused where plugins are found, then the
/// enabled ones this server could not load when it started.
fn refused_plugins(state: &AppState, discovery: &Discovery) -> Vec<RefusedPlugin> {
    let mut refused: Vec<RefusedPlugin> = discovery
        .refused
        .iter()
        .map(|refusal| RefusedPlugin {
            plugin: refusal.plugin.clone(),
            reason: refusal.error.clone(),
        })
        .collect();
    for failed in state.plugin_runtime().load_errors() {
        if refused.iter().all(|r| r.plugin != failed.plugin) {
            // A refusal names its directories; a module that fails need not.
            let mut reason = failed.error.clone();
            if let Some((_, dir)) = discovery.found.get(&failed.plugin) {
                let dir = dir.display().to_string();
                if !reason.contains(&dir) {
                    reason = format!("{dir}: {reason}");
                }
            }
            refused.push(RefusedPlugin {
                plugin: failed.plugin.clone(),
                reason,
            });
        }
    }
    refused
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
    ["enable", "disable", "uninstall"]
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
    dropped.extend(
        state
            .plugin_permissions()
            .rejections()
            .iter()
            .map(|r| DroppedDeclaration {
                plugin: r.plugin.clone(),
                declaration: format!("permission {}", r.name),
                reason: r.reason.clone(),
            }),
    );
    // The plugin routes the router skipped: at a kernel path, under a kernel
    // reserved prefix (B364), or beside a gather, network wide or on a site.
    let skips = state.plugin_route_skips();
    dropped.extend(skips.shared.iter().map(|r| DroppedDeclaration {
        plugin: r.plugin.clone(),
        declaration: format!("route {} {}", r.method, r.path),
        reason: r.reason.clone(),
    }));
    dropped.extend(skips.sites.iter().flat_map(|(site, routes)| {
        routes.iter().map(move |r| DroppedDeclaration {
            plugin: r.plugin.clone(),
            declaration: format!("route {} {}", r.method, r.path),
            reason: format!("{} (on site {site})", r.reason),
        })
    }));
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

    let discovery = discovery::discover(state.plugin_path()).await;
    let discovered = &discovery.found;
    let statuses = match status::get_all_statuses(state.db()).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "failed to get plugin statuses");
            return render_plugin_error(&state, &session, "Failed to load plugin statuses.").await;
        }
    };
    let status_map: std::collections::HashMap<String, &status::PluginStatus> =
        statuses.iter().map(|s| (s.name.clone(), s)).collect();
    let holding: std::collections::HashSet<String> = sqlx::query_scalar(
        "SELECT plugin FROM plugin_migration UNION SELECT plugin FROM plugin_permission",
    )
    .fetch_all(state.db())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to read the plugins' migrations and permissions");
        Vec::new()
    })
    .into_iter()
    .collect();
    let set_up = |s: &status::PluginStatus| s.tap_install_called || holding.contains(&s.name);

    // Enabled when this server started, and not running on it.
    let failed_of = |name: &str, enabled: bool| {
        state
            .why_not_loaded(name)
            .filter(|_| enabled)
            .map(str::to_string)
    };
    let state_of = |failed: &Option<String>, installed: bool, enabled: bool| {
        use super::admin_list::ListState;
        match failed {
            Some(_) => ListState::FailedToLoad,
            None => ListState::of_plugin(installed, enabled),
        }
        .view()
    };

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
        let failed = failed_of(name, status_str == "Enabled");

        rows.push(PluginRow {
            name: name.clone(),
            description: info.description.clone(),
            version: info.version.clone(),
            dependencies: if info.dependencies.is_empty() {
                "None".to_string()
            } else {
                info.dependencies.join(", ")
            },
            state: state_of(&failed, is_installed, status_str == "Enabled"),
            failed,
            status: status_str,
            is_installed,
            set_up: status_map.get(name).is_some_and(|s| set_up(s)),
            default_enabled: info.default_enabled,
            raw_sql: info.holds_raw_sql(),
            db_tables: info
                .capabilities
                .as_ref()
                .map(|caps| caps.db_tables.clone())
                .unwrap_or_default(),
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
            let failed = failed_of(&ps.name, status_str == "Enabled");
            rows.push(PluginRow {
                name: ps.name.clone(),
                description: if discovery.refusal(&ps.name).is_some() {
                    "Not loaded: the reason is at the top of this page".to_string()
                } else {
                    "Not found on disk".to_string()
                },
                version: ps.version.clone(),
                dependencies: "?".to_string(),
                state: state_of(&failed, true, status_str == "Enabled"),
                failed,
                status: status_str.to_string(),
                is_installed: true,
                set_up: set_up(ps),
                default_enabled: true,
                raw_sql: false,
                db_tables: Vec::new(),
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
    context.insert("silent_guards", &state.plugin_runtime().silent_guards());
    context.insert(
        "missing_guards",
        &state
            .plugin_runtime()
            .missing_guards()
            .iter()
            .map(|guard| RefusedPlugin {
                plugin: guard.plugin.clone(),
                reason: guard.reason.clone(),
            })
            .collect::<Vec<_>>(),
    );
    context.insert("refused", &refused_plugins(&state, &discovery));
    context.insert("dropped", &dropped);
    context.insert("undeclared", &undeclared_fields(&state).await);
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

    let action_word = match action.as_str() {
        "enable" => "enabled",
        "disable" => "disabled",
        "uninstall" => "uninstalled",
        _ => return render_plugin_error(&state, &session, "Invalid action.").await,
    };

    // One path per action (`plugin::lifecycle`): it stores the change and
    // calls the plugin's tap_enable, tap_disable or tap_uninstall.
    let done = match action.as_str() {
        "enable" => lifecycle::enable(&state, &plugin_name).await,
        "disable" => lifecycle::disable(&state, &plugin_name).await,
        _ => lifecycle::uninstall(&state, &plugin_name).await,
    };
    match done {
        Ok(outcome) => {
            if outcome.changed {
                // A plugin loaded at boot gains or loses its tools at once; a
                // plugin that was not loaded needs the restart the notice names.
                state
                    .plugin_tools()
                    .set_plugin_live(&plugin_name, action == "enable");
                admin_form::submitted(&state, &user, &form_state, &posted).await;
                tracing::info!(
                    log_type = "plugin",
                    plugin = %plugin_name,
                    "plugin {action_word}"
                );
            }
            // Status messages are escaped when they are shown, so this is
            // not escaped here.
            let msg = format!("Plugin '{plugin_name}' {action_word}. {RESTART_NOTICE}");
            flash::set(&session, flash::Level::Status, msg).await;
            for warning in outcome.warnings {
                let tap = match action.as_str() {
                    "enable" => "tap_enable",
                    "uninstall" => "tap_uninstall",
                    _ => "tap_disable",
                };
                flash::set(
                    &session,
                    flash::Level::Warning,
                    crate::i18n::UiMessage::new("{plugin}'s {tap} failed: {reason}")
                        .arg("plugin", plugin_name.clone())
                        .arg("tap", tap)
                        .arg("reason", warning),
                )
                .await;
            }
        }
        Err(LifecycleError::EnableFailed { reason, .. }) => {
            flash::set(
                &session,
                flash::Level::Error,
                crate::i18n::UiMessage::new(
                    "{plugin} was not enabled: its tap_enable failed: {reason}",
                )
                .arg("plugin", plugin_name.clone())
                .arg("reason", reason),
            )
            .await;
        }
        Err(LifecycleError::Refused(reason)) => {
            flash::set(
                &session,
                flash::Level::Error,
                crate::i18n::UiMessage::new("{reason}").arg("reason", reason),
            )
            .await;
        }
        Err(LifecycleError::NotInstalled(_) | LifecycleError::NotFound(_)) => {
            flash::set(
                &session,
                flash::Level::Error,
                crate::i18n::UiMessage::new("Plugin not found."),
            )
            .await;
        }
        Err(LifecycleError::Other(e)) => {
            tracing::error!(error = %e, plugin = %plugin_name, "failed to {action} plugin");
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
            get(plugin_settings_form).post(plugin_settings_submit.erased()),
        )
        // Uninstall posts with `?confirm`: it asks first (`admin_confirm`).
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
        // Not found where the page does not exist (BG102, `admin_nav::At`).
        .layer(axum::middleware::from_fn(super::admin_nav::only_where_it_exists))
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
        .filter(|p| p.info.config.declares_settings())
}

/// A stored value as its setting's kind reads it. `host::variables_set`
/// stores every value as a JSON string, so a `"true"` or `"5"` a plugin wrote
/// is read as the boolean or number it says; a value this screen wrote is
/// already one.
fn coerce_stored(kind: &FieldKind, value: &Value) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };
    let parsed = match kind {
        FieldKind::Boolean => text.trim().parse::<bool>().ok().map(Value::from),
        FieldKind::Integer { .. } | FieldKind::Duration { .. } => {
            text.trim().parse::<i64>().ok().map(Value::from)
        }
        FieldKind::Number { .. } => text
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number),
        _ => None,
    };
    parsed.unwrap_or_else(|| value.clone())
}

/// What is stored for the declared settings only, by setting name, in one
/// query for those names and no others.
///
/// A failed read is returned as an error rather than an empty map: an empty
/// map reads as "nothing stored", which would show a secret as unset and let
/// a Clear submission report success without deleting anything.
async fn load_stored(
    pool: &sqlx::PgPool,
    plugin: &str,
    schema: &SettingsSchema,
) -> anyhow::Result<Map<String, Value>> {
    let keys: Vec<String> = schema
        .settings()
        .iter()
        .map(|s| setting_key(plugin, &s.name))
        .collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let stored = SiteConfig::get_many(pool, &key_refs).await?;
    Ok(schema
        .settings()
        .iter()
        .filter_map(|s| {
            stored
                .get(&setting_key(plugin, &s.name))
                .map(|v| (s.name.clone(), coerce_stored(&s.kind, v)))
        })
        .collect())
}

/// The stored values read leniently: what the form shows and what a save is
/// compared with.
fn read_current(
    plugin: &str,
    schema: &SettingsSchema,
    stored: &Map<String, Value>,
) -> Map<String, Value> {
    schema.read(
        &Value::Object(stored.clone()),
        &ValidationContext::default(),
        &format!("plugin {plugin}"),
    )
}

/// The settings form: the declared settings drawn by the shared schema, the
/// plugin's summary sentence, and the submit button.
fn settings_form(
    plugin: &str,
    info: &PluginInfo,
    values: &Map<String, Value>,
) -> crate::form::Form {
    let mut form = build_form(
        &info.config.settings,
        values,
        &ValidationContext::default(),
        &settings_form_id(plugin),
        &format!("/admin/plugins/{plugin}/settings"),
    );
    if let Some(summary) = &info.config.settings_summary {
        form = form.element(
            "settings_summary",
            FormElement::markup(format!(
                r#"<p class="form-item__description">{}</p>"#,
                crate::routes::helpers::html_escape(summary)
            ))
            .weight(999),
        );
    }
    form.element("op", FormElement::submit("Save settings").weight(1000))
}

/// Render the settings screen: the form showing `values`, with `errors`
/// beside it.
async fn render_settings(
    state: &AppState,
    session: &Session,
    user: &User,
    plugin: &str,
    info: &PluginInfo,
    values: &Map<String, Value>,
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
    let stored = match load_stored(state.db(), &name, &info.config.settings).await {
        Ok(stored) => stored,
        Err(e) => {
            tracing::error!(error = %e, plugin = %name, "failed to read plugin settings");
            return as_server_error(
                render_plugin_error(&state, &session, "Failed to load settings.").await,
            );
        }
    };
    let current = read_current(&name, &info.config.settings, &stored);
    render_settings(&state, &session, &user, &name, info, &current, &[]).await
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

/// Save `new`, the validated values: a value is written when it differs from
/// what is stored, a setting left without a value has its row removed.
///
/// Every write runs on one transaction, committed only once every declared
/// setting has been written: a submission that changes several settings at
/// once must not leave readers seeing some of them applied and others not,
/// nor let the audit log name a change that a later write in the same
/// submission then failed to make.
///
/// A value no row holds is written even when it equals what the form showed
/// (a boolean left at its default): `host::variables_get` answers a missing
/// row with the plugin's own fallback and never reads the manifest's
/// default, so the value the administrator saw has to be stored for the
/// plugin to read it.
async fn save_settings(
    pool: &sqlx::PgPool,
    plugin: &str,
    schema: &SettingsSchema,
    new: &Map<String, Value>,
    stored: &Map<String, Value>,
    current: &Map<String, Value>,
) -> anyhow::Result<SaveOutcome> {
    use crate::models::tenant::DEFAULT_TENANT_ID;
    let mut changed = Vec::new();
    let mut written = Vec::new();
    let mut tx = pool.begin().await?;
    for setting in schema.settings() {
        let name = &setting.name;
        let full_key = setting_key(plugin, name);
        match new.get(name) {
            Some(value) => {
                if stored.get(name) != Some(value) {
                    SiteConfig::set_in(&mut *tx, &full_key, value.clone(), DEFAULT_TENANT_ID)
                        .await?;
                    written.push(full_key);
                }
                if current.get(name) != Some(value) {
                    changed.push(name.clone());
                }
            }
            None => {
                if stored.contains_key(name) {
                    SiteConfig::delete_in(&mut *tx, &full_key).await?;
                    written.push(full_key);
                    changed.push(name.clone());
                }
            }
        }
    }
    tx.commit().await?;
    // Every server drops its in-memory site config, as `SiteConfig::set` does,
    // once the writes above are visible to a fresh read.
    for full_key in &written {
        crate::models::site_config::bump_for_key(full_key);
        crate::models::site_config::purge_for_key_in(
            full_key,
            crate::models::tenant::DEFAULT_TENANT_ID,
        );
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
    let schema = &info.config.settings;
    let stored = match load_stored(state.db(), &name, schema).await {
        Ok(stored) => stored,
        Err(e) => {
            tracing::error!(error = %e, plugin = %name, "failed to read plugin settings");
            return as_server_error(
                render_plugin_error(&state, &session, "Failed to load settings.").await,
            );
        }
    };
    let current = read_current(&name, schema, &stored);
    let (new, errors) =
        match values_from_post(schema, &posted, &current, &ValidationContext::default()) {
            Ok(new) => (new, Vec::new()),
            Err(errors) => (Map::new(), form_errors(&errors)),
        };
    let form_id = settings_form_id(&name);
    let form_state = match admin_form::check(&state, &session, &user, &posted, &form_id, errors)
        .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            let shown = posted_values(schema, &posted, &current);
            return render_settings(&state, &session, &user, &name, info, &shown, &errors).await;
        }
        Err(Err(response)) => return response,
    };

    let outcome = match save_settings(state.db(), &name, schema, &new, &stored, &current).await {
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
    use serde_json::json;

    /// `host::variables_set` stores every value as a JSON string, so the
    /// screen reads `"true"` and `"5"` as the boolean and the number they say,
    /// and leaves text alone.
    #[test]
    fn stored_values_written_as_strings_read_back() {
        let boolean = FieldKind::Boolean;
        assert_eq!(coerce_stored(&boolean, &json!("true")), json!(true));
        assert_eq!(coerce_stored(&boolean, &json!("false")), json!(false));
        assert_eq!(coerce_stored(&boolean, &json!(true)), json!(true));
        assert_eq!(coerce_stored(&boolean, &json!("maybe")), json!("maybe"));
        let integer = FieldKind::Integer {
            min: None,
            max: None,
            step: 1,
        };
        assert_eq!(coerce_stored(&integer, &json!("5")), json!(5));
        assert_eq!(coerce_stored(&integer, &json!(5)), json!(5));
        assert_eq!(coerce_stored(&integer, &json!("five")), json!("five"));
        let text = FieldKind::Text {
            max_length: None,
            min_length: None,
            multiline: false,
        };
        assert_eq!(coerce_stored(&text, &json!("5")), json!("5"));
    }
}
