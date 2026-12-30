//! Admin routes for AI provider management.
//!
//! Every form here goes through `FormService` (B83c): the add and edit form,
//! the default providers form, the delete confirmation, and the one form the
//! list's Test buttons belong to.

use super::flash;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{FromRequest, Path, Request, State};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::{Form, Router};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::User;
use crate::services::ai_provider::{
    AiDefaults, AiOperationType, AiProviderConfig, KeyChange, KeyRefDisplay, OperationModel,
    ProviderKey, ProviderProtocol, SITE_ENV_REFUSED, check_provider_address, same_origin,
    validate_env_var_name,
};
use crate::state::AppState;

use super::admin_form;
use super::admin_nav::AdminText;
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
    require_permission_json, user_context_for,
};

/// The list, where every form here returns.
const BASE: &str = "/admin/system/ai-providers";

/// The add and edit form.
const PROVIDER_FORM_ID: &str = "ai_provider_form";

/// The default provider for each operation, on the list.
const DEFAULTS_FORM_ID: &str = "ai_provider_defaults_form";

/// The form every row's Test button belongs to (`form=`), each posting to its
/// own provider's test address (`formaction`).
const TEST_FORM_ID: &str = "ai_provider_test_form";

/// The delete confirmation.
const DELETE_FORM_ID: &str = "ai_provider_delete_form";

// =============================================================================
// Helpers
// =============================================================================

/// Parse the operation+model pairs from the flat form fields.
///
/// The form sends pairs like `op_0=chat`, `model_0=gpt-4o`, `op_1=embedding`, etc.
fn parse_operation_models(posted: &PostedForm) -> Vec<OperationModel> {
    let mut models = Vec::new();
    for i in 0..20 {
        let Some(op_str) = posted.get(&format!("op_{i}")) else {
            continue;
        };
        let Some(model_str) = posted.get(&format!("model_{i}")) else {
            continue;
        };
        if op_str.is_empty() || model_str.trim().is_empty() {
            continue;
        }
        if let Ok(op) =
            serde_json::from_value::<AiOperationType>(serde_json::Value::String(op_str.into()))
        {
            models.push(OperationModel {
                operation: op,
                model: model_str.trim().to_string(),
            });
        }
    }
    models
}

/// Parse a protocol string from the form select.
fn parse_protocol(s: &str) -> Option<ProviderProtocol> {
    match s {
        "open_ai_compatible" => Some(ProviderProtocol::OpenAiCompatible),
        "anthropic" => Some(ProviderProtocol::Anthropic),
        _ => None,
    }
}

