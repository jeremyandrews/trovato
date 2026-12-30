//! The screens an editor reviews and publishes a stage on (B430), under
//! `/admin/content/stages`, each gated by `publish stages`:
//!
//! - the stages list, with each stage's changes, conflicts and last publish;
//! - the review page: what will change on Live, each conflict as a choice
//!   between Skip (the default) and Overwrite, what is held back and why;
//! - the confirm step, which says it again in sentences;
//! - the publish, of exactly what was reviewed, and its result page;
//! - the compare of one entry with Live, and the discard of one entry;
//! - the undo of a whole publish (B432): its confirm page, which says in
//!   sentences what goes back and asks each conflict as the review page does,
//!   and the undo itself, which lands on the undo's own result page.
//!
//! Every decision is the stage service's ([`crate::stage::StageService`]):
//! the review, the confirm check, the publish, compare and discard. These
//! handlers read a review's groups ([`crate::stage::groups`]) and address
//! every entry by its key, so none of them, and no template, names a kind
//! of entry.

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::FormElement;
use crate::models::User;
use crate::models::stage::{LIVE_STAGE_ID, Stage};
use crate::stage::review::{
    PublishOutcome, StageRequestError, StageReview, StaleReview, resolution_from,
};
use crate::state::AppState;
use crate::tap::UserContext;
use crate::tools::ToolError;

use super::admin_form;
use super::flash;
use super::helpers::{
    render_admin_template, render_error, render_not_found, render_server_error, require_permission,
    user_context_for,
};

/// Where every screen here lives.
const BASE: &str = "/admin/content/stages";

/// The permission every screen here needs.
const PERMISSION: &str = crate::content::PUBLISH_STAGES;

/// The review page's form, which posts the choices to the confirm step.
const REVIEW_FORM: &str = "stage_review_form";

/// The confirm page's form, which publishes.
const PUBLISH_FORM: &str = "stage_publish_form";

/// The discard confirmation's form.
const DISCARD_FORM: &str = "stage_discard_form";

/// The undo confirm page's form, which undoes a publish.
const UNDO_FORM: &str = "stage_undo_form";

/// What the undo says when Live changed since its confirm page.
const STALE_UNDO: &str =
    "Live changed since you looked at this undo. Check it again before undoing.";

/// Said when the undo, prepared by its button, asks a decision first.
const NEEDS_DECISION_UNDO: &str =
    "Part of this undo needs a decision before anything changes. Choose below, then undo.";

/// The prefix of a decision's radio group: `decision:{conflict key}`.
const DECISION: &str = "decision:";

/// Where the review form's saved state keeps the fingerprint it showed.
const REVIEWED_FINGERPRINT: &str = "stage_fingerprint";

/// Where the review form's saved state keeps the conflicts it was reviewed
/// with as Overwrite.
const REVIEWED: &str = "stage_reviewed";
/// The discard form's saved state: what its page showed goes.
const DISCARD_REMOVES: &str = "stage_discard_removes";

/// What the review says when a publish or confirm finds the stage changed.
const STALE: &str = "This stage changed since you reviewed it. Check it again before publishing.";

/// How many publishes the review page lists.
const RECENT_PUBLISHES: i64 = 10;

// =============================================================================
// Shared
// =============================================================================

/// The review page of `stage_id`, with `overwrite` chosen.
fn review_url(stage_id: Uuid, overwrite: &[String]) -> String {
    let mut url = format!("{BASE}/{stage_id}");
    if !overwrite.is_empty() {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(overwrite.iter().map(|k| ("overwrite", k.as_str())))
            .finish();
        url.push('?');
        url.push_str(&query);
    }
    url
}

/// The stage `stage_id`, unless it is Live or there is none.
async fn load_stage(state: &AppState, stage_id: Uuid) -> Result<Stage, Response> {
    match Stage::find_by_id(state.db(), stage_id).await {
        Ok(Some(stage)) if stage.id != LIVE_STAGE_ID => Ok(stage),
        Ok(_) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load a stage");
            Err(render_server_error("Failed to load the stage."))
        }
    }
}

/// The page for a service error: not found, refused (said as it is), or a
/// failure, logged.
fn service_error(e: &anyhow::Error, what: &str) -> Response {
    match e.downcast_ref::<StageRequestError>() {
        Some(StageRequestError::NotFound(_)) => render_not_found(),
        Some(StageRequestError::Refused(message)) => {
            let mut response = render_error(message);
            *response.status_mut() = axum::http::StatusCode::FORBIDDEN;
            response
        }
        None => {
            tracing::error!(error = %format!("{e:#}"), "{what} failed");
            render_server_error(&format!("Failed to {what}."))
        }
    }
}

/// The signed-in user with `publish stages` and their context, or the
/// refusal.
async fn editor(state: &AppState, session: &Session) -> Result<(User, UserContext), Response> {
    let user = require_permission(state, session, PERMISSION).await?;
    let viewer = user_context_for(state, &user).await;
    Ok((user, viewer))
}

/// The name of each user in `ids`, by id; a user who is gone is missing.
async fn user_names(state: &AppState, ids: Vec<Uuid>) -> std::collections::HashMap<Uuid, String> {
    let mut names = std::collections::HashMap::new();
    for id in ids {
        if names.contains_key(&id) {
            continue;
        }
        if let Ok(Some(user)) = User::find_by_id(state.db(), id).await {
            names.insert(id, user.name);
        }
    }
    names
}

