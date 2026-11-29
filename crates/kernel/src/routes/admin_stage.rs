//! Admin routes for editorial stage management.
//!
//! A stage is two rows: a `category_tag` in the `stages` category carrying label,
//! description and weight, and a `stage_config` row carrying machine name,
//! visibility and the default flag. Until these routes existed the only way to
//! write either was `trovato config import`, which `KNOWN-ISSUES.md` and
//! `ROADMAP.md` both listed as a thing to fix before 1.0.
//!
//! ## What the form offers, and what it does not
//!
//! Machine name, label, description, visibility, default, weight. That is what the
//! schema models, and the form does not widen it.
//!
//! In particular there is **no workflow membership field**. Which moves between
//! stages are allowed is the `workflow.editorial` site configuration variable
//! (`models/workflow.rs`), managed by `config import`, which validates it; a
//! stage does not belong to a workflow, a transition names two stages. See
//! `docs/design/stage-workflow.md`.
//!
//! ## The guard rails, and where they live
//!
//! Every rule is on the model ([`Stage::update`], [`Stage::delete`]) rather than in
//! these handlers, so `config import` and any future caller are held to the same
//! ones. The form's job is to say what happened in a sentence rather than a
//! constraint violation.
//!
//! Every form here goes through `FormService` (`admin_form`): the add and
//! edit form and each row's Delete button.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::stage::{LIVE_STAGE_ID, Stage, StageVisibility, UpdateStage};
use crate::models::{CreateStage, StageReferences, User};
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_nav::AdminText;
use super::helpers::{
    MACHINE_NAME_ERROR, is_valid_machine_name, render_admin_template, render_not_found,
    render_server_error, require_permission,
};

/// The add and edit form.
const STAGE_FORM_ID: &str = "stage_form";

/// The visibility values a stage may take, for the select.
const VISIBILITIES: [(&str, &str); 3] = [
    (
        "internal",
        "Internal — visible to editors with stage access",
    ),
    ("public", "Public — visible to every visitor"),
    (
        "accessible",
        "Accessible — reachable by direct URL, absent from listings",
    ),
];

// =============================================================================
// Form values
// =============================================================================

/// What the add and edit form holds, as typed.
#[derive(Debug, Clone)]
struct StageValues {
    machine_name: String,
    label: String,
    description: String,
    visibility: String,
    is_default: bool,
    weight: String,
}

impl StageValues {
    /// A new stage's values.
    fn blank() -> Self {
        Self {
            machine_name: String::new(),
            label: String::new(),
            description: String::new(),
            visibility: "internal".to_string(),
            is_default: false,
            weight: "0".to_string(),
        }
    }

    /// A stored stage's values.
    fn of(stage: &Stage) -> Self {
        Self {
            machine_name: stage.machine_name.clone(),
            label: stage.label.clone(),
            description: stage.description.clone().unwrap_or_default(),
            visibility: stage.visibility.as_str().to_string(),
            is_default: stage.is_default,
            weight: stage.weight.to_string(),
        }
    }

    /// The submitted values.
    fn read(posted: &PostedForm) -> Self {
        let get = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            machine_name: get("machine_name").trim().to_string(),
            label: get("label"),
            description: get("description"),
            visibility: get("visibility"),
            is_default: posted.contains("is_default"),
            weight: get("weight").trim().to_string(),
        }
    }

    /// The weight typed, `None` when left blank.
    fn weight(&self) -> Option<i16> {
        self.weight.parse().ok()
    }

    /// The description typed, `None` when blank.
    fn description(&self) -> Option<String> {
        let description = self.description.trim();
        (!description.is_empty()).then(|| description.to_string())
    }
}