/// The key an operation type is posted and stored under (`chat`).
fn operation_key(op: &AiOperationType) -> String {
    serde_json::to_value(op)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// Every operation type as its key and English label, for the model rows and
/// the script that adds one.
fn operations() -> Vec<serde_json::Value> {
    AiOperationType::ALL
        .iter()
        .map(|op| serde_json::json!({ "key": operation_key(op), "label": op.to_string() }))
        .collect()
}

/// Build template-friendly provider data with masked key info.
///
/// Values are not pre-escaped here because Tera autoescapes all `{{ }}`
/// interpolations. Pre-escaping would cause double encoding.
///
/// `key_ref_state`, `api_key_env` and `key_last_four` carry
/// [`KeyRefDisplay`] apart so the template can translate the sentence with
/// `t()` (B253): the env var name and the characters are data, never
/// translated, only the words around them.
fn provider_view(config: &AiProviderConfig, key: &KeyRefDisplay) -> serde_json::Value {
    let (key_ref_state, api_key_env, last_four) = match key {
        KeyRefDisplay::Stored(last_four) => ("stored", "", last_four.as_str()),
        KeyRefDisplay::StoredUnusable => ("stored_unusable", "", ""),
        KeyRefDisplay::NotConfigured => ("not_configured", "", ""),
        KeyRefDisplay::Set(env) => ("set", env.as_str(), ""),
        KeyRefDisplay::NotSet(env) => ("not_set", env.as_str(), ""),
    };
    serde_json::json!({
        "id": config.id,
        "label": config.label,
        "protocol": config.protocol.to_string(),
        "base_url": config.base_url,
        "key_ref_state": key_ref_state,
        "api_key_env": api_key_env,
        "key_last_four": last_four,
        "models": config.models.iter().map(|m| serde_json::json!({
            "operation": m.operation.to_string(),
            "model": m.model,
        })).collect::<Vec<_>>(),
        "rate_limit_rpm": config.rate_limit_rpm,
        "enabled": config.enabled,
        // Its state, as every listing shows one (`ListState`).
        "state": super::admin_list::ListState::of_enabled(config.enabled).view(),
    })
}

/// Whether this is a hosted site with no enabled AI provider of its own, so
/// with no AI.
pub(super) async fn lacks_provider(state: &AppState) -> bool {
    state
        .ai_providers()
        .switch_policy()
        .await
        .is_some_and(|policy| !policy.has_provider)
}

/// On a hosted site with no provider, the page shown at `path` in place of an
/// AI settings page: one line saying so and a link to add one. `None` anywhere
/// else, where the page itself is shown.
pub(super) async fn no_provider_page(
    state: &AppState,
    user: &User,
    title: &str,
    path: &str,
) -> Option<Response> {
    if !lacks_provider(state).await {
        return None;
    }
    let viewer = user_context_for(state, user).await;
    let mut context = tera::Context::new();
    context.insert("title", title);
    context.insert("path", path);
    context.insert("can_add_provider", &viewer.can("configure ai"));
    Some(render_admin_template(state, &viewer, "admin/ai-no-provider.html", context).await)
}

/// A Cancel link back to the list, in the page's language, for beside a
/// submit button.
fn cancel_link(text: &AdminText) -> String {
    format!(
        r#"<a href="{BASE}" class="button button--secondary">{}</a>"#,
        text.html("Cancel", &[])
    )
}

// =============================================================================
// Forms
// =============================================================================

/// What the provider form shows: a stored provider, or what was posted. A
/// typed API key is in neither: the form never shows one back.
#[derive(Debug, Default)]
struct ProviderValues {
    label: String,
    protocol: String,
    base_url: String,
    api_key_env: String,
    rate_limit_rpm: String,
    enabled: bool,
    models: Vec<OperationModel>,
}

impl ProviderValues {
    /// The values of a stored provider.
    fn of(config: &AiProviderConfig) -> Self {
        Self {
            label: config.label.clone(),
            protocol: match config.protocol {
                ProviderProtocol::OpenAiCompatible => "open_ai_compatible",
                ProviderProtocol::Anthropic => "anthropic",
            }
            .to_string(),
            base_url: config.base_url.clone(),
            api_key_env: config.api_key_env.clone(),
            rate_limit_rpm: config.rate_limit_rpm.to_string(),
            enabled: config.enabled,
            models: config.models.clone(),
        }
    }

    /// The values a submission posted.
    fn posted(posted: &PostedForm) -> Self {
        let text = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            label: text("label"),
            protocol: text("protocol"),
            base_url: text("base_url"),
            api_key_env: text("api_key_env"),
            rate_limit_rpm: text("rate_limit_rpm"),
            enabled: posted.contains("enabled"),
            models: parse_operation_models(posted),
        }
    }
}

/// The operation model rows (`admin/ai-provider-models.html`) in the page's
/// language: the part of the provider form `static/js/ai-admin.js` adds rows
/// to. `None` (logged) when the template fails to render.
fn model_rows_html(
    state: &AppState,
    text: &AdminText,
    models: &[OperationModel],
) -> Option<String> {
    let rows: Vec<serde_json::Value> = models
        .iter()
        .map(|m| serde_json::json!({ "operation": operation_key(&m.operation), "model": m.model }))
        .collect();
    let mut context = tera::Context::new();
    context.insert("operations", &operations());
    context.insert("models", &rows);
    text.scope(|| {
        state
            .theme()
            .tera()
            .render("admin/ai-provider-models.html", &context)
    })
    .map_err(|e| tracing::error!(error = %e, "failed to render the AI provider model rows"))
    .ok()
}