/// A publish as the lists show it.
#[derive(Debug, Serialize)]
struct PublishRow {
    id: Uuid,
    url: String,
    finished: i64,
    by: Option<String>,
    items_published: i64,
    items_deleted: i64,
    /// Its undo confirm page, while it is not undone.
    undo_url: Option<String>,
    /// Whether an undo reversed it.
    undone: bool,
}

/// The result page of publish `id`, wherever its record says it ran.
fn result_url(stage_id: Uuid, id: Uuid) -> String {
    format!("{BASE}/{stage_id}/publishes/{id}")
}

/// The undo confirm page of publish `id` of `stage_id`.
fn undo_url(stage_id: Uuid, id: Uuid, overwrite: &[String]) -> String {
    let mut url = format!("{BASE}/{stage_id}/publishes/{id}/undo");
    if !overwrite.is_empty() {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(overwrite.iter().map(|k| ("overwrite", k.as_str())))
            .finish();
        url.push('?');
        url.push_str(&query);
    }
    url
}

/// `publishes` as rows, every publisher's name read in one lookup.
async fn publish_rows(
    state: &AppState,
    publishes: Vec<crate::stage::review::StagePublishSummary>,
) -> Vec<PublishRow> {
    let mut ids: Vec<Uuid> = publishes.iter().filter_map(|p| p.user_id).collect();
    ids.sort();
    ids.dedup();
    let names = user_names(state, ids).await;
    publishes
        .into_iter()
        .map(|p| PublishRow {
            id: p.id,
            url: result_url(p.stage_id, p.id),
            finished: p.finished,
            by: p.user_id.and_then(|id| names.get(&id).cloned()),
            items_published: p.counts.items_published,
            items_deleted: p.counts.items_deleted,
            undo_url: p
                .undone_by
                .is_none()
                .then(|| undo_url(p.stage_id, p.id, &[])),
            undone: p.undone_by.is_some(),
        })
        .collect()
}

