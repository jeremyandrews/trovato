//! `/admin/proposals`: the writes nobody has applied yet (B419b).
//!
//! The list shows the proposals the viewer may review (their own, or everyone's
//! with `apply proposals`), filtered by state, tool, channel and requester. A
//! proposal's page shows its summary, details, input and risk, with Apply and
//! Reject. Both buttons are pipeline forms (CSRF and saved form state); a
//! destructive proposal is high risk and its Apply needs the confirmation box.
//! Applying runs the tool again through the invoker as the viewer
//! ([`crate::tools::proposals::apply`]).

use std::collections::HashMap;

use axum::Form;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use tower_sessions::Session;
use uuid::Uuid;

use super::admin_form;
use super::admin_list::{ListQuery, PER_PAGE};
use super::admin_nav::AdminText;
use super::flash;
use super::helpers::{render_admin_template, render_not_found, render_server_error, require_login};
use crate::content::submission::PostedForm;
use crate::form::FormElement;
use crate::i18n::UiMessage;
use crate::state::AppState;
use crate::tools::Channel;
use crate::tools::proposals::{self, DecideError, Filter, Proposal};

const PATH: &str = "/admin/proposals";
const APPLY_FORM_ID: &str = "proposal_apply_form";
const REJECT_FORM_ID: &str = "proposal_reject_form";

const STATES: &[&str] = &[
    proposals::PROPOSED,
    proposals::APPLIED,
    proposals::REJECTED,
    proposals::EXPIRED,
];
const CHANNELS: &[&str] = &["api", "mcp", "assistant", "site_ai", "form"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route(PATH, get(list_proposals))
        .route("/admin/proposals/{id}", get(show_proposal))
        .route("/admin/proposals/{id}/apply", post(apply_proposal))
        .route("/admin/proposals/{id}/reject", post(reject_proposal))
}

/// The risk a person is told: a destructive proposal is high, anything else
/// that writes is normal. An Assistant proposal carries the plugin's own word.
fn risk_of(proposal: &Proposal) -> &str {
    proposal
        .details
        .get("risk")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(if proposal.is_destructive() {
            "high"
        } else {
            "normal"
        })
}

async fn list_proposals(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let query = ListQuery::from_params(&params);
    let pick = |key: &str, allowed: &[&str]| -> Option<String> {
        let wanted = params.get(key).map(|v| v.trim()).unwrap_or("");
        allowed
            .iter()
            .find(|a| **a == wanted)
            .map(|a| (*a).to_string())
    };
    // The registry's tools, the plugins' tools, and any tool the viewer's
    // proposals name that is no longer registered.
    let mut tool_names: Vec<String> = crate::tools::registry()
        .names()
        .into_iter()
        .map(str::to_string)
        .collect();
    tool_names.extend(state.plugin_tools().declared_names());
    match proposals::tool_names(state.db(), &viewer).await {
        Ok(named) => tool_names.extend(named),
        Err(e) => tracing::warn!(error = %e, "failed to list the proposals' tools"),
    }
    tool_names.sort();
    tool_names.dedup();
    let filter = Filter {
        state: pick("state", STATES),
        tool: params
            .get("tool")
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty() && t.len() <= 128),
        channel: pick("channel", CHANNELS),
        requester: Some(query.q.trim().to_string()).filter(|q| !q.is_empty()),
    };
    let (rows, total) =
        match proposals::list(state.db(), &viewer, &filter, PER_PAGE, query.offset()).await {
            Ok(found) => found,
            Err(e) => {
                tracing::error!(error = %e, "failed to list proposals");
                return render_server_error("The proposals could not be read.");
            }
        };
    let options = |values: &[&str]| -> Vec<(String, String)> {
        values
            .iter()
            .map(|v| ((*v).to_string(), (*v).to_string()))
            .collect()
    };
    let list = query.view(total, rows.len(), None);
    let forms = match super::admin_list::render_forms(
        &state,
        &session,
        &user,
        &list,
        PATH,
        "Filter the proposals",
        "Requester contains",
        vec![
            (
                "state",
                FormElement::select(options(STATES))
                    .title("State")
                    .placeholder("- Any -")
                    .default_value(filter.state.clone().unwrap_or_default()),
            ),
            (
                "tool",
                FormElement::select(tool_names.iter().map(|n| (n.clone(), n.clone())).collect())
                    .title("Tool")
                    .placeholder("- Any -")
                    .default_value(filter.tool.clone().unwrap_or_default()),
            ),
            (
                "channel",
                FormElement::select(options(CHANNELS))
                    .title("Channel")
                    .placeholder("- Any -")
                    .default_value(filter.channel.clone().unwrap_or_default()),
            ),
        ],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let entries: Vec<serde_json::Value> = rows
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "created": p.created,
                "tool": p.tool,
                "summary": p.summary,
                "requester": p.requester,
                "channel": p.channel,
                "state": p.state,
                "risk": risk_of(p),
            })
        })
        .collect();
    let mut context = tera::Context::new();
    context.insert("list", &list);
    forms.insert_into(&mut context);
    context.insert("entries", &entries);
    context.insert("path", PATH);
    render_admin_template(&state, &viewer, "admin/proposals.html", context).await
}