/// The write only API key field: what is stored, in words, above an empty
/// input.
fn key_field(text: &AdminText, key: &KeyRefDisplay) -> FormElement {
    let field = FormElement::password()
        .title("API key")
        .attribute("autocomplete", "new-password")
        .attribute("spellcheck", "false")
        .weight(3);
    let status = |words: String| format!(r#"<p class="ai-key-status">{words}</p>"#);
    match key {
        KeyRefDisplay::Stored(last_four) => field
            .prefix(status(if last_four.is_empty() {
                text.html("An API key is set.", &[])
            } else {
                text.html(
                    "An API key is set, ending in {last_four}.",
                    &[("last_four", last_four)],
                )
            }))
            .description(
                "Leave this blank to keep the key, or enter another to replace it. If you \
                 change the base URL to another server, enter the key again.",
            ),
        KeyRefDisplay::StoredUnusable => field
            .prefix(status(text.html(
                "The stored API key can no longer be read, so nothing is sent to this provider.",
                &[],
            )))
            .description("Enter the key again."),
        KeyRefDisplay::NotConfigured | KeyRefDisplay::Set(_) | KeyRefDisplay::NotSet(_) => field
            .description(
                "Kept encrypted, and never shown again after you save. Leave it blank for a \
                 provider that needs no key.",
            ),
    }
}

/// The add and edit form. `key` is what is stored now, and `can_store`
/// whether this server can store a key at all.
fn provider_form(
    action: &str,
    text: &AdminText,
    values: &ProviderValues,
    key: &KeyRefDisplay,
    can_store: bool,
    model_rows: String,
) -> crate::form::Form {
    let mut form = crate::form::Form::new(PROVIDER_FORM_ID);
    form = if can_store {
        form.element("api_key", key_field(text, key))
    } else {
        let hosted = crate::tenant_scope::job_tenant().is_some();
        form.element(
            "api_key_unavailable",
            FormElement::markup(format!(
                r#"<p class="form-item__label">{}</p><p class="ai-key-status">{}</p>"#,
                text.html("API key", &[]),
                if hosted {
                    text.html(
                        "This server cannot store a key yet, so a provider that needs one \
                         cannot be used here. The network's operator has to set it up first.",
                        &[],
                    )
                } else {
                    text.html(
                        "This server cannot store a key yet. Its operator has to set \
                         ENCRYPTION_KEY in the server's environment and restart it. Until then, \
                         name an environment variable that holds the key.",
                        &[],
                    )
                }
            ))
            .weight(3),
        )
    };
    if matches!(
        key,
        KeyRefDisplay::Stored(_) | KeyRefDisplay::StoredUnusable
    ) {
        form = form.element(
            "remove_api_key",
            FormElement::checkbox()
                .title("Remove the stored key")
                .weight(4),
        );
    }
    // A hosted site's key is stored here and nowhere else: the server's
    // environment is the network's, so the field for it is not offered.
    if crate::tenant_scope::job_tenant().is_none() {
        form = form.element(
            "api_key_env",
            FormElement::textfield()
                .title("API Key Environment Variable")
                .description(
                    "Instead of a stored key: the name of an environment variable of the \
                     server that holds it, for example OPENAI_API_KEY. A provider uses one or \
                     the other, so naming a variable removes a stored key.",
                )
                .default_value(values.api_key_env.clone())
                .attribute("autocomplete", "off")
                .attribute("spellcheck", "false")
                .attribute("autocapitalize", "characters")
                .weight(5),
        );
    }
    form.action(action)
        .element(
            "label",
            FormElement::textfield()
                .title("Label")
                .description(
                    r#"A human-readable name for this provider (e.g. "OpenAI Production")."#,
                )
                .default_value(values.label.clone())
                .required()
                .weight(0),
        )
        .element(
            "protocol",
            FormElement::select(vec![
                (
                    "open_ai_compatible".to_string(),
                    "OpenAI Compatible".to_string(),
                ),
                ("anthropic".to_string(), "Anthropic".to_string()),
            ])
            .title("Protocol")
            .description("OpenAI Compatible covers OpenAI, Azure, Ollama, and vLLM endpoints.")
            .default_value(values.protocol.clone())
            .required()
            .weight(1),
        )
        .element(
            "base_url",
            FormElement::input("url")
                .title("Base URL")
                .description(
                    "The API base URL without trailing slash, for example \
                     https://api.openai.com/v1.",
                )
                .default_value(values.base_url.clone())
                .required()
                .attribute("autocomplete", "off")
                .attribute("spellcheck", "false")
                .weight(2),
        )
        .element(
            "rate_limit_rpm",
            FormElement::input("number")
                .title("Rate Limit (requests per minute)")
                .description("0 = no rate limiting.")
                .default_value(if values.rate_limit_rpm.is_empty() {
                    "0".to_string()
                } else {
                    values.rate_limit_rpm.clone()
                })
                .attribute("min", "0")
                .weight(6),
        )
        .element(
            "enabled",
            FormElement::checkbox()
                .title("Enabled")
                .default_value(values.enabled)
                .weight(7),
        )
        .element("models", FormElement::markup(model_rows).weight(8))
        .element(
            "op",
            FormElement::submit("Save provider")
                .suffix(cancel_link(text))
                .weight(10),
        )
}

/// The default provider for each operation: one select per operation type,
/// offering the enabled providers.
fn defaults_form(
    text: &AdminText,
    providers: &[AiProviderConfig],
    defaults: &AiDefaults,
) -> crate::form::Form {
    let options: Vec<(String, String)> = providers
        .iter()
        .filter(|p| p.enabled)
        .map(|p| (p.id.clone(), p.label.clone()))
        .collect();
    let mut fieldset = FormElement::fieldset()
        .title("Default provider for each operation")
        .weight(0);
    for (weight, op) in (0..).zip(AiOperationType::ALL.iter()) {
        fieldset = fieldset.child(
            format!("default_{}", operation_key(op)),
            FormElement::select(options.clone())
                .title(op.to_string())
                .placeholder("— None —")
                .default_value(defaults.defaults.get(op).cloned().unwrap_or_default())
                .weight(weight),
        );
    }
    crate::form::Form::new(DEFAULTS_FORM_ID)
        .action(format!("{BASE}/defaults"))
        .element("defaults", fieldset)
        .element(
            "op",
            FormElement::submit("Save defaults")
                .suffix(cancel_link(text))
                .weight(10),
        )
}

/// The delete confirmation for the provider `id`.
fn delete_form_for(id: &str) -> crate::form::Form {
    crate::form::Form::new(DELETE_FORM_ID)
        .action(format!("{BASE}/{id}/delete"))
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .weight(10),
        )
}