/// Check a submission of `form_id`, or the response refusing it.
async fn check_form(
    state: &AppState,
    session: &Session,
    user: &User,
    posted: &PostedForm,
    form_id: &str,
) -> Result<crate::form::FormState, Response> {
    match admin_form::check(state, session, user, posted, form_id, Vec::new()).await {
        Ok(form_state) => Ok(form_state),
        Err(Ok(errors)) => Err(admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

/// Every value posted under `name`.
fn all(posted: &PostedForm, name: &str) -> Vec<String> {
    posted
        .0
        .iter()
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
        .collect()
}

// =============================================================================
// The stages list
// =============================================================================

/// One stage in the list.
#[derive(Debug, Serialize)]
struct StageListRow {
    #[serde(flatten)]
    overview: crate::stage::StageOverview,
    review_url: String,
    last_publish: Option<PublishRow>,
}

/// GET /admin/content/stages
async fn list_page(State(state): State<AppState>, session: Session) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let overview = match state.stage().overview(&viewer).await {
        Ok(overview) => overview,
        Err(e) => return service_error(&e, "list the stages"),
    };
    // Every stage's last publish, with every publisher named in one lookup.
    let mut overview = overview;
    let lasts: Vec<_> = overview
        .iter_mut()
        .filter_map(|stage| stage.last_publish.take())
        .collect();
    let stage_ids: Vec<Uuid> = lasts.iter().map(|p| p.stage_id).collect();
    let mut last_rows: std::collections::HashMap<Uuid, PublishRow> = stage_ids
        .into_iter()
        .zip(publish_rows(&state, lasts).await)
        .collect();
    let rows: Vec<StageListRow> = overview
        .into_iter()
        .map(|stage| StageListRow {
            review_url: format!("{BASE}/{}", stage.id),
            last_publish: last_rows.remove(&stage.id),
            overview: stage,
        })
        .collect();
    let mut context = tera::Context::new();
    context.insert("path", BASE);
    context.insert("stages", &rows);
    render_admin_template(&state, &viewer, "admin/stage-publish-list.html", context).await
}

// =============================================================================
// The review page
// =============================================================================

/// Render the review page of `stage` as `review` shows it.
async fn render_review(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    stage: &Stage,
    review: &StageReview,
) -> Response {
    let groups = review.groups();
    let decisions = review.decisions(&groups);
    let held = review.held(&groups, &decisions);
    let summary = review.summary(&groups);
    let form = if groups.is_empty() {
        None
    } else {
        match review_form(
            state, session, viewer, stage, review, &groups, &decisions, &held,
        )
        .await
        {
            Ok(html) => Some(html),
            Err(response) => return response,
        }
    };
    let publishes = match state
        .stage()
        .recent_publishes(stage.id, Some(RECENT_PUBLISHES))
        .await
    {
        Ok(publishes) => publish_rows(state, publishes).await,
        Err(e) => return service_error(&e, "list the stage's publishes"),
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{}", stage.id));
    context.insert("base", BASE);
    context.insert("stage", &stage_summary(stage));
    context.insert("groups", &groups);
    context.insert("summary", &summary);
    context.insert("form", &form);
    context.insert("publishes", &publishes);
    render_admin_template(state, viewer, "admin/stage-review.html", context).await
}

/// The review form: the decisions, held back and will publish as one
/// markup element (`admin/stage-review-entries.html`, each decision's field
/// named from its conflict's key), and Continue. The fingerprint and the
/// choices the page was reviewed under are kept in the form's saved state,
/// where confirm reads them back.
#[allow(clippy::too_many_arguments)] // the page's parts, each already computed once by the caller
async fn review_form(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    stage: &Stage,
    review: &StageReview,
    groups: &[crate::stage::groups::ReviewGroup],
    decisions: &[crate::stage::groups::Decision],
    held: &[crate::stage::groups::HeldEntry],
) -> Result<String, Response> {
    let text = super::admin_nav::AdminText::for_page(state, viewer, BASE).await;
    let mut context = tera::Context::new();
    context.insert("stage", &stage_summary(stage));
    context.insert("groups", groups);
    // Each decision's two radios, their words in the viewer's language.
    let choices: Vec<serde_json::Value> = decisions
        .iter()
        .map(|d| {
            serde_json::json!({
                "decision": d,
                "chosen": if d.overwrite { "overwrite" } else { "skip" },
                "options": [
                    ["skip", text.plain("Skip: keep Live as it is", &[])],
                    ["overwrite", text.plain("Overwrite: {loses}", &[("loses", d.overwrite_loses.as_str())])],
                ],
            })
        })
        .collect();
    context.insert("decisions", decisions);
    context.insert("choices", &choices);
    context.insert("held", held);
    let entries = text
        .scope(|| {
            state
                .theme()
                .tera()
                .render("admin/stage-review-entries.html", &context)
        })
        .map_err(|e| {
            tracing::error!(error = ?e, "failed to render the stage review entries");
            render_server_error("The review could not be displayed.")
        })?;
    let mut form =
        crate::form::Form::new(REVIEW_FORM).action(format!("{BASE}/{}/confirm", stage.id));
    for decision in decisions {
        form = form.associated_input(format!("{DECISION}{}", decision.conflict_key));
    }
    let form = form
        .element("entries", FormElement::markup(entries).weight(0))
        .element("op", FormElement::submit("Continue").weight(10));
    let extra = std::collections::HashMap::from([
        (
            REVIEWED_FINGERPRINT.to_string(),
            serde_json::json!(review.fingerprint),
        ),
        (REVIEWED.to_string(), serde_json::json!(review.overwrites())),
    ]);
    let built = admin_form::build_with(state, session, viewer, form, extra).await?;
    text.scope(|| state.theme().render_form_with_errors(&built, &[]))
        .map_err(|e| {
            tracing::error!(error = %e, "failed to render the stage review form");
            render_server_error("The form could not be displayed.")
        })
}

/// What the stage itself shows on a page.
#[derive(Debug, Serialize)]
struct StageSummary {
    id: Uuid,
    label: String,
    machine_name: String,
}

fn stage_summary(stage: &Stage) -> StageSummary {
    StageSummary {
        id: stage.id,
        label: stage.label.clone(),
        machine_name: stage.machine_name.clone(),
    }
}

/// GET /admin/content/stages/{stage}, `?overwrite=` naming each conflict
/// to show as Overwrite (Back to review keeps the choices this way).
async fn review_page(
    State(state): State<AppState>,
    session: Session,
    Path(stage_id): Path<Uuid>,
    RawQuery(query): RawQuery,
) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let stage = match load_stage(&state, stage_id).await {
        Ok(stage) => stage,
        Err(response) => return response,
    };
    let overwrite: Vec<String> = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .filter(|(k, _)| k == "overwrite")
        .map(|(_, v)| v.into_owned())
        .collect();
    let review = match state
        .stage()
        .review(stage_id, &viewer, &resolution_from(&overwrite, false))
        .await
    {
        Ok(review) => review,
        Err(e) => return service_error(&e, "review the stage"),
    };
    render_review(&state, &session, &viewer, &stage, &review).await
}

// =============================================================================
// Confirm
// =============================================================================

/// POST /admin/content/stages/{stage}/confirm
async fn confirm_page(
    State(state): State<AppState>,
    session: Session,
    Path(stage_id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let stage = match load_stage(&state, stage_id).await {
        Ok(stage) => stage,
        Err(response) => return response,
    };
    let form_state = match check_form(&state, &session, &user, &posted, REVIEW_FORM).await {
        Ok(form_state) => form_state,
        Err(response) => return response,
    };
    // What the page was reviewed under, as its form saved it.
    let reviewed_keys: Vec<String> = form_state
        .extra
        .get(REVIEWED)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let reviewed_fingerprint = form_state
        .extra
        .get(REVIEWED_FINGERPRINT)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reviewed = resolution_from(&reviewed_keys, false);
    let mut chosen_keys: Vec<String> = posted
        .0
        .iter()
        .filter(|(_, v)| v == "overwrite")
        .filter_map(|(k, _)| k.strip_prefix(DECISION).map(str::to_string))
        .collect();
    chosen_keys.sort();
    chosen_keys.dedup();
    let chosen = resolution_from(&chosen_keys, false);
    let review = match state
        .stage()
        .confirm(stage_id, &viewer, &reviewed, &reviewed_fingerprint, &chosen)
        .await
    {
        Ok(review) => review,
        Err(e) if e.downcast_ref::<StaleReview>().is_some() => {
            flash::set(&session, flash::Level::Warning, STALE).await;
            return Redirect::to(&review_url(stage_id, &chosen_keys)).into_response();
        }
        Err(e) => return service_error(&e, "check the review"),
    };
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    render_confirm(&state, &session, &viewer, &stage, &review).await
}

async fn render_confirm(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    stage: &Stage,
    review: &StageReview,
) -> Response {
    let groups = review.groups();
    let decisions = review.decisions(&groups);
    let summary = review.summary(&groups);
    let overwrites: Vec<_> = decisions.iter().filter(|d| d.overwrite).collect();
    let chosen = review.overwrites();
    // Deleting the stage after is offered only when it would then be empty.
    let offer_delete = summary.skipped == 0 && summary.held_back == 0;
    let text = super::admin_nav::AdminText::for_page(state, viewer, BASE).await;
    // The fingerprint and the choices, as the publish reads them.
    let hidden: String = std::iter::once(("fingerprint", review.fingerprint.as_str()))
        .chain(chosen.iter().map(|key| ("overwrite", key.as_str())))
        .map(|(name, value)| {
            format!(
                r#"<input type="hidden" name="{name}" value="{}">"#,
                tera::escape_html(value)
            )
        })
        .collect();
    let back = review_url(stage.id, &chosen);
    let mut form = crate::form::Form::new(PUBLISH_FORM)
        .action(format!("{BASE}/{}/publish", stage.id))
        .associated_input("fingerprint")
        .associated_input("overwrite")
        .element("_publish_fields", FormElement::markup(hidden).weight(0));
    if offer_delete {
        form = form.element(
            "delete_stage",
            FormElement::checkbox()
                .title("Delete this stage after publishing")
                .default_value(true)
                .weight(1),
        );
    }
    let form = form.element(
        "op",
        FormElement::submit("Publish to Live")
            .suffix(format!(
                r#"<a class="button button--secondary" href="{}">{}</a>"#,
                tera::escape_html(&back),
                text.html("Back to review", &[])
            ))
            .weight(10),
    );
    let built = match admin_form::render_in(state, session, viewer, &text, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{}", stage.id));
    context.insert("stage", &stage_summary(stage));
    context.insert("groups", &groups);
    context.insert("overwrites", &overwrites);
    context.insert("summary", &summary);
    context.insert("form", &built);
    render_admin_template(state, viewer, "admin/stage-confirm.html", context).await
}

// =============================================================================
// Publish and its result
// =============================================================================

/// POST /admin/content/stages/{stage}/publish
async fn publish(
    State(state): State<AppState>,
    session: Session,
    Path(stage_id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let stage = match load_stage(&state, stage_id).await {
        Ok(stage) => stage,
        Err(response) => return response,
    };
    let form_state = match check_form(&state, &session, &user, &posted, PUBLISH_FORM).await {
        Ok(form_state) => form_state,
        Err(response) => return response,
    };
    let overwrite = all(&posted, "overwrite");
    let input = serde_json::json!({
        "stage": stage_id.to_string(),
        "fingerprint": posted.get("fingerprint").unwrap_or_default(),
        "overwrite": overwrite,
    });
    let outcome: PublishOutcome =
        match super::web_tool::run(&state, user.id, "stage_publish", input).await {
            Ok(value) => match serde_json::from_value(value) {
                Ok(outcome) => outcome,
                Err(e) => {
                    tracing::error!(error = %e, "stage_publish answered with no outcome");
                    return render_server_error("Failed to publish the stage.");
                }
            },
            Err(ToolError::Conflict { .. }) => {
                flash::set(&session, flash::Level::Warning, STALE).await;
                return Redirect::to(&review_url(stage_id, &overwrite)).into_response();
            }
            Err(e) => return super::web_tool::refusal(&e, "Failed to publish the stage."),
        };
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    let Some(publish_id) = outcome.publish_id else {
        // Nothing was written: say what failed.
        let mut context = tera::Context::new();
        context.insert("path", &format!("{BASE}/{stage_id}"));
        context.insert("stage", &stage_summary(&stage));
        context.insert(
            "error",
            &outcome.result.error_message.clone().unwrap_or_default(),
        );
        context.insert("review_url", &review_url(stage_id, &overwrite));
        return render_admin_template(&state, &viewer, "admin/stage-publish-failed.html", context)
            .await;
    };
    if posted.get("delete_stage").is_some() {
        match state.stage().delete_stage(stage_id).await {
            Ok(_) => {
                flash::set(
                    &session,
                    flash::Level::Status,
                    crate::i18n::UiMessage::new("Published, and the stage {label} was deleted.")
                        .arg("label", stage.label.as_str()),
                )
                .await;
            }
            Err(e) => {
                tracing::info!(error = %e, stage_id = %stage_id, "stage delete after publish refused");
                flash::set(
                    &session,
                    flash::Level::Warning,
                    crate::i18n::UiMessage::new("Published. The stage was not deleted: {reason}")
                        .arg("reason", e.to_string()),
                )
                .await;
            }
        }
    }
    Redirect::to(&format!("{BASE}/{stage_id}/publishes/{publish_id}")).into_response()
}

/// One item a publish changed, with its links.
#[derive(Debug, Serialize)]
struct ResultItem {
    title: String,
    change: crate::stage::review::ItemChange,
    live_url: Option<String>,
    compare_url: Option<String>,
}

/// GET /admin/content/stages/{stage}/publishes/{id}
async fn result_page(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, publish_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let record = match state.stage().publish_record(publish_id).await {
        Ok(Some(record)) if record.stage_id == stage_id => record,
        Ok(_) => return render_not_found(),
        Err(e) => return service_error(&e, "load the publish record"),
    };
    let by = match record.user_id {
        Some(id) => user_names(&state, vec![id]).await.remove(&id),
        None => None,
    };
    let items: Vec<ResultItem> = record
        .items
        .iter()
        .map(|i| {
            let deleted = i.change == crate::stage::review::ItemChange::Deleted;
            ResultItem {
                title: i.title.clone(),
                change: i.change,
                live_url: (!deleted).then(|| crate::stage::groups::live_item_url(i.item_id)),
                compare_url: (i.live_revision_before.is_some() && i.live_revision_after.is_some())
                    .then(|| {
                        format!(
                            "{BASE}/{stage_id}/publishes/{publish_id}/compare/{}",
                            i.item_id
                        )
                    }),
            }
        })
        .collect();
    let stage_exists = matches!(Stage::find_by_id(state.db(), stage_id).await, Ok(Some(_)));
    // The undo that reversed this publish, or the publish this one undid,
    // each at its own result page.
    let linked = |id: Option<Uuid>| {
        let state = state.clone();
        async move {
            match id {
                Some(id) => match state.stage().publish_record(id).await {
                    Ok(Some(other)) => Some(result_url(other.stage_id, other.id)),
                    _ => None,
                },
                None => None,
            }
        }
    };
    let undone_by_url = linked(record.undone_by).await;
    let undoes_url = linked(record.undoes).await;
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{stage_id}"));
    context.insert(
        "undo_url",
        &record
            .undone_by
            .is_none()
            .then(|| undo_url(stage_id, publish_id, &[])),
    );
    context.insert("undone_by_url", &undone_by_url);
    context.insert("undoes_url", &undoes_url);
    context.insert("stage_label", &record.stage_label);
    context.insert("stage_id", &stage_id);
    context.insert(
        "review_url",
        &stage_exists.then(|| format!("{BASE}/{stage_id}")),
    );
    context.insert("finished", &record.finished);
    context.insert("by", &by);
    context.insert("counts", &record.counts);
    context.insert("groups", &record.groups);
    context.insert("items", &items);
    render_admin_template(&state, &viewer, "admin/stage-publish-result.html", context).await
}

/// GET /admin/content/stages/{stage}/publishes/{id}/compare/{item}
async fn result_compare_page(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, publish_id, item_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let compared = match state
        .stage()
        .compare_published(
            stage_id,
            publish_id,
            item_id,
            &viewer,
            state.items(),
            state.content_types(),
        )
        .await
    {
        Ok(compared) => compared,
        Err(e) => return service_error(&e, "compare the published item"),
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{stage_id}"));
    context.insert(
        "result_url",
        &format!("{BASE}/{stage_id}/publishes/{publish_id}"),
    );
    context.insert("compared", &compared);
    render_admin_template(&state, &viewer, "admin/stage-publish-compare.html", context).await
}

// =============================================================================
// Undo a publish (B432)
// =============================================================================

/// The publish record `publish_id` of `stage_id`, or the page refusing it.
async fn load_record(
    state: &AppState,
    stage_id: Uuid,
    publish_id: Uuid,
) -> Result<crate::stage::review::StagePublishRecord, Response> {
    match state.stage().publish_record(publish_id).await {
        Ok(Some(record)) if record.stage_id == stage_id => Ok(record),
        Ok(_) => Err(render_not_found()),
        Err(e) => Err(service_error(&e, "load the publish record")),
    }
}

/// GET /admin/content/stages/{stage}/publishes/{id}/undo, `?overwrite=`
/// naming each conflict to show as Overwrite.
///
/// Showing the page changes nothing. Before the undo is prepared it says
/// what goes back and what cannot; the button prepares the undo and goes
/// ahead only when nothing needs a decision. Once prepared, the page reviews
/// the undo's generated stage and asks each decision here.
async fn undo_page(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, publish_id)): Path<(Uuid, Uuid)>,
    RawQuery(query): RawQuery,
) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let record = match load_record(&state, stage_id, publish_id).await {
        Ok(record) => record,
        Err(response) => return response,
    };
    let result = result_url(stage_id, publish_id);
    if let Some(by) = record.undone_by {
        let by_url = match state.stage().publish_record(by).await {
            Ok(Some(other)) => Some(result_url(other.stage_id, other.id)),
            _ => None,
        };
        let mut context = tera::Context::new();
        context.insert("path", &format!("{BASE}/{stage_id}"));
        context.insert("stage_label", &record.stage_label);
        context.insert("finished", &record.finished);
        context.insert("result_url", &result);
        context.insert("undone_by_url", &by_url);
        return render_admin_template(&state, &viewer, "admin/stage-undo-done.html", context).await;
    }
    let overwrite: Vec<String> = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .filter(|(k, _)| k == "overwrite")
        .map(|(_, v)| v.into_owned())
        .collect();
    let found = match state
        .stage()
        .prepared_undo_review(publish_id, &viewer, &resolution_from(&overwrite, false))
        .await
    {
        Ok(found) => found,
        Err(e) => return service_error(&e, "review the undo"),
    };
    let gaps = match state.stage().undo_gap_titles(&record).await {
        Ok(gaps) => gaps,
        Err(e) => return service_error(&e, "review the undo"),
    };
    let (undo_stage, groups, fingerprint, overwrites, held_back) = match &found {
        Some((stage, review)) => (
            Some(*stage),
            review.groups(),
            review.fingerprint.clone(),
            review.overwrites(),
            review.held_back.as_slice(),
        ),
        None => (None, Vec::new(), String::new(), Vec::new(), &[][..]),
    };
    let decisions = match &found {
        Some((_, review)) => review.decisions(&groups),
        None => Vec::new(),
    };
    let summary = found.as_ref().map(|(_, review)| review.summary(&groups));
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, BASE).await;
    let decisions_html = if decisions.is_empty() {
        String::new()
    } else {
        let choices: Vec<serde_json::Value> = decisions
            .iter()
            .map(|d| {
                serde_json::json!({
                    "decision": d,
                    "chosen": if d.overwrite { "overwrite" } else { "skip" },
                    "options": [
                        ["skip", text.plain("Skip: keep Live as it is", &[])],
                        ["overwrite", text.plain("Overwrite: {loses}", &[("loses", d.overwrite_loses.as_str())])],
                    ],
                })
            })
            .collect();
        let mut context = tera::Context::new();
        context.insert("stage", &serde_json::json!({ "id": undo_stage }));
        context.insert("choices", &choices);
        match text.scope(|| {
            state
                .theme()
                .tera()
                .render("admin/stage-undo-decisions.html", &context)
        }) {
            Ok(html) => html,
            Err(e) => {
                tracing::error!(error = ?e, "failed to render the undo's decisions");
                return render_server_error("The undo could not be displayed.");
            }
        }
    };
    let mut form = crate::form::Form::new(UNDO_FORM)
        .action(format!("{BASE}/{stage_id}/publishes/{publish_id}/undo"));
    for decision in &decisions {
        form = form.associated_input(format!("{DECISION}{}", decision.conflict_key));
    }
    if !decisions_html.is_empty() {
        form = form.element("decisions", FormElement::markup(decisions_html).weight(0));
    }
    let form = form.element(
        "op",
        FormElement::submit("Undo publish")
            .suffix(format!(
                r#"<a class="button button--secondary" href="{}">{}</a>"#,
                tera::escape_html(&result),
                text.html("Cancel", &[])
            ))
            .weight(10),
    );
    let extra = std::collections::HashMap::from([
        (
            REVIEWED_FINGERPRINT.to_string(),
            serde_json::json!(fingerprint),
        ),
        (REVIEWED.to_string(), serde_json::json!(overwrites)),
    ]);
    let built = match admin_form::build_with(&state, &session, &viewer, form, extra).await {
        Ok(built) => built,
        Err(response) => return response,
    };
    let form_html = match text.scope(|| state.theme().render_form_with_errors(&built, &[])) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to render the undo form");
            return render_server_error("The form could not be displayed.");
        }
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{stage_id}"));
    context.insert("stage_label", &record.stage_label);
    context.insert("finished", &record.finished);
    context.insert("result_url", &result);
    context.insert(
        "goes_back",
        &crate::stage::undo::UndoCounts::of(&record.undo).sentence(),
    );
    context.insert("summary", &summary);
    // Held back for a reason other than the decision asked above: a skipped
    // conflict and what waits on it, or is needed by it, go back once the
    // conflict is overwritten.
    let cannot_go_back = held_back
        .iter()
        .filter(|h| {
            !matches!(
                h.reason,
                crate::stage::review::HeldReason::Skipped
                    | crate::stage::review::HeldReason::DependsOnSkipped
                    | crate::stage::review::HeldReason::NeededBySkipped
            )
        })
        .count();
    context.insert("cannot_go_back", &cannot_go_back);
    context.insert("prepared", &found.is_some());
    context.insert("gaps", &gaps);
    context.insert("decisions", &decisions);
    context.insert("form", &form_html);
    render_admin_template(&state, &viewer, "admin/stage-undo.html", context).await
}

/// POST /admin/content/stages/{stage}/publishes/{id}/undo
async fn undo_submit(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, publish_id)): Path<(Uuid, Uuid)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let record = match load_record(&state, stage_id, publish_id).await {
        Ok(record) => record,
        Err(response) => return response,
    };
    let form_state = match check_form(&state, &session, &user, &posted, UNDO_FORM).await {
        Ok(form_state) => form_state,
        Err(response) => return response,
    };
    let mut reviewed_keys: Vec<String> = form_state
        .extra
        .get(REVIEWED)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    reviewed_keys.sort();
    let reviewed_fingerprint = form_state
        .extra
        .get(REVIEWED_FINGERPRINT)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut chosen: Vec<String> = posted
        .0
        .iter()
        .filter(|(_, v)| v == "overwrite")
        .filter_map(|(k, _)| k.strip_prefix(DECISION).map(str::to_string))
        .collect();
    chosen.sort();
    chosen.dedup();
    let back = undo_url(stage_id, publish_id, &chosen);
    // Not prepared when the page was shown: prepare it now, and go ahead
    // only when its review asks nothing; otherwise the page asks it.
    if reviewed_fingerprint.is_empty() {
        let input = serde_json::json!({ "publish": publish_id.to_string(), "review": true });
        let prepared =
            match super::web_tool::run(&state, user.id, "undo_stage_publish", input).await {
                Ok(value) => value,
                Err(e) => return super::web_tool::refusal(&e, "Failed to undo the publish."),
            };
        let asks = |key: &str| {
            prepared
                .get(key)
                .and_then(serde_json::Value::as_array)
                .is_some_and(|found| !found.is_empty())
        };
        let fingerprint = prepared
            .get("fingerprint")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        if asks("conflicts") || asks("held_back") || fingerprint.is_empty() {
            flash::set(&session, flash::Level::Warning, NEEDS_DECISION_UNDO).await;
            return Redirect::to(&undo_url(stage_id, publish_id, &[])).into_response();
        }
        return run_undo(
            &state,
            &session,
            &user,
            &viewer,
            &record,
            &form_state,
            &posted,
            stage_id,
            publish_id,
            fingerprint,
            Vec::new(),
        )
        .await;
    }
    // A choice changed on the page: what was reviewed must still hold, and
    // the undo carries out the review of the choices made.
    let fingerprint = if chosen == reviewed_keys {
        reviewed_fingerprint
    } else {
        let Some(undo_stage) = record.undo_stage_id else {
            flash::set(&session, flash::Level::Warning, STALE_UNDO).await;
            return Redirect::to(&back).into_response();
        };
        match state
            .stage()
            .confirm(
                undo_stage,
                &viewer,
                &resolution_from(&reviewed_keys, false),
                &reviewed_fingerprint,
                &resolution_from(&chosen, false),
            )
            .await
        {
            Ok(review) => review.fingerprint,
            Err(e) if e.downcast_ref::<StaleReview>().is_some() => {
                flash::set(&session, flash::Level::Warning, STALE_UNDO).await;
                return Redirect::to(&back).into_response();
            }
            Err(e) => return service_error(&e, "check the undo"),
        }
    };
    run_undo(
        &state,
        &session,
        &user,
        &viewer,
        &record,
        &form_state,
        &posted,
        stage_id,
        publish_id,
        fingerprint,
        chosen,
    )
    .await
}

