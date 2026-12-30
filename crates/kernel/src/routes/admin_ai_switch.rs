//! The AI switch page, `/admin/system/ai` (B409b): turn all AI, or one AI
//! feature, off and back on from the browser.
//!
//! The switch itself is `services::ai_switch`: the operator's `TROVATO_AI`,
//! fixed for the life of the process, then the site's emergency setting, then
//! one setting per feature. This page changes the site settings through the
//! same audited write the `trovato ai` command uses, so a change made here
//! leaves the same `system_log` entry. What the operator setting turns off
//! cannot be turned on here; the page says so and offers no switch for it,
//! and a crafted request is refused with `409 Conflict`. On a hosted site's
//! own host the page changes that site's own switch, and the network's stands
//! above it in the same way.
//!
//! Turning all AI off takes two steps, a reason and then a confirmation,
//! each a plain form post, so it works without JavaScript. A feature turns
//! off with a reason in one step and any change turns back on in one.

use crate::routes::routing::{get, post};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use super::admin_form;
use super::admin_nav::{AI_SWITCH_PATH as PATH, AdminText, AiNoticeView};
use super::flash;
use super::helpers::{render_admin_template, render_error, require_permission, user_context_for};
use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::User;
use crate::services::ai_switch::{AiFeature, SitePolicy};
use crate::state::AppState;

/// The permission the page and every change on it ask for.
pub const PERMISSION: &str = "configure ai";

const OFF_FORM: &str = "ai_switch_off_form";
const CONFIRM_FORM: &str = "ai_switch_confirm_form";
const ON_FORM: &str = "ai_switch_on_form";
const OFF_PATH: &str = "/admin/system/ai/off";
const CONFIRM_PATH: &str = "/admin/system/ai/off/confirm";
const ON_PATH: &str = "/admin/system/ai/on";

/// The key the reason waits under, in the saved state of the confirmation
/// form it was shown with, between the two steps.
const PENDING_REASON: &str = "ai_switch_reason";
/// The field error for a missing reason.
const REASON_REQUIRED: &str = "Say why AI is being turned off.";
/// The field error for an over long reason.
const REASON_TOO_LONG: &str = "Keep the reason under 500 characters.";
/// The longest reason the page stores: it is shown on every admin page.
const MAX_REASON: usize = 500;
/// What a change made here that needs no reason records as its reason.
const ON_REASON: &str = "Turned on from the AI switch page";
/// How many recent switch changes the page lists.
const RECENT: i64 = 10;

/// The refusal for a change the operator setting decides.
const OPERATOR_REFUSAL: &str = "AI is turned off where this site is deployed (TROVATO_AI), so it cannot be turned on or off here.";

/// Who a change made here is recorded as.
fn actor(user: &User) -> String {
    format!("{} (admin page)", user.name)
}

/// The id of the form that turns `feature` off or on.
fn feature_form_id(feature: AiFeature, off: bool) -> String {
    let turn = if off { "off" } else { "on" };
    format!("ai_switch_feature_{turn}_{}", feature.name())
}

/// The reason posted, checked.
fn read_reason(posted: &PostedForm) -> Result<String, Vec<ValidationError>> {
    let reason = posted.get("reason").unwrap_or_default().trim().to_string();
    if reason.is_empty() {
        Err(vec![ValidationError::field("reason", REASON_REQUIRED)])
    } else if reason.chars().count() > MAX_REASON {
        Err(vec![ValidationError::field("reason", REASON_TOO_LONG)])
    } else {
        Ok(reason)
    }
}

/// A `409 Conflict` page saying why a change is not this site's to make.
fn conflict(why: &str) -> Response {
    let mut response = render_error(why);
    *response.status_mut() = StatusCode::CONFLICT;
    response
}

/// The refusal for a change the network's switch decides, on a hosted site.
const NETWORK_REFUSAL: &str =
    "The network has turned this AI off, so it cannot be turned on or off here.";