/// Take the typed API key out of a submission. Plugins are handed what a form
/// posted (`tap_form_validate`, `tap_form_submit`), and the key is not theirs
/// to see, so it leaves the submission before anything else reads it.
fn take_key(posted: &mut PostedForm) -> Option<String> {
    let mut typed = None;
    posted.0.retain_mut(|(name, value)| {
        let is_key = name == "api_key" || name.starts_with("api_key[");
        if is_key && !value.trim().is_empty() {
            typed = Some(std::mem::take(value));
        }
        !is_key
    });
    typed
}

/// What a submission does to the stored key, checked. `stored` is the
/// provider as saved now and what is known of its key.
fn read_key(
    typed: Option<&str>,
    posted: &PostedForm,
    stored: Option<(&AiProviderConfig, &KeyRefDisplay)>,
    can_store: bool,
) -> Result<KeyChange, ValidationError> {
    let removes = posted.contains("remove_api_key");
    let names_variable = !posted
        .get("api_key_env")
        .unwrap_or_default()
        .trim()
        .is_empty();
    if let Some(typed) = typed {
        if !can_store {
            return Err(ValidationError::form(
                "This server cannot store a key until its operator sets ENCRYPTION_KEY.",
            ));
        }
        if removes {
            return Err(ValidationError::field(
                "api_key",
                "Enter a new key or remove the stored one, not both.",
            ));
        }
        if names_variable {
            return Err(ValidationError::field(
                "api_key",
                "A provider uses a stored key or an environment variable, not both. Clear one \
                 of the two.",
            ));
        }
        return ProviderKey::parse(typed)
            .map(KeyChange::Set)
            .map_err(|message| ValidationError::field("api_key", message));
    }
    if removes || names_variable {
        return Ok(KeyChange::Remove);
    }
    let Some((config, KeyRefDisplay::Stored(_) | KeyRefDisplay::StoredUnusable)) = stored else {
        return Ok(KeyChange::Keep);
    };
    if same_origin(
        &config.base_url,
        posted.get("base_url").unwrap_or_default().trim(),
    ) {
        return Ok(KeyChange::Keep);
    }
    // Without the field there is nothing to point at, so the form says it.
    let message = "The base URL now names another server, and the stored key was given for the \
                   earlier one. Enter the key again, or remove it.";
    Err(if can_store {
        ValidationError::field("api_key", message)
    } else {
        ValidationError::form(message)
    })
}