/// The checks both submit paths share.
fn validate(values: &StageValues) -> Vec<ValidationError> {
    let mut errors = Vec::new();

    if values.machine_name.is_empty() {
        errors.push(ValidationError::field(
            "machine_name",
            "Machine name is required.",
        ));
    } else if !is_valid_machine_name(&values.machine_name) {
        errors.push(ValidationError::field("machine_name", MACHINE_NAME_ERROR));
    }
    if values.label.trim().is_empty() {
        errors.push(ValidationError::field("label", "Label is required."));
    }
    if values.visibility.parse::<StageVisibility>().is_err() {
        errors.push(ValidationError::field(
            "visibility",
            "Visibility must be internal, public or accessible.",
        ));
    }
    if !values.weight.is_empty() && values.weight().is_none() {
        errors.push(ValidationError::field(
            "weight",
            "Weight must be a whole number.",
        ));
    }

    errors
}

/// The add and edit form at `action`, holding `values`. `live` adds the
/// Live stage's warning, written through `text`.
fn stage_form(
    action: &str,
    editing: bool,
    live: bool,
    values: &StageValues,
    text: &AdminText,
) -> crate::form::Form {
    let plain = |e: FormElement| {
        e.attribute("spellcheck", "false")
            .attribute("autocapitalize", "none")
    };
    let mut form = crate::form::Form::new(STAGE_FORM_ID).action(action);
    if live {
        form = form.element(
            "live_note",
            FormElement::markup(format!(
                r#"<p class="description">{}</p>"#,
                text.html(
                    "This is the Live stage. Its visibility cannot be changed: published content is resolved through the one public stage, so making this one internal would take the site's published content off the site.",
                    &[],
                )
            ))
            .weight(-10),
        );
    }
    form.element(
        "machine_name",
        plain(FormElement::textfield())
            .title("Machine name")
            .description("Lowercase letters, numbers and underscores, starting with a letter. This is what config files and workflow definitions refer to the stage by.")
            .default_value(values.machine_name.clone())
            .attribute("size", "20")
            .required()
            .weight(0),
    )
    .element(
        "label",
        FormElement::textfield()
            .title("Label")
            .default_value(values.label.clone())
            .attribute("size", "30")
            .required()
            .weight(1),
    )
    .element(
        "description",
        FormElement::textfield()
            .title("Description")
            .description("Optional. Shown to editors in the stage listing.")
            .default_value(values.description.clone())
            .weight(2),
    )
    .element(
        "visibility",
        FormElement::select(
            VISIBILITIES
                .iter()
                .map(|(value, label)| ((*value).to_string(), (*label).to_string()))
                .collect(),
        )
        .title("Visibility")
        .description("Only one stage can be public, and it is the Live stage.")
        .default_value(values.visibility.clone())
        .required()
        .weight(3),
    )
    .element(
        "is_default",
        FormElement::checkbox()
            .title("Default stage for new content")
            .description("Exactly one stage is the default. Checking this here clears it on whichever stage holds it now. It cannot be cleared without giving it to another stage: new content has to land somewhere.")
            .default_value(values.is_default)
            .weight(4),
    )
    .element(
        "weight",
        FormElement::input("number")
            .title("Weight")
            .description("Lower sorts first in the listing.")
            .default_value(values.weight.clone())
            .attribute("step", "1")
            .weight(5),
    )
    .element(
        "op",
        FormElement::submit(if editing {
            "Save changes"
        } else {
            "Create stage"
        })
        .weight(10),
    )
}

// =============================================================================
// Display structs
// =============================================================================

/// One stage in the listing.
#[derive(Debug, Serialize)]
struct StageRow {
    id: Uuid,
    machine_name: String,
    label: String,
    description: Option<String>,
    visibility: String,
    is_default: bool,
    weight: i16,
    /// Whether this is the Live stage, which cannot be deleted or demoted.
    is_live: bool,
    /// What references it, so a delete refusal can be predicted rather than
    /// discovered.
    references: StageReferences,
    /// A rendering of `references` for the confirmation text.
    references_summary: String,
    /// Whether delete is offered at all.
    deletable: bool,
    /// The Delete button, drawn by the form templates; empty when
    /// `deletable` is false.
    delete_form: String,
}