/// A `409 Conflict` page when a setting above this site's own decides
/// `feature` (all AI for `None`): the operator's, or on a hosted site the
/// network's. `None` when it is this site's to change.
async fn decided_above(state: &AppState, feature: Option<AiFeature>) -> Option<Response> {
    if state.ai_providers().operator_covers(feature) {
        return Some(conflict(OPERATOR_REFUSAL));
    }
    let policy = state.ai_providers().switch_policy().await?;
    policy
        .network_covers(feature)
        .then(|| conflict(NETWORK_REFUSAL))
}

/// The stored settings, and the restrictions in force worded for a viewer in
/// `tz`, read once.
async fn read_site(state: &AppState, tz: chrono_tz::Tz) -> (Option<SitePolicy>, Vec<AiNoticeView>) {
    let policy = state.ai_providers().switch_policy().await;
    let (_, notices) = state.ai_providers().switch_view(policy.as_ref());
    let notices = notices.iter().map(|n| AiNoticeView::new(n, tz)).collect();
    (policy, notices)
}

/// One feature's row on the page.
#[derive(Serialize)]
struct FeatureRow {
    name: &'static str,
    label: &'static str,
    description: &'static str,
    /// `on`, `off`, `operator` (off by `TROVATO_AI`), `network` (off by the
    /// network, on a hosted site), `all_off` (on, but all AI is off) or `unknown` (the site setting cannot be read).
    state: &'static str,
    /// The form that changes it; empty when nothing here can.
    form: String,
}

/// One recent switch change.
#[derive(Serialize, sqlx::FromRow)]
struct AuditRow {
    created: i64,
    context: serde_json::Value,
}

/// A recent change as the page lists it.
#[derive(Serialize)]
struct AuditView {
    when_utc: String,
    when: String,
    who: String,
    what: String,
    reason: String,
}

impl AuditView {
    fn new(row: AuditRow, tz: chrono_tz::Tz) -> Self {
        let at = chrono::DateTime::from_timestamp(row.created, 0).unwrap_or_default();
        let text = |key: &str| {
            row.context
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let off = row.context.get("off").and_then(|v| v.as_bool());
        let feature = row
            .context
            .get("feature")
            .and_then(|v| v.as_str())
            .and_then(AiFeature::from_name);
        let what = match (text("level").as_str(), off, feature) {
            ("emergency", Some(true), _) => "Turned off all AI".to_string(),
            ("emergency", Some(false), _) => "Turned AI back on".to_string(),
            ("feature", Some(true), Some(f)) => format!("Turned off {}", f.label()),
            ("feature", Some(false), Some(f)) => format!("Turned on {}", f.label()),
            ("site", _, _) => "Imported the switch settings".to_string(),
            _ => "Changed the switch".to_string(),
        };
        Self {
            when_utc: at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            when: at
                .with_timezone(&tz)
                .format("%Y-%m-%d %H:%M %Z")
                .to_string(),
            who: text("changed_by"),
            what,
            reason: text("reason"),
        }
    }
}

/// The last [`RECENT`] switch changes, newest first; `None` when the log
/// could not be read, which the page must not show as no changes at all.
async fn recent_changes(state: &AppState, tz: chrono_tz::Tz) -> Option<Vec<AuditView>> {
    let rows: Vec<AuditRow> = match sqlx::query_as(
        "SELECT created, context FROM system_log \
         WHERE level = 'warn' AND log_type = 'ai_switch' \
         AND context->>'site' IS NOT DISTINCT FROM $2 \
         ORDER BY created DESC, id DESC LIMIT $1",
    )
    .bind(RECENT)
    // Only this site's own changes; the network's name no site.
    .bind(crate::tenant_scope::job_tenant().map(|site| site.to_string()))
    .fetch_all(state.db())
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the AI switch changes");
            return None;
        }
    };
    Some(
        rows.into_iter()
            .map(|row| AuditView::new(row, tz))
            .collect(),
    )
}