/// What the provider form posted, checked: the provider to save, or the
/// problems with it.
fn read_provider(
    posted: &PostedForm,
) -> Result<(String, ProviderProtocol, String, String, u32, bool), Vec<ValidationError>> {
    let mut errors = Vec::new();
    let label = posted.get("label").unwrap_or_default().trim().to_string();
    if label.is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    let protocol = parse_protocol(posted.get("protocol").unwrap_or_default());
    if protocol.is_none() {
        errors.push(ValidationError::field("protocol", "Protocol is required."));
    }
    let base_url = posted
        .get("base_url")
        .unwrap_or_default()
        .trim()
        .to_string();
    if base_url.is_empty() {
        errors.push(ValidationError::field("base_url", "Base URL is required."));
    } else if let Err(msg) = check_provider_address(&base_url) {
        errors.push(ValidationError::field("base_url", msg));
    }
    let api_key_env = posted
        .get("api_key_env")
        .unwrap_or_default()
        .trim()
        .to_string();
    if !api_key_env.is_empty() && crate::tenant_scope::job_tenant().is_some() {
        // The form has no such field on a hosted site; a crafted post does.
        errors.push(ValidationError::form(SITE_ENV_REFUSED));
    } else if let Err(msg) = validate_env_var_name(&api_key_env) {
        errors.push(ValidationError::field("api_key_env", msg));
    }
    let rate_limit_rpm = posted
        .get("rate_limit_rpm")
        .unwrap_or("0")
        .parse::<u32>()
        .unwrap_or(0);
    match protocol {
        Some(protocol) if errors.is_empty() => Ok((
            label,
            protocol,
            base_url,
            api_key_env,
            rate_limit_rpm,
            posted.contains("enabled"),
        )),
        _ => Err(errors),
    }
}

// =============================================================================
// List, defaults and test
// =============================================================================

/// List all AI providers and show defaults form.
///
/// GET /admin/system/ai-providers
async fn list_providers(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let providers = match state.ai_providers().list_providers().await {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "failed to list AI providers");
            return render_server_error("Failed to load AI providers.");
        }
    };

    let defaults = state
        .ai_providers()
        .get_defaults()
        .await
        .unwrap_or_default();

    let viewer = user_context_for(&state, &user).await;
    let text = AdminText::for_page(&state, &viewer, BASE).await;
    let (test_form, defaults_form) = if providers.is_empty() {
        (String::new(), String::new())
    } else {
        let test = crate::form::Form::new(TEST_FORM_ID).action(BASE);
        let test = match admin_form::render(&state, &session, &user, test, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
        let form = defaults_form(&text, &providers, &defaults);
        let defaults = match admin_form::render(&state, &session, &user, form, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
        (test, defaults)
    };

    let keys = match state.ai_providers().key_refs(&providers).await {
        Ok(keys) => keys,
        Err(e) => {
            tracing::error!(error = %e, "failed to read the AI provider keys");
            return render_server_error("Failed to load AI providers.");
        }
    };
    let provider_views: Vec<serde_json::Value> = providers
        .iter()
        .map(|p| provider_view(p, keys.get(&p.id).unwrap_or(&KeyRefDisplay::NotConfigured)))
        .collect();

    let mut context = tera::Context::new();
    context.insert("providers", &provider_views);
    context.insert("test_form", &test_form);
    context.insert("test_form_id", TEST_FORM_ID);
    context.insert("defaults_form", &defaults_form);
    context.insert("path", BASE);

    render_admin_template(&state, &viewer, "admin/ai-providers.html", context).await
}

/// Test a provider connection.
///
/// POST /admin/system/ai-providers/{id}/test
///
/// Returns JSON in all cases (success, auth failure, CSRF failure, a body
/// the form extractor itself rejects): `Form` is taken out by hand so a
/// rejection (the client sent `multipart/form-data`, say) answers in the
/// same JSON shape as every other failure here, rather than axum's plain
/// text rejection body.
async fn test_provider(
    State(state): State<AppState>,
    session: Session,
    Path(provider_id): Path<String>,
    request: Request,
) -> Response {
    let user = match require_permission_json(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    let pairs = match Form::<Vec<(String, String)>>::from_request(request, &state).await {
        Ok(Form(pairs)) => pairs,
        Err(rejection) => {
            // Keep the rejection's status (415, 413, 422); only its body changes.
            let mut response = Json(serde_json::json!({
                "success": false,
                "code": "invalid_request",
                "message": "Invalid request.",
                "latency_ms": 0
            }))
            .into_response();
            *response.status_mut() = rejection.status();
            return response;
        }
    };
    let posted = PostedForm(pairs);
    let Ok(form_state) =
        admin_form::check(&state, &session, &user, &posted, TEST_FORM_ID, Vec::new()).await
    else {
        let reply = test_reply(&session, false, "CSRF validation failed.", 0).await;
        return (axum::http::StatusCode::FORBIDDEN, reply).into_response();
    };

    let config = match state.ai_providers().get_provider(&provider_id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            let reply = test_reply(&session, false, "Provider not found.", 0).await;
            return (axum::http::StatusCode::NOT_FOUND, reply).into_response();
        }
        Err(e) => {
            let message = format!("Failed to load provider: {e}");
            return test_reply(&session, false, &message, 0).await;
        }
    };

    let result = state.ai_providers().test_connection(&config).await;
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    test_reply(&session, result.success, &result.message, result.latency_ms).await
}

/// The Test route's JSON answer, with `csrf_token`: a fresh token for the
/// list's one test form. Checking a form's token spends it, and the script
/// posts that same form again for the next provider, so every answer hands
/// the next click a token that verifies.
async fn test_reply(session: &Session, success: bool, message: &str, latency_ms: u64) -> Response {
    Json(serde_json::json!({
        "success": success,
        "message": message,
        "latency_ms": latency_ms,
        "csrf_token": crate::form::generate_csrf_token(session).await,
    }))
    .into_response()
}

/// Save default provider assignments.
///
/// POST /admin/system/ai-providers/defaults
async fn save_defaults(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        DEFAULTS_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    // Only a provider listed here can be chosen.
    let known: std::collections::HashSet<String> = match state.ai_providers().list_providers().await
    {
        Ok(providers) => providers.into_iter().map(|p| p.id).collect(),
        Err(e) => {
            tracing::error!(error = %e, "failed to list AI providers");
            return render_server_error("Failed to load AI providers.");
        }
    };
    let mut defaults = AiDefaults::default();
    for op in AiOperationType::ALL {
        if let Some(provider_id) = posted.get(&format!("default_{}", operation_key(op)))
            && known.contains(provider_id)
        {
            defaults.defaults.insert(*op, provider_id.to_string());
        }
    }

    match state.ai_providers().save_defaults(defaults).await {
        Ok(()) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(
                &session,
                flash::Level::Status,
                "Default providers have been updated.",
            )
            .await;
            tracing::info!("AI provider defaults updated");
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to save AI defaults");
            render_server_error("Failed to save defaults.")
        }
    }
}