async fn show_proposal(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let proposal = match proposals::find(state.db(), id).await {
        Ok(Some(p)) if p.reviewable_by(&viewer) => p,
        Ok(_) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to load a proposal");
            return render_server_error("The proposal could not be read.");
        }
    };
    let here = format!("{PATH}/{id}");
    let text = AdminText::for_page(&state, &viewer, &here).await;
    let mut forms = (None, None);
    if proposal.state == proposals::PROPOSED {
        let mut apply = crate::form::Form::new(APPLY_FORM_ID).action(format!("{here}/apply"));
        let mut weight = 0;
        if proposal.is_destructive() {
            apply = apply.element(
                "confirm",
                FormElement::checkbox()
                    .title("I understand this cannot be undone")
                    .weight(weight),
            );
            weight += 5;
        }
        apply = apply.element(
            "apply",
            FormElement::submit("Apply")
                .attribute(
                    "class",
                    if proposal.is_destructive() {
                        "button--danger"
                    } else {
                        "button--primary"
                    },
                )
                .weight(weight + 10),
        );
        let reject = crate::form::Form::new(REJECT_FORM_ID)
            .action(format!("{here}/reject"))
            .element(
                "reject",
                FormElement::submit("Reject")
                    .attribute("class", "button--secondary")
                    .weight(10),
            );
        let apply_html =
            match admin_form::render_in(&state, &session, &viewer, &text, apply, &[]).await {
                Ok(html) => html,
                Err(response) => return response,
            };
        let reject_html =
            match admin_form::render_in(&state, &session, &viewer, &text, reject, &[]).await {
                Ok(html) => html,
                Err(response) => return response,
            };
        forms = (Some(apply_html), Some(reject_html));
    }
    let mut context = tera::Context::new();
    context.insert("proposal", &proposal);
    context.insert("risk", risk_of(&proposal));
    context.insert("input", &proposal.display_input(&state));
    context.insert("apply_form", &forms.0);
    context.insert("reject_form", &forms.1);
    context.insert("path", &here);
    render_admin_template(&state, &viewer, "admin/proposal.html", context).await
}

/// What a decision does after it: say so, and go to the proposal.
async fn back(session: &Session, id: Uuid, level: flash::Level, message: UiMessage) -> Response {
    flash::set(session, level, message).await;
    Redirect::to(&format!("{PATH}/{id}")).into_response()
}

async fn apply_proposal(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        APPLY_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    let confirmed = posted
        .get("confirm")
        .is_some_and(|v| !v.is_empty() && v != "0");
    match proposals::apply(&state, user.id, id, confirmed).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            back(
                &session,
                id,
                flash::Level::Status,
                UiMessage::new("The proposal was applied."),
            )
            .await
        }
        Err(DecideError::NotFound) => render_not_found(),
        Err(DecideError::Closed(_)) => {
            back(
                &session,
                id,
                flash::Level::Error,
                UiMessage::new("This proposal is no longer open."),
            )
            .await
        }
        Err(DecideError::Busy) => {
            back(
                &session,
                id,
                flash::Level::Error,
                UiMessage::new("This proposal is being decided."),
            )
            .await
        }
        Err(DecideError::ConfirmRequired) => {
            back(
                &session,
                id,
                flash::Level::Error,
                UiMessage::new("Confirm that this cannot be undone to apply it."),
            )
            .await
        }
        Err(DecideError::Refused(_)) => {
            // The reason is on the page (the proposal's outcome) and in the record.
            back(
                &session,
                id,
                flash::Level::Error,
                UiMessage::new("The proposal could not be applied. It is still open."),
            )
            .await
        }
        Err(DecideError::Internal) => render_server_error("The proposal could not be applied."),
    }
}

async fn reject_proposal(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let posted = PostedForm(pairs);
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, REJECT_FORM_ID, Vec::new()).await
        {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return admin_form::refused(&errors),
            Err(Err(response)) => return response,
        };
    match proposals::reject(&state, user.id, id, Channel::Form).await {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            back(
                &session,
                id,
                flash::Level::Status,
                UiMessage::new("The proposal was rejected."),
            )
            .await
        }
        Err(DecideError::NotFound) => render_not_found(),
        Err(DecideError::Internal | DecideError::ConfirmRequired) => {
            render_server_error("The proposal could not be rejected.")
        }
        Err(_) => {
            back(
                &session,
                id,
                flash::Level::Error,
                UiMessage::new("This proposal is no longer open."),
            )
            .await
        }
    }
}