/// The form that turns all AI off: the first step, the reason.
fn off_form(reason: &str) -> crate::form::Form {
    crate::form::Form::new(OFF_FORM)
        .action(OFF_PATH)
        .element(
            "reason",
            FormElement::textarea(3)
                .title("Reason")
                .description("Every administrator sees it on every admin page until AI is back on.")
                .default_value(reason.to_string())
                .attribute("maxlength", MAX_REASON.to_string())
                .required()
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Turn off all AI")
                .attribute("class", "button--danger")
                .weight(1),
        )
}

/// A feature's form: off with a reason, or on.
fn feature_form(feature: AiFeature, off: bool, reason: &str) -> crate::form::Form {
    let turn = if off { "off" } else { "on" };
    let mut form = crate::form::Form::new(feature_form_id(feature, off)).action(format!(
        "/admin/system/ai/feature/{}/{turn}",
        feature.name()
    ));
    if off {
        form = form.element(
            "reason",
            FormElement::textfield()
                .title("Reason")
                .default_value(reason.to_string())
                .attribute("id", format!("reason-{}", feature.name()))
                .attribute("maxlength", MAX_REASON.to_string())
                .required()
                .weight(0),
        );
    }
    let label = if off { "Turn off" } else { "Turn on" };
    // A button name of its own: one page holds a form per feature, and the
    // button's id is its name.
    form.element(
        format!("op_{}", feature.name()),
        FormElement::submit(label)
            // Named by the button's own words and the feature's heading,
            // both translated: "Turn off" alone repeats five times.
            .attribute(
                "aria-labelledby",
                format!("op_{name} feature-{name}-title", name = feature.name()),
            )
            .weight(1),
    )
}

/// Which form a re-shown page shows errors on, with what was posted.
struct Shown<'a> {
    form_id: &'a str,
    errors: &'a [ValidationError],
    reason: &'a str,
}

/// Render the page, with `shown` the form a refused submission came from.
async fn render_page(
    state: &AppState,
    session: &Session,
    user: &User,
    shown: Option<Shown<'_>>,
) -> Response {
    let viewer = user_context_for(state, user).await;
    let text = AdminText::for_page(state, &viewer, PATH).await;
    let tz = crate::i18n::timezone_named(user.timezone.as_deref());
    let (policy, notices) = read_site(state, tz).await;
    let network_covers = |feature| policy.as_ref().is_some_and(|p| p.network_covers(feature));
    let site = policy.as_ref().map(|p| &p.own);
    let ai = state.ai_providers();
    let operator_all = ai.operator_covers(None);
    let errors_for = |id: &str| -> (&[ValidationError], &str) {
        match &shown {
            Some(s) if s.form_id == id => (s.errors, s.reason),
            _ => (&[], ""),
        }
    };

    let mut context = tera::Context::new();
    context.insert("path", PATH);
    context.insert("operator_all", &operator_all);
    let network_all = network_covers(None);
    context.insert("network_all", &network_all);
    // The log report is the whole network's, so a hosted site's page does not
    // lead there.
    context.insert("log_here", &crate::tenant_scope::job_tenant().is_none());
    context.insert("notices", &notices);
    let emergency = site.is_some_and(|s| s.emergency_off);
    context.insert("emergency", &emergency);
    context.insert(
        "stored_reason",
        &site
            .filter(|s| s.emergency_off)
            .map(|s| s.emergency_meta().reason)
            .unwrap_or_default(),
    );
    // An unreadable setting refuses every AI call; nothing here can change
    // it until it reads again, since a change starts from what is stored.
    let unknown = site.is_none();
    context.insert("unknown", &unknown);

    if !operator_all && !network_all && !unknown {
        let (form, form_id) = if emergency {
            (
                crate::form::Form::new(ON_FORM)
                    .action(ON_PATH)
                    .element("op", FormElement::submit("Turn AI back on").weight(0)),
                ON_FORM,
            )
        } else {
            let (_, reason) = errors_for(OFF_FORM);
            (off_form(reason), OFF_FORM)
        };
        let (errors, _) = errors_for(form_id);
        match admin_form::render_in(state, session, &viewer, &text, form, errors).await {
            Ok(html) => context.insert("emergency_form", &html),
            Err(response) => return response,
        }
    }

    let mut features = Vec::new();
    for feature in AiFeature::ALL {
        let site_off = site.is_some_and(|s| s.features_off.contains(&feature));
        let (state_word, form) = if ai.operator_covers(Some(feature)) {
            ("operator", None)
        } else if unknown {
            ("unknown", None)
        } else if network_covers(Some(feature)) {
            ("network", None)
        } else if site_off {
            ("off", Some(feature_form(feature, false, "")))
        } else {
            let id = feature_form_id(feature, true);
            let (_, reason) = errors_for(&id);
            (
                if emergency { "all_off" } else { "on" },
                Some(feature_form(feature, true, reason)),
            )
        };
        let form = match form {
            Some(form) => {
                let (errors, _) = errors_for(&form.form_id.clone());
                match admin_form::render_in(state, session, &viewer, &text, form, errors).await {
                    Ok(html) => html,
                    Err(response) => return response,
                }
            }
            None => String::new(),
        };
        features.push(FeatureRow {
            name: feature.name(),
            label: feature.label(),
            description: feature.description(),
            state: state_word,
            form,
        });
    }
    context.insert("features", &features);
    match recent_changes(state, tz).await {
        Some(recent) => context.insert("recent", &recent),
        None => context.insert("recent_unreadable", &true),
    }

    render_admin_template(state, &viewer, "admin/ai-switch.html", context).await
}