// =============================================================================
// Add and edit
// =============================================================================

/// What is known of `config`'s key, or the page to show when it cannot be
/// read.
async fn key_ref(state: &AppState, config: &AiProviderConfig) -> Result<KeyRefDisplay, Response> {
    match state
        .ai_providers()
        .key_refs(std::slice::from_ref(config))
        .await
    {
        Ok(mut keys) => Ok(keys
            .remove(&config.id)
            .unwrap_or(KeyRefDisplay::NotConfigured)),
        Err(e) => {
            tracing::error!(error = %e, "failed to read an AI provider's key");
            Err(render_server_error("Failed to load AI provider."))
        }
    }
}

/// Render the provider form at `action`, with `values` and `errors`. `key` is
/// what is known of the key of the provider being edited, `None` for a new
/// one.
async fn render_provider_form(
    state: &AppState,
    session: &Session,
    user: &User,
    action: &str,
    key: Option<&KeyRefDisplay>,
    values: &ProviderValues,
    errors: &[ValidationError],
) -> Response {
    let viewer = user_context_for(state, user).await;
    let text = AdminText::for_page(state, &viewer, action).await;
    let Some(model_rows) = model_rows_html(state, &text, &values.models) else {
        return render_server_error("The form could not be displayed.");
    };
    let form = provider_form(
        action,
        &text,
        values,
        key.unwrap_or(&KeyRefDisplay::NotConfigured),
        state.ai_providers().can_store_keys(),
        model_rows,
    );
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("form", &form_html);
    context.insert("editing", &key.is_some());
    context.insert("operations", &operations());
    context.insert("path", action);

    render_admin_template(state, &viewer, "admin/ai-provider-form.html", context).await
}

/// Show add provider form.
///
/// GET /admin/system/ai-providers/add
async fn add_provider_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_provider_form(
        &state,
        &session,
        &user,
        &format!("{BASE}/add"),
        None,
        &ProviderValues::default(),
        &[],
    )
    .await
}

/// Handle add provider form submission.
///
/// POST /admin/system/ai-providers/add
async fn add_provider_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    save_provider(state, session, PostedForm(pairs), None).await
}

/// Show edit provider form.
///
/// GET /admin/system/ai-providers/{id}/edit
async fn edit_provider_form(
    State(state): State<AppState>,
    session: Session,
    Path(provider_id): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let config = match state.ai_providers().get_provider(&provider_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to load AI provider");
            return render_server_error("Failed to load AI provider.");
        }
    };
    let key = match key_ref(&state, &config).await {
        Ok(key) => key,
        Err(response) => return response,
    };

    render_provider_form(
        &state,
        &session,
        &user,
        &format!("{BASE}/{provider_id}/edit"),
        Some(&key),
        &ProviderValues::of(&config),
        &[],
    )
    .await
}