// =============================================================================
// Handlers
// =============================================================================

/// List stages.
///
/// GET /admin/structure/stages
async fn list_stages(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let stages = match Stage::list_all(state.db()).await {
        Ok(stages) => stages,
        Err(e) => {
            tracing::error!(error = %e, "failed to list stages");
            return render_server_error("Failed to load stages.");
        }
    };

    let mut rows = Vec::with_capacity(stages.len());
    for stage in stages {
        let references = match Stage::reference_counts(state.db(), stage.id).await {
            Ok(references) => references,
            Err(e) => {
                tracing::error!(error = %e, stage = %stage.machine_name, "failed to count stage references");
                return render_server_error("Failed to count what references a stage.");
            }
        };
        let is_live = stage.id == LIVE_STAGE_ID;
        rows.push(StageRow {
            id: stage.id,
            machine_name: stage.machine_name,
            label: stage.label,
            description: stage.description,
            visibility: stage.visibility.as_str().to_string(),
            is_default: stage.is_default,
            weight: stage.weight,
            is_live,
            references_summary: references.describe(),
            // Live, the default and the public stage are refused by the model.
            // Content is refused too, but that is worth showing rather than
            // hiding, so the button stays and the confirmation says what holds it.
            deletable: !is_live && !stage.is_default && stage.visibility != StageVisibility::Public,
            references,
            delete_form: String::new(),
        });
    }

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let text = AdminText::for_page(&state, &viewer, "/admin/").await;
    let buttons = rows
        .iter()
        .filter(|row| row.deletable)
        .map(|row| {
            let r = &row.references;
            let question = if r.items > 0 || r.url_aliases > 0 || r.menu_links > 0 || r.tiles > 0
            {
                text.text(
                    "This stage is still used by {uses}. Deleting it will be refused until that content is moved. Try anyway?",
                    &[("uses", &row.references_summary)],
                )
            } else {
                text.text("Delete the {name} stage?", &[("name", &row.label)])
            };
            RowForm::delete(
                format!("/admin/structure/stages/{}/delete", row.id),
                text.text("Delete {name}", &[("name", &row.label)]),
                question,
            )
        })
        .collect();
    let buttons = match admin_form::row_forms(&state, &session, &user, buttons).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    for (row, button) in rows.iter_mut().filter(|row| row.deletable).zip(buttons) {
        row.delete_form = button;
    }

    let mut context = tera::Context::new();
    context.insert("stages", &rows);
    context.insert("path", "/admin/structure/stages");

    render_admin_template(&state, &viewer, "admin/stages.html", context).await
}

/// Draw the add (`stage_id` none) or edit page with `values` and `errors`.
async fn render_form(
    state: &AppState,
    session: &Session,
    user: &User,
    stage_id: Option<Uuid>,
    values: &StageValues,
    errors: &[ValidationError],
) -> Response {
    let action = match stage_id {
        Some(id) => format!("/admin/structure/stages/{id}/edit"),
        None => "/admin/structure/stages/add".to_string(),
    };
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let text = AdminText::for_page(state, &viewer, "/admin/").await;
    let form = stage_form(
        &action,
        stage_id.is_some(),
        stage_id == Some(LIVE_STAGE_ID),
        values,
        &text,
    );
    let form = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("form", &form);
    context.insert("editing", &stage_id.is_some());
    context.insert("label", &values.label);
    context.insert("path", &action);

    render_admin_template(state, &viewer, "admin/stage-form.html", context).await
}

/// A message with `{placeholders}` filled, translated for the viewer, as a
/// problem with the form (`field` none) or with one field.
async fn translated(
    state: &AppState,
    session: &Session,
    field: Option<&str>,
    source: &str,
    args: &[(&str, &str)],
) -> ValidationError {
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let message = AdminText::for_page(state, &viewer, "/admin/")
        .await
        .text(source, args);
    match field {
        Some(field) => ValidationError::field(field, message),
        None => ValidationError::form(message),
    }
}

