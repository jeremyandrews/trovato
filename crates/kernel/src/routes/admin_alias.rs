//! Admin routes for URL alias management. Every form here goes through
//! `FormService` (`admin_form`): the add and edit form, the list's filter and
//! sort, and each row's Delete button.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Serialize;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::{CreateUrlAlias, UpdateUrlAlias, UrlAlias, User};
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_list::{self, ListQuery, PER_PAGE};
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

/// The add and edit form.
const ALIAS_FORM_ID: &str = "url_alias_form";

/// The alias listing's sortable columns: key and SQL.
const ALIAS_SORTS: &[(&str, &str)] = &[
    ("alias", "lower(alias)"),
    ("source", "lower(source)"),
    ("language", "language"),
    ("created", "created"),
];

// =============================================================================
// Forms
// =============================================================================

/// The add and edit form, holding `values` (source, alias, language).
fn alias_form(action: &str, editing: bool, values: [&str; 3]) -> crate::form::Form {
    let language = if values[2].is_empty() { "en" } else { values[2] };
    let plain = |e: FormElement| {
        e.attribute("spellcheck", "false")
            .attribute("autocapitalize", "none")
            .attribute("size", "30")
    };
    crate::form::Form::new(ALIAS_FORM_ID)
        .action(action)
        .element(
            "source",
            plain(FormElement::textfield())
                .title("Source path")
                .description("The internal path (e.g., /item/uuid)")
                .default_value(values[0].to_string())
                .required()
                .weight(0),
        )
        .element(
            "alias",
            plain(FormElement::textfield())
                .title("Alias path")
                .description("The human-readable URL (e.g., /about-us)")
                .default_value(values[1].to_string())
                .required()
                .weight(1),
        )
        .element(
            "language",
            plain(FormElement::textfield())
                .title("Language")
                .description("Language code for this alias (e.g., en, es, fr)")
                .default_value(language.to_string())
                .attribute("size", "10")
                .weight(2),
        )
        .element(
            "op",
            FormElement::submit(if editing { "Save changes" } else { "Create alias" }).weight(10),
        )
}

/// Draw the add or edit page with `values` and `errors`.
async fn render_alias_form(
    state: &AppState,
    session: &Session,
    user: &User,
    id: Option<uuid::Uuid>,
    values: [&str; 3],
    errors: &[ValidationError],
) -> Response {
    let action = match id {
        Some(id) => format!("/admin/structure/aliases/{id}/edit"),
        None => "/admin/structure/aliases/add".to_string(),
    };
    let form = match admin_form::render(
        state,
        session,
        user,
        alias_form(&action, id.is_some(), values),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("form", &form);
    context.insert("editing", &id.is_some());
    context.insert("alias", values[1]);
    context.insert("path", &action);
    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/alias-form.html",
        context,
    )
    .await
}

/// The submitted source, alias and language, with the problems the built-in
/// checks find (a required field left empty).
fn read_alias(posted: &PostedForm) -> ([String; 3], Vec<ValidationError>) {
    let get = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
    let values = [get("source"), get("alias"), get("language")];
    let mut errors = Vec::new();
    if values[0].is_empty() {
        errors.push(ValidationError::field("source", "Source path is required."));
    }
    if values[1].is_empty() {
        errors.push(ValidationError::field("alias", "Alias path is required."));
    }
    (values, errors)
}

/// Check and save a submission of the add (`id` none) or edit form.
async fn save_alias(
    state: AppState,
    session: Session,
    posted: PostedForm,
    id: Option<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let (values, errors) = read_alias(&posted);
    match admin_form::check(&state, &session, &user, &posted, ALIAS_FORM_ID, errors).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let shown = [values[0].as_str(), values[1].as_str(), values[2].as_str()];
            return render_alias_form(&state, &session, &user, id, shown, &errors).await;
        }
        Err(Err(response)) => return response,
    }
    let [source, alias, language] = values;
    let language = (!language.is_empty()).then_some(language);
    match id {
        None => {
            let input = CreateUrlAlias {
                source,
                alias,
                language,
                stage_id: Some(crate::models::stage::LIVE_STAGE_ID),
            };
            match state.aliases().create(input).await {
                Ok(_) => Redirect::to("/admin/structure/aliases").into_response(),
                Err(e) => {
                    tracing::error!(error = %e, "failed to create url alias");
                    render_server_error("Failed to create URL alias. The alias may already exist.")
                }
            }
        }
        Some(alias_id) => {
            let input = UpdateUrlAlias {
                source: Some(source),
                alias: Some(alias),
                language,
                stage_id: None,
            };
            match state.aliases().update(alias_id, input).await {
                Ok(Some(_)) => Redirect::to("/admin/structure/aliases").into_response(),
                Ok(None) => render_not_found(),
                Err(e) => {
                    tracing::error!(error = %e, "failed to update url alias");
                    render_server_error("Failed to update URL alias.")
                }
            }
        }
    }
}