/// Handle edit provider form submission.
///
/// POST /admin/system/ai-providers/{id}/edit
async fn edit_provider_submit(
    State(state): State<AppState>,
    session: Session,
    Path(provider_id): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    save_provider(state, session, PostedForm(pairs), Some(provider_id)).await
}

/// Make a hosted site's new provider the default for each operation it serves
/// that has none, so that a site whose owner has added a key has AI. On a
/// single site and the network's host the defaults form alone decides.
async fn serve_a_sites_undecided_operations(
    state: &AppState,
    id: &str,
    serves: &[AiOperationType],
) {
    if crate::tenant_scope::job_tenant().is_none() {
        return;
    }
    let ai = state.ai_providers();
    let result = async {
        let decided = ai.get_defaults().await?.defaults;
        for op in serves.iter().filter(|op| !decided.contains_key(op)) {
            ai.set_default(*op, id).await?;
        }
        anyhow::Ok(())
    }
    .await;
    // The provider is saved; its owner can still choose it by hand.
    if let Err(e) = result {
        tracing::warn!(error = %e, "failed to make a new AI provider the site's default");
    }
}

/// Check and save a submission of the provider form: a new provider when
/// `editing` is `None`, else the provider of that id.
async fn save_provider(
    state: AppState,
    session: Session,
    mut posted: PostedForm,
    editing: Option<String>,
) -> Response {
    let typed_key = take_key(&mut posted);
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let action = match &editing {
        Some(id) => format!("{BASE}/{id}/edit"),
        None => format!("{BASE}/add"),
    };

    let mut stored = None;
    if let Some(id) = &editing {
        let config = match state.ai_providers().get_provider(id).await {
            Ok(Some(config)) => config,
            Ok(None) => return render_not_found(),
            Err(e) => {
                tracing::error!(error = %e, "failed to load AI provider");
                return render_server_error("Failed to load AI provider.");
            }
        };
        let key = match key_ref(&state, &config).await {
            Ok(key) => key,
            Err(response) => return response,
        };
        stored = Some((config, key));
    }

    let parsed = read_provider(&posted);
    let mut errors = parsed.as_ref().err().cloned().unwrap_or_default();
    let key_change = read_key(
        typed_key.as_deref(),
        &posted,
        stored.as_ref().map(|(config, key)| (config, key)),
        state.ai_providers().can_store_keys(),
    );
    if let Err(error) = &key_change {
        errors.push(error.clone());
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, PROVIDER_FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                return render_provider_form(
                    &state,
                    &session,
                    &user,
                    &action,
                    stored.as_ref().map(|(_, key)| key),
                    &ProviderValues::posted(&posted),
                    &errors,
                )
                .await;
            }
            Err(Err(response)) => return response,
        };
    let (Ok((label, protocol, base_url, api_key_env, rate_limit_rpm, enabled)), Ok(key_change)) =
        (parsed, key_change)
    else {
        return render_not_found();
    };

    let id = editing
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let models = parse_operation_models(&posted);
    let serves: Vec<AiOperationType> = models.iter().map(|m| m.operation).collect();
    let config = AiProviderConfig {
        id: id.clone(),
        label: label.clone(),
        protocol,
        base_url,
        api_key_env,
        models,
        rate_limit_rpm,
        enabled,
    };

    match state
        .ai_providers()
        .save_provider_with_key(config, key_change)
        .await
    {
        Ok(()) => {
            if editing.is_none() {
                serve_a_sites_undecided_operations(&state, &id, &serves).await;
            }
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let msg = match &editing {
                Some(id) => {
                    tracing::info!(id = %id, "AI provider updated");
                    format!("Provider \"{label}\" has been updated.")
                }
                None => {
                    tracing::info!(label = %label, "AI provider created");
                    format!("Provider \"{label}\" has been created.")
                }
            };
            flash::set(&session, flash::Level::Status, msg).await;
            Redirect::to(BASE).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to save AI provider");
            render_server_error(if editing.is_some() {
                "Failed to update AI provider."
            } else {
                "Failed to create AI provider."
            })
        }
    }
}

// =============================================================================
// Delete
// =============================================================================

/// Confirm deleting a provider.
///
/// GET /admin/system/ai-providers/{id}/delete
async fn delete_provider_form(
    State(state): State<AppState>,
    session: Session,
    Path(provider_id): Path<String>,
) -> Response {
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let config = match state.ai_providers().get_provider(&provider_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to load AI provider");
            return render_server_error("Failed to load AI provider.");
        }
    };
    let path = format!("{BASE}/{provider_id}/delete");
    let viewer = user_context_for(&state, &user).await;
    let form = delete_form_for(&provider_id);
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert(
        "provider",
        &provider_view(&config, &KeyRefDisplay::NotConfigured),
    );
    context.insert("form", &form_html);
    context.insert("path", &path);
    render_admin_template(&state, &viewer, "admin/ai-provider-delete.html", context).await
}