/// Add-stage form.
///
/// GET /admin/structure/stages/add
async fn add_stage_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_form(&state, &session, &user, None, &StageValues::blank(), &[]).await
}

/// The refusal of a machine name another stage already has.
async fn already_exists(
    state: &AppState,
    session: &Session,
    machine_name: &str,
) -> ValidationError {
    translated(
        state,
        session,
        Some("machine_name"),
        "A stage named '{name}' already exists.",
        &[("name", machine_name)],
    )
    .await
}

/// Add-stage submit.
///
/// POST /admin/structure/stages/add
async fn add_stage_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let values = StageValues::read(&posted);
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        STAGE_FORM_ID,
        validate(&values),
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_form(&state, &session, &user, None, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }

    let mut errors = Vec::new();
    let machine_name = values.machine_name.clone();
    match Stage::find_by_machine_name(state.db(), &machine_name).await {
        Ok(Some(_)) => errors.push(already_exists(&state, &session, &machine_name).await),
        Ok(None) => {}
        Err(e) => {
            tracing::error!(error = %e, "failed to check for an existing stage");
            errors.push(ValidationError::form(
                "Failed to check for an existing stage.",
            ));
        }
    }

    // A second public stage cannot exist: the partial unique index on
    // `visibility = 'public'` says so, and the render layer resolves published
    // content through the one that does.
    if errors.is_empty() && values.visibility == "public" {
        errors.push(ValidationError::field(
            "visibility",
            "Only one stage can be public, and it is the Live stage. Use internal or accessible.",
        ));
    }

    if !errors.is_empty() {
        return render_form(&state, &session, &user, None, &values, &errors).await;
    }

    let input = CreateStage {
        label: values.label.trim().to_string(),
        machine_name,
        description: values.description(),
        visibility: Some(values.visibility.clone()),
        is_default: Some(values.is_default),
        weight: Some(values.weight().unwrap_or(0)),
    };

    // A new default has to displace the old one, and only `Stage::update` knows
    // how to do that atomically, so create first and then set the flag.
    let wants_default = values.is_default;
    let created = match state
        .stage()
        .create_stage(CreateStage {
            is_default: Some(false),
            ..input
        })
        .await
    {
        Ok(stage) => stage,
        Err(e) => {
            tracing::error!(error = %e, "failed to create stage");
            let error = translated(
                &state,
                &session,
                None,
                "Failed to create the stage: {error}",
                &[("error", &e.to_string())],
            )
            .await;
            return render_form(&state, &session, &user, None, &values, &[error]).await;
        }
    };

    if wants_default
        && let Err(e) = state
            .stage()
            .update_stage(
                created.id,
                UpdateStage {
                    is_default: Some(true),
                    ..UpdateStage::default()
                },
            )
            .await
    {
        tracing::error!(error = %e, "failed to make the new stage default");
        let error = translated(
            &state,
            &session,
            None,
            "The stage was created, but making it the default failed: {error}",
            &[("error", &e.to_string())],
        )
        .await;
        return render_form(&state, &session, &user, Some(created.id), &values, &[error]).await;
    }

    tracing::info!(stage = %created.machine_name, "stage created");
    Redirect::to("/admin/structure/stages").into_response()
}

/// Edit-stage form.
///
/// GET /admin/structure/stages/{id}/edit
async fn edit_stage_form(
    State(state): State<AppState>,
    session: Session,
    Path(stage_id): Path<Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let stage = match Stage::find_by_id(state.db(), stage_id).await {
        Ok(Some(stage)) => stage,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to load stage");
            return render_server_error("Failed to load the stage.");
        }
    };

    render_form(
        &state,
        &session,
        &user,
        Some(stage_id),
        &StageValues::of(&stage),
        &[],
    )
    .await
}