/// Undo publish `publish_id` through the `undo_stage_publish` tool with
/// `fingerprint` and the `chosen` overwrites, answering the result page, the
/// failed publish page, or the undo page again when Live moved.
#[allow(clippy::too_many_arguments)] // the submit's own state, passed on whole
async fn run_undo(
    state: &AppState,
    session: &Session,
    user: &User,
    viewer: &UserContext,
    record: &crate::stage::review::StagePublishRecord,
    form_state: &crate::form::FormState,
    posted: &PostedForm,
    stage_id: Uuid,
    publish_id: Uuid,
    fingerprint: String,
    chosen: Vec<String>,
) -> Response {
    let back = undo_url(stage_id, publish_id, &chosen);
    let input = serde_json::json!({
        "publish": publish_id.to_string(),
        "fingerprint": fingerprint,
        "overwrite": chosen,
    });
    let outcome: PublishOutcome =
        match super::web_tool::run(state, user.id, "undo_stage_publish", input).await {
            Ok(value) => match serde_json::from_value(value) {
                Ok(outcome) => outcome,
                Err(e) => {
                    tracing::error!(error = %e, "undo_stage_publish answered with no outcome");
                    return render_server_error("Failed to undo the publish.");
                }
            },
            Err(ToolError::Conflict { .. }) => {
                flash::set(session, flash::Level::Warning, STALE_UNDO).await;
                return Redirect::to(&back).into_response();
            }
            Err(e) => return super::web_tool::refusal(&e, "Failed to undo the publish."),
        };
    admin_form::submitted(state, user, form_state, posted).await;
    let Some(undone_by) = outcome.publish_id else {
        let mut context = tera::Context::new();
        context.insert("path", &format!("{BASE}/{stage_id}"));
        context.insert(
            "stage",
            &serde_json::json!({ "id": stage_id, "label": record.stage_label }),
        );
        context.insert(
            "error",
            &outcome.result.error_message.clone().unwrap_or_default(),
        );
        context.insert("review_url", &back);
        return render_admin_template(state, viewer, "admin/stage-publish-failed.html", context)
            .await;
    };
    flash::set(
        session,
        flash::Level::Status,
        crate::i18n::UiMessage::new("The publish of {label} was undone.")
            .arg("label", record.stage_label.as_str()),
    )
    .await;
    Redirect::to(&result_url(outcome.result.stage_id, undone_by)).into_response()
}