/// Delete a provider.
///
/// POST /admin/system/ai-providers/{id}/delete
async fn delete_provider(
    State(state): State<AppState>,
    session: Session,
    Path(provider_id): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "configure ai").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, DELETE_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return super::admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };

    match state.ai_providers().delete_provider(&provider_id).await {
        Ok(true) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            flash::set(&session, flash::Level::Status, "Provider has been deleted.").await;
            tracing::info!(id = %provider_id, "AI provider deleted");
            Redirect::to(BASE).into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete AI provider");
            render_server_error("Failed to delete AI provider.")
        }
    }
}

// =============================================================================
// Router
// =============================================================================

/// Build the AI provider admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(list_providers))
        .route(
            "/admin/system/ai-providers/add",
            get(add_provider_form).post(add_provider_submit.erased()),
        )
        .route(
            "/admin/system/ai-providers/{id}/edit",
            get(edit_provider_form).post(edit_provider_submit.erased()),
        )
        .route(
            "/admin/system/ai-providers/{id}/delete",
            get(delete_provider_form).post(delete_provider.erased()),
        )
        .route("/admin/system/ai-providers/{id}/test", post(test_provider))
        .route("/admin/system/ai-providers/defaults", post(save_defaults))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn posted(pairs: &[(&str, &str)]) -> PostedForm {
        PostedForm(
            pairs
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        )
    }

    fn stored_at(base_url: &str) -> AiProviderConfig {
        AiProviderConfig {
            id: "p".into(),
            label: "P".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: base_url.into(),
            api_key_env: String::new(),
            models: Vec::new(),
            rate_limit_rpm: 0,
            enabled: true,
        }
    }

    /// What is left of the submission is what plugins are handed.
    #[test]
    fn the_key_leaves_the_submission_before_plugins_see_it() {
        let mut form = posted(&[
            ("label", "P"),
            ("api_key", "sk-secret-value-1234"),
            ("api_key[]", "sk-secret-other"),
            ("api_key_env", ""),
        ]);
        assert!(take_key(&mut form).is_some());
        assert!(!format!("{:?}", form.0).contains("sk-secret"));
        assert_eq!(form.get("api_key_env"), Some(""));
        assert_eq!(take_key(&mut posted(&[("api_key", "  ")])), None);
    }

    #[test]
    fn a_blank_key_is_kept_only_for_the_same_server() {
        let config = stored_at("https://api.example.com/v1");
        let key = KeyRefDisplay::Stored("1234".into());
        let change = |base_url: &str, more: &[(&str, &str)]| {
            let mut pairs = vec![("base_url", base_url)];
            pairs.extend_from_slice(more);
            read_key(None, &posted(&pairs), Some((&config, &key)), true)
        };
        assert_eq!(
            change("https://api.example.com:443/v2", &[]).unwrap(),
            KeyChange::Keep
        );
        for elsewhere in [
            "https://evil.example.com/v1",
            "http://api.example.com/v1",
            "https://api.example.com:8443/v1",
        ] {
            let error = change(elsewhere, &[]).unwrap_err();
            assert_eq!(error.field.as_deref(), Some("api_key"), "{elsewhere}");
        }
        assert_eq!(
            change("https://evil.example.com/v1", &[("remove_api_key", "1")]).unwrap(),
            KeyChange::Remove
        );
        assert_eq!(
            change(
                "https://evil.example.com/v1",
                &[("api_key_env", "SOME_KEY")]
            )
            .unwrap(),
            KeyChange::Remove
        );
    }

    #[test]
    fn a_typed_key_is_alone_and_needs_a_server_that_can_store_it() {
        let read = |more: &[(&str, &str)], can_store| {
            read_key(Some("sk-secret-value-1234"), &posted(more), None, can_store)
        };
        assert!(matches!(read(&[], true), Ok(KeyChange::Set(_))));
        assert!(read(&[], false).is_err());
        assert!(read(&[("api_key_env", "SOME_KEY")], true).is_err());
        assert!(read(&[("remove_api_key", "1")], true).is_err());
        let error = read_key(Some("sk secret"), &posted(&[]), None, true).unwrap_err();
        assert!(!error.message.contains("sk secret"));
    }
}