/// Edit-stage submit.
///
/// POST /admin/structure/stages/{id}/edit
async fn edit_stage_submit(
    State(state): State<AppState>,
    session: Session,
    Path(stage_id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let values = StageValues::read(&posted);
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        STAGE_FORM_ID,
        validate(&values),
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_form(&state, &session, &user, Some(stage_id), &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }

    let Ok(Some(existing)) = Stage::find_by_id(state.db(), stage_id).await else {
        return render_not_found();
    };

    let mut errors = Vec::new();
    let machine_name = values.machine_name.clone();

    if machine_name != existing.machine_name {
        match Stage::find_by_machine_name(state.db(), &machine_name).await {
            Ok(Some(_)) => errors.push(already_exists(&state, &session, &machine_name).await),
            Ok(None) => {}
            Err(e) => {
                tracing::error!(error = %e, "failed to check for an existing stage");
                errors.push(ValidationError::form(
                    "Failed to check for an existing stage.",
                ));
            }
        }
    }

    // Promoting a second stage to public is refused for the same reason a second
    // public stage cannot be created.
    if errors.is_empty()
        && values.visibility == "public"
        && existing.visibility != StageVisibility::Public
    {
        errors.push(ValidationError::field(
            "visibility",
            "Only one stage can be public, and the Live stage already is. Use internal or \
             accessible.",
        ));
    }

    if !errors.is_empty() {
        return render_form(&state, &session, &user, Some(stage_id), &values, &errors).await;
    }

    let input = UpdateStage {
        label: Some(values.label.trim().to_string()),
        machine_name: Some(machine_name),
        description: Some(values.description()),
        visibility: Some(values.visibility.clone()),
        is_default: Some(values.is_default),
        weight: Some(values.weight().unwrap_or(existing.weight)),
    };

    match state.stage().update_stage(stage_id, input).await {
        Ok(Some(_)) => {
            tracing::info!(stage_id = %stage_id, "stage updated");
            Redirect::to("/admin/structure/stages").into_response()
        }
        Ok(None) => render_not_found(),
        Err(e) => {
            // The model's refusals are the interesting messages here (the Live
            // stage staying public, the last default staying set), so they are
            // shown rather than flattened into "failed to save".
            tracing::info!(error = %e, stage_id = %stage_id, "stage update refused");
            render_form(
                &state,
                &session,
                &user,
                Some(stage_id),
                &values,
                &[ValidationError::form(e.to_string())],
            )
            .await
        }
    }
}

/// Delete a stage.
///
/// POST /admin/structure/stages/{id}/delete
async fn delete_stage(
    State(state): State<AppState>,
    session: Session,
    Path(stage_id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    match state.stage().delete_stage(stage_id).await {
        Ok(true) => {
            tracing::info!(stage_id = %stage_id, "stage deleted");
            Redirect::to("/admin/structure/stages").into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            // Every refusal here is a sentence the operator needs: which stage
            // cannot go, or how much content is in the way.
            tracing::info!(error = %e, stage_id = %stage_id, "stage delete refused");
            (
                axum::http::StatusCode::CONFLICT,
                axum::response::Html(format!(
                    "<h1>Stage not deleted</h1><p>{}</p>\
                     <p><a href=\"/admin/structure/stages\">Back to stages</a></p>",
                    super::helpers::html_escape(&e.to_string())
                )),
            )
                .into_response()
        }
    }
}

// =============================================================================
// Router
// =============================================================================

/// Stage administration routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/structure/stages", get(list_stages))
        .route("/admin/structure/stages/add", get(add_stage_form))
        .route("/admin/structure/stages/add", post(add_stage_submit))
        .route("/admin/structure/stages/{id}/edit", get(edit_stage_form))
        .route("/admin/structure/stages/{id}/edit", post(edit_stage_submit))
        .route("/admin/structure/stages/{id}/delete", post(delete_stage))
}
