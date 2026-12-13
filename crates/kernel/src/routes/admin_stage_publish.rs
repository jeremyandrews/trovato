//! The screens an editor reviews and publishes a stage on (B430), under
//! `/admin/content/stages`, each gated by `publish stages`:
//!
//! - the stages list, with each stage's changes, conflicts and last publish;
//! - the review page: what will change on Live, each conflict as a choice
//!   between Skip (the default) and Overwrite, what is held back and why;
//! - the confirm step, which says it again in sentences;
//! - the publish, of exactly what was reviewed, and its result page;
//! - the compare of one entry with Live, and the discard of one entry.
//!
//! Every decision is the stage service's ([`crate::stage::StageService`]):
//! the review, the confirm check, the publish, compare and discard. These
//! handlers read a review's groups ([`crate::stage::groups`]) and address
//! every entry by its key, so none of them, and no template, names a kind
//! of entry.

use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::FormElement;
use crate::models::User;
use crate::models::stage::{LIVE_STAGE_ID, Stage};
use crate::stage::ConflictResolution;
use crate::stage::review::{StageRequestError, StageReview, StaleReview, resolution_from};
use crate::state::AppState;
use crate::tap::UserContext;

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

/// The prefix of a decision's radio group: `decision:{conflict key}`.
const DECISION: &str = "decision:";

/// What the review says when a publish or confirm finds the stage changed.
const STALE: &str = "This stage changed since you reviewed it. Check it again before publishing.";

/// How many publishes the review page lists.
const RECENT_PUBLISHES: usize = 10;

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
}

async fn publish_rows(
    state: &AppState,
    stage_id: Uuid,
    publishes: Vec<crate::stage::review::StagePublishSummary>,
) -> Vec<PublishRow> {
    let ids: Vec<Uuid> = publishes.iter().filter_map(|p| p.user_id).collect();
    let names = user_names(state, ids).await;
    publishes
        .into_iter()
        .map(|p| PublishRow {
            id: p.id,
            url: format!("{BASE}/{stage_id}/publishes/{}", p.id),
            finished: p.finished,
            by: p.user_id.and_then(|id| names.get(&id).cloned()),
            items_published: p.counts.items_published,
            items_deleted: p.counts.items_deleted,
        })
        .collect()
}

/// A pipeline form `form_id` posting to `action`, built for `viewer`: its
/// CSRF token and build id, for a template that draws the form's own
/// markup (fieldsets of radios, repeated hidden fields) around them.
#[derive(Debug, Serialize)]
struct BuiltForm {
    id: &'static str,
    action: String,
    token: String,
    build_id: String,
}

async fn build_form(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    form_id: &'static str,
    action: String,
) -> Result<BuiltForm, Response> {
    let form = crate::form::Form::new(form_id).action(&action);
    let built = admin_form::build_for(state, session, viewer, form).await?;
    Ok(BuiltForm {
        id: form_id,
        action,
        token: built.token,
        build_id: built.form_build_id,
    })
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
    let mut rows = Vec::with_capacity(overview.len());
    for mut stage in overview {
        let last = stage.last_publish.take();
        let last_publish = match last {
            Some(p) => publish_rows(&state, stage.id, vec![p]).await.pop(),
            None => None,
        };
        rows.push(StageListRow {
            review_url: format!("{BASE}/{}", stage.id),
            overview: stage,
            last_publish,
        });
    }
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
        match build_form(
            state,
            session,
            viewer,
            REVIEW_FORM,
            format!("{BASE}/{}/confirm", stage.id),
        )
        .await
        {
            Ok(form) => Some(form),
            Err(response) => return response,
        }
    };
    let publishes = match state.stage().publishes(stage.id).await {
        Ok(mut publishes) => {
            publishes.truncate(RECENT_PUBLISHES);
            publish_rows(state, stage.id, publishes).await
        }
        Err(e) => return service_error(&e, "list the stage's publishes"),
    };
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{}", stage.id));
    context.insert("base", BASE);
    context.insert("stage", &stage_summary(stage));
    context.insert("groups", &groups);
    context.insert("decisions", &decisions);
    context.insert("held", &held);
    context.insert("summary", &summary);
    context.insert("fingerprint", &review.fingerprint);
    context.insert("reviewed", &review.overwrites());
    context.insert("form", &form);
    context.insert("publishes", &publishes);
    render_admin_template(state, viewer, "admin/stage-review.html", context).await
}

/// What a page shows of the stage itself.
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
    let reviewed = resolution_from(&all(&posted, "reviewed"), false);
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
        .confirm(
            stage_id,
            &viewer,
            &reviewed,
            posted.get("fingerprint").unwrap_or_default(),
            &chosen,
        )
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
    let form = match build_form(
        state,
        session,
        viewer,
        PUBLISH_FORM,
        format!("{BASE}/{}/publish", stage.id),
    )
    .await
    {
        Ok(form) => form,
        Err(response) => return response,
    };
    let chosen = review.overwrites();
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{}", stage.id));
    context.insert("stage", &stage_summary(stage));
    context.insert("groups", &groups);
    context.insert("overwrites", &overwrites);
    context.insert("summary", &summary);
    // Deleting the stage after is offered only when it would then be empty.
    context.insert(
        "offer_delete",
        &(summary.skipped == 0 && summary.held_back == 0),
    );
    context.insert("fingerprint", &review.fingerprint);
    context.insert("chosen", &chosen);
    // The query of Back to review, which keeps the choices.
    context.insert(
        "back_query",
        &review_url(stage.id, &chosen)
            .split_once('?')
            .map(|(_, q)| q.to_string())
            .unwrap_or_default(),
    );
    context.insert("form", &form);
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
    let resolution: ConflictResolution = resolution_from(&overwrite, false);
    let outcome = match state
        .stage()
        .publish_reviewed(
            stage_id,
            &viewer,
            &resolution,
            posted.get("fingerprint").unwrap_or_default(),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(e) if e.downcast_ref::<StaleReview>().is_some() => {
            flash::set(&session, flash::Level::Warning, STALE).await;
            return Redirect::to(&review_url(stage_id, &overwrite)).into_response();
        }
        Err(e) => return service_error(&e, "publish the stage"),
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
    item_id: Uuid,
    before: Option<Uuid>,
    after: Option<Uuid>,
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
                item_id: i.item_id,
                before: i.live_revision_before,
                after: i.live_revision_after,
                title: i.title.clone(),
                change: i.change,
                live_url: (!deleted).then(|| format!("/item/{}", i.item_id)),
                compare_url: match (i.live_revision_before, i.live_revision_after) {
                    (Some(before), Some(after)) => Some(format!(
                        "/item/{}/revisions/compare?from={before}&to={after}",
                        i.item_id
                    )),
                    _ => None,
                },
            }
        })
        .collect();
    let stage_exists = matches!(Stage::find_by_id(state.db(), stage_id).await, Ok(Some(_)));
    let mut context = tera::Context::new();
    context.insert("path", &format!("{BASE}/{stage_id}"));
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
    let (user, viewer) = match editor(&state, &session).await {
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
    let form_html = match admin_form::render(&state, &session, &user, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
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
    let (user, viewer) = match editor(&state, &session).await {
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
    if let Err(e) = state.stage().discard_entry(stage_id, &key, &viewer).await {
        return service_error(&e, "discard the entry");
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
            "/admin/content/stages/{stage}/compare/{key}",
            get(compare_page),
        )
        .route(
            "/admin/content/stages/{stage}/discard/{key}",
            get(discard_form).post(discard_submit),
        )
}