/// GET /admin/system/ai
async fn page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if let Some(page) =
        super::admin_ai_provider::no_provider_page(&state, &user, "AI on and off", PATH).await
    {
        return page;
    }
    render_page(&state, &session, &user, None).await
}

/// POST /admin/system/ai/off: the reason, answered with the confirmation.
async fn off(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if let Some(conflict) = decided_above(&state, None).await {
        return conflict;
    }
    let parsed = read_reason(&posted);
    let errors = parsed.as_ref().err().cloned().unwrap_or_default();
    match admin_form::check(&state, &session, &user, &posted, OFF_FORM, errors).await {
        Ok(_) => {}
        Err(Ok(errors)) => {
            let reason = posted.get("reason").unwrap_or_default();
            return render_page(
                &state,
                &session,
                &user,
                Some(Shown {
                    form_id: OFF_FORM,
                    errors: &errors,
                    reason,
                }),
            )
            .await;
        }
        Err(Err(response)) => return response,
    }
    let Ok(reason) = parsed else {
        return super::helpers::render_not_found();
    };

    // The reason waits in the saved state of this one confirmation, so the
    // second step posts only its token and cannot change what the first
    // checked, and two confirmations open at once each keep their own.
    let viewer = user_context_for(&state, &user).await;
    let text = AdminText::for_page(&state, &viewer, PATH).await;
    let form = crate::form::Form::new(CONFIRM_FORM)
        .action(CONFIRM_PATH)
        .element(
            "op",
            FormElement::submit("Yes, turn off all AI")
                .attribute("class", "button--danger")
                .suffix(format!(
                    r#"<a class="button button--secondary" href="{PATH}">{}</a>"#,
                    text.html("Cancel", &[])
                ))
                .weight(1),
        );
    let extra = std::collections::HashMap::from([(
        PENDING_REASON.to_string(),
        serde_json::Value::from(reason.clone()),
    )]);
    let form = match admin_form::build_with(&state, &session, &viewer, form, extra).await {
        Ok(form) => form,
        Err(response) => return response,
    };
    let form_html = match text.scope(|| state.theme().render_form_with_errors(&form, &[])) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to render the confirmation");
            return super::helpers::render_server_error("The confirmation could not be shown.");
        }
    };
    let mut context = tera::Context::new();
    context.insert("path", PATH);
    context.insert("reason", &reason);
    context.insert("form", &form_html);
    render_admin_template(&state, &viewer, "admin/ai-switch-confirm.html", context).await
}