/// Alias display struct for templates.
#[derive(Debug, Serialize)]
struct AliasDisplay {
    id: uuid::Uuid,
    source: String,
    alias: String,
    language: String,
    created_display: String,
}

// =============================================================================
// Handlers
// =============================================================================

/// List all URL aliases.
///
/// GET /admin/structure/aliases
async fn list_aliases(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let query = ListQuery::from_params(&params);
    let sort = query.sort(ALIAS_SORTS, ("created", true));
    let like = query.like();

    let (aliases, total) = match UrlAlias::admin_page(
        state.db(),
        like.as_deref(),
        &sort.order_by(),
        PER_PAGE,
        query.offset(),
    )
    .await
    {
        Ok(page) => page,
        Err(e) => {
            tracing::error!(error = %e, "failed to list url aliases");
            return render_server_error("Failed to load URL aliases.");
        }
    };

    // Convert to display structs with formatted dates
    let aliases_display: Vec<AliasDisplay> = aliases
        .into_iter()
        .map(|a| AliasDisplay {
            id: a.id,
            source: a.source,
            alias: a.alias,
            language: a.language,
            created_display: chrono::DateTime::from_timestamp(a.created, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "Unknown".to_string()),
        })
        .collect();

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    let rows = aliases_display
        .iter()
        .map(|a| {
            RowForm::delete(
                format!("/admin/structure/aliases/{}/delete", a.id),
                text.text("Delete {name}", &[("name", &a.alias)]),
                text.text("Are you sure you want to delete this alias?", &[]),
            )
        })
        .collect();
    let row_forms = match admin_form::row_forms(&state, &session, &user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let view = query.view(total, aliases_display.len(), Some(&sort));
    let list_forms = match admin_list::forms(
        &state,
        &session,
        &user,
        &view,
        "/admin/structure/aliases",
        &text.text("Filter URL aliases", &[]),
        vec![admin_list::text_filter("Alias or source contains", &view.q)],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("list", &view);
    context.insert("list_forms", &list_forms);
    context.insert("aliases", &aliases_display);
    context.insert("row_forms", &row_forms);
    context.insert("path", "/admin/structure/aliases");

    render_admin_template(&state, &viewer, "admin/aliases.html", context).await
}

/// Add URL alias form.
///
/// GET /admin/structure/aliases/add
async fn add_alias_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_alias_form(&state, &session, &user, None, ["", "", ""], &[]).await
}

/// Add URL alias submit.
///
/// POST /admin/structure/aliases/add
async fn add_alias_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    save_alias(state, session, PostedForm(pairs), None).await
}

/// Edit URL alias form.
///
/// GET /admin/structure/aliases/{id}/edit
async fn edit_alias_form(
    State(state): State<AppState>,
    session: Session,
    Path(alias_id): Path<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let alias = match UrlAlias::find_by_id(state.db(), alias_id).await {
        Ok(Some(alias)) => alias,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to load url alias");
            return render_server_error("Failed to load URL alias.");
        }
    };
    render_alias_form(
        &state,
        &session,
        &user,
        Some(alias_id),
        [&alias.source, &alias.alias, &alias.language],
        &[],
    )
    .await
}

/// Edit URL alias submit.
///
/// POST /admin/structure/aliases/{id}/edit
async fn edit_alias_submit(
    State(state): State<AppState>,
    session: Session,
    Path(alias_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    save_alias(state, session, PostedForm(pairs), Some(alias_id)).await
}

/// Delete URL alias.
///
/// POST /admin/structure/aliases/{id}/delete
async fn delete_alias(
    State(state): State<AppState>,
    session: Session,
    Path(alias_id): Path<uuid::Uuid>,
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

    match state.aliases().delete(alias_id).await {
        Ok(true) => {
            tracing::info!(alias_id = %alias_id, "url alias deleted");
            Redirect::to("/admin/structure/aliases").into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete url alias");
            render_server_error("Failed to delete URL alias.")
        }
    }
}

// =============================================================================
// Router
// =============================================================================

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/structure/aliases", get(list_aliases))
        .route("/admin/structure/aliases/add", get(add_alias_form))
        .route("/admin/structure/aliases/add", post(add_alias_submit))
        .route("/admin/structure/aliases/{id}/edit", get(edit_alias_form))
        .route(
            "/admin/structure/aliases/{id}/edit",
            post(edit_alias_submit),
        )
        .route("/admin/structure/aliases/{id}/delete", post(delete_alias))
}