// =============================================================================
// Compare
// =============================================================================

/// GET /admin/content/stages/{stage}/compare/{key}
async fn compare_page(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, key)): Path<(Uuid, String)>,
) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let stage = match load_stage(&state, stage_id).await {
        Ok(stage) => stage,
        Err(response) => return response,
    };
    let compared = match state
        .stage()
        .compare(
            stage_id,
            &key,
            &viewer,
            state.items(),
            state.content_types(),
        )
        .await
    {
        Ok(compared) => compared,
        Err(e) => return service_error(&e, "compare the entry"),
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{stage_id}"));
    context.insert("stage", &stage_summary(&stage));
    context.insert("compared", &compared);
    render_admin_template(&state, &viewer, "admin/stage-compare.html", context).await
}

// =============================================================================
// Discard
// =============================================================================

/// GET /admin/content/stages/{stage}/discard/{key}
async fn discard_form(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, key)): Path<(Uuid, String)>,
) -> Response {
    let (_, viewer) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let stage = match load_stage(&state, stage_id).await {
        Ok(stage) => stage,
        Err(response) => return response,
    };
    let preview = match state
        .stage()
        .discard_entry_preview(stage_id, &key, &viewer)
        .await
    {
        Ok(preview) => preview,
        Err(e) => return service_error(&e, "find the entry"),
    };
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, BASE).await;
    let back = format!("{BASE}/{stage_id}");
    let form = crate::form::Form::new(DISCARD_FORM)
        .action(format!("{BASE}/{stage_id}/discard/{key}"))
        .element(
            "op",
            FormElement::submit("Remove from this stage")
                .attribute("class", "button--danger")
                .suffix(format!(
                    r#"<a class="button button--secondary" href="{back}">{}</a>"#,
                    text.html("Cancel", &[])
                ))
                .weight(10),
        );
    // What this page shows goes: the discard removes exactly that, or
    // nothing if the stage changed since.
    let extra = std::collections::HashMap::from([(
        DISCARD_REMOVES.to_string(),
        serde_json::to_value(&preview.removes).unwrap_or(serde_json::Value::Null),
    )]);
    let built = match admin_form::build_with(&state, &session, &viewer, form, extra).await {
        Ok(built) => built,
        Err(response) => return response,
    };
    let form_html = match text.scope(|| state.theme().render_form_with_errors(&built, &[])) {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to render the discard form");
            return render_server_error("The form could not be displayed.");
        }
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{stage_id}"));
    context.insert("stage", &stage_summary(&stage));
    context.insert("preview", &preview);
    context.insert("form", &form_html);
    render_admin_template(&state, &viewer, "admin/stage-discard.html", context).await
}