/// POST /admin/system/ai/off/confirm: turn all AI off.
async fn confirm(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if let Some(conflict) = decided_above(&state, None).await {
        return conflict;
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, CONFIRM_FORM, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    let pending = form_state
        .extra
        .get(PENDING_REASON)
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let Some(reason) = pending.filter(|r| !r.trim().is_empty()) else {
        // No reason saved with this confirmation: start again.
        return render_page(
            &state,
            &session,
            &user,
            Some(Shown {
                form_id: OFF_FORM,
                errors: &[ValidationError::field("reason", REASON_REQUIRED)],
                reason: "",
            }),
        )
        .await;
    };
    change(
        &state,
        &session,
        &user,
        &form_state,
        &posted,
        true,
        None,
        &reason,
    )
    .await
}

/// POST /admin/system/ai/on: clear the emergency setting.
async fn on(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if let Some(conflict) = decided_above(&state, None).await {
        return conflict;
    }
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, ON_FORM, Vec::new()).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    change(
        &state,
        &session,
        &user,
        &form_state,
        &posted,
        false,
        None,
        ON_REASON,
    )
    .await
}

/// POST /admin/system/ai/feature/{name}/{off|on}
async fn feature(
    State(state): State<AppState>,
    session: Session,
    Path((name, turn)): Path<(String, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, PERMISSION).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(feature) = AiFeature::from_name(&name) else {
        return super::helpers::render_not_found();
    };
    let off = match turn.as_str() {
        "off" => true,
        "on" => false,
        _ => return super::helpers::render_not_found(),
    };
    if let Some(conflict) = decided_above(&state, Some(feature)).await {
        return conflict;
    }
    let form_id = feature_form_id(feature, off);
    let parsed = if off {
        read_reason(&posted)
    } else {
        Ok(ON_REASON.to_string())
    };
    let errors = parsed.as_ref().err().cloned().unwrap_or_default();
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, &form_id, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => {
                let reason = posted.get("reason").unwrap_or_default();
                return render_page(
                    &state,
                    &session,
                    &user,
                    Some(Shown {
                        form_id: &form_id,
                        errors: &errors,
                        reason,
                    }),
                )
                .await;
            }
            Err(Err(response)) => return response,
        };
    let Ok(reason) = parsed else {
        return super::helpers::render_not_found();
    };
    change(
        &state,
        &session,
        &user,
        &form_state,
        &posted,
        off,
        Some(feature),
        &reason,
    )
    .await
}

/// Make the audited change and go back to the page saying what happened.
#[allow(clippy::too_many_arguments)] // Each handler's checked submission, passed through whole.
async fn change(
    state: &AppState,
    session: &Session,
    user: &User,
    form_state: &crate::form::FormState,
    posted: &PostedForm,
    off: bool,
    feature: Option<AiFeature>,
    reason: &str,
) -> Response {
    if let Err(e) = state
        .ai_providers()
        .set_ai_off(off, feature, &actor(user), reason)
        .await
    {
        tracing::error!(error = %e, "failed to change the AI switch");
        flash::set(
            session,
            flash::Level::Error,
            "The AI switch could not be changed.",
        )
        .await;
        return Redirect::to(PATH).into_response();
    }
    admin_form::submitted(state, user, form_state, posted).await;
    let message = match (off, feature) {
        (true, None) => "All AI is off.".to_string(),
        (false, None) => "AI is back on.".to_string(),
        (true, Some(f)) => format!("{} is off.", f.label()),
        (false, Some(f)) => format!("{} is on.", f.label()),
    };
    flash::set(session, flash::Level::Status, message).await;
    Redirect::to(PATH).into_response()
}

/// The AI switch routes.
pub fn router() -> Router<AppState> {
    // Literal paths: the admin inventory test reads them from this source.
    Router::new()
        .route("/admin/system/ai", get(page))
        .route("/admin/system/ai/off", post(off))
        .route("/admin/system/ai/off/confirm", post(confirm))
        .route("/admin/system/ai/on", post(on))
        .route("/admin/system/ai/feature/{name}/{turn}", post(feature))
}