/// POST /admin/content/stages/{stage}/discard/{key}
async fn discard_submit(
    State(state): State<AppState>,
    session: Session,
    Path((stage_id, key)): Path<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (user, _) = match editor(&state, &session).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let stage = match load_stage(&state, stage_id).await {
        Ok(stage) => stage,
        Err(response) => return response,
    };
    let form_state = match check_form(&state, &session, &user, &posted, DISCARD_FORM).await {
        Ok(form_state) => form_state,
        Err(response) => return response,
    };
    let expected = form_state
        .extra
        .get(DISCARD_REMOVES)
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut input = serde_json::json!({ "stage": stage_id.to_string(), "entity": key });
    if !expected.is_null() {
        input["expected"] = expected;
    }
    match super::web_tool::run(&state, user.id, "stage_discard", input).await {
        Ok(_) => {}
        Err(ToolError::Conflict { .. }) => {
            // The entry changed since its confirm page: nothing was removed,
            // and the page is shown again as the stage is now.
            flash::set(
                &session,
                flash::Level::Warning,
                crate::i18n::UiMessage::new(
                    "This entry changed since you looked at it. Nothing was removed; check what goes with it again.",
                ),
            )
            .await;
            return Redirect::to(&format!("{BASE}/{stage_id}/discard/{key}")).into_response();
        }
        Err(e) => return super::web_tool::refusal(&e, "Failed to discard the entry."),
    }
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(
        &session,
        flash::Level::Status,
        crate::i18n::UiMessage::new("Removed from {label}. Live was not changed.")
            .arg("label", stage.label.as_str()),
    )
    .await;
    Redirect::to(&format!("{BASE}/{stage_id}")).into_response()
}

// =============================================================================
// Router
// =============================================================================

/// The stage review and publish screens.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(BASE, get(list_page))
        .route("/admin/content/stages/{stage}", get(review_page))
        .route("/admin/content/stages/{stage}/confirm", post(confirm_page))
        .route("/admin/content/stages/{stage}/publish", post(publish))
        .route(
            "/admin/content/stages/{stage}/publishes/{id}",
            get(result_page),
        )
        .route(
            "/admin/content/stages/{stage}/publishes/{id}/compare/{item}",
            get(result_compare_page),
        )
        .route(
            "/admin/content/stages/{stage}/publishes/{id}/undo",
            get(undo_page).post(undo_submit.erased()),
        )
        .route(
            "/admin/content/stages/{stage}/compare/{key}",
            get(compare_page),
        )
        .route(
            "/admin/content/stages/{stage}/discard/{key}",
            get(discard_form).post(discard_submit.erased()),
        )
}
