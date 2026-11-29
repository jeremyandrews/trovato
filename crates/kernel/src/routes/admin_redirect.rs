//! Admin routes for URL redirect management (B164).
//!
//! Registered only while `trovato_redirects` is enabled; see
//! [`super::gated_plugin_routes`]. Every form here goes through
//! `FormService` (`admin_form`): the add and edit form and each row's Delete
//! button.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::error::AppError;
use crate::form::{FormElement, ValidationError};
use crate::models::User;
use crate::pagination::{Page, PageParams};
use crate::services::redirect::Redirect as RedirectModel;
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_csrf_header,
    require_permission, require_permission_json,
};

/// The add and edit form.
const REDIRECT_FORM_ID: &str = "redirect_form";

/// The redirect status choices: code and English label, translated by the
/// select template.
const STATUS_OPTIONS: &[(&str, &str)] = &[
    ("301", "301 Moved Permanently"),
    ("302", "302 Found"),
    ("303", "303 See Other"),
    ("307", "307 Temporary Redirect"),
    ("308", "308 Permanent Redirect"),
];

/// Default page size of the redirect JSON list.
const LIST_DEFAULT: i64 = 50;

/// Largest page size of the redirect JSON list.
const LIST_MAX: i64 = 500;

// =============================================================================
// Forms
// =============================================================================

/// What the add and edit form holds: source, destination, status code and
/// language, as typed.
#[derive(Debug, Clone, Default)]
struct RedirectValues {
    source: String,
    destination: String,
    status_code: String,
    language: String,
}

impl RedirectValues {
    /// The values a stored redirect has.
    fn of(redirect: &RedirectModel) -> Self {
        Self {
            source: redirect.source.clone(),
            destination: redirect.destination.clone(),
            status_code: redirect.status_code.to_string(),
            language: redirect.language.clone(),
        }
    }

    /// The submitted values, with the problems the built-in checks find (a
    /// required field left empty, a status that is not one of the choices).
    fn read(posted: &PostedForm) -> (Self, Vec<ValidationError>) {
        let get = |name: &str| posted.get(name).unwrap_or_default().trim().to_string();
        let values = Self {
            source: get("source"),
            destination: get("destination"),
            status_code: get("status_code"),
            language: get("language"),
        };
        let mut errors = Vec::new();
        if values.source.is_empty() {
            errors.push(ValidationError::field("source", "Source path is required."));
        }
        if values.destination.is_empty() {
            errors.push(ValidationError::field(
                "destination",
                "Destination is required.",
            ));
        }
        if !STATUS_OPTIONS
            .iter()
            .any(|(code, _)| *code == values.status_code)
        {
            errors.push(ValidationError::field(
                "status_code",
                "Choose a redirect type.",
            ));
        }
        (values, errors)
    }
}

/// The add and edit form at `action`, holding `values`. Descriptions with an
/// example in them arrive translated through `text`.
fn redirect_form(
    action: &str,
    editing: bool,
    values: &RedirectValues,
    text: &super::admin_nav::AdminText,
) -> crate::form::Form {
    let plain = |e: FormElement| {
        e.attribute("spellcheck", "false")
            .attribute("autocapitalize", "none")
    };
    let status = if values.status_code.is_empty() {
        "301"
    } else {
        values.status_code.as_str()
    };
    crate::form::Form::new(REDIRECT_FORM_ID)
        .action(action)
        .element(
            "source",
            plain(FormElement::textfield())
                .title("Source path")
                .description(text.text(
                    "The old path to redirect from, with an optional query string, for example {example}. A source with a query matches only a request with that query; a source with no query matches any query. Parameter order and percent-encoding are normalized, so the source is shown back as it is stored.",
                    &[("example", "/article.php?sid=123")],
                ))
                .default_value(values.source.clone())
                .attribute("size", "30")
                .required()
                .weight(0),
        )
        .element(
            "destination",
            plain(FormElement::textfield())
                .title("Destination")
                .description(text.text(
                    "A path on this site, such as {example}, or an http or https address.",
                    &[("example", "/blog/the-new-page")],
                ))
                .default_value(values.destination.clone())
                .required()
                .weight(1),
        )
        .element(
            "status_code",
            FormElement::select(
                STATUS_OPTIONS
                    .iter()
                    .map(|(code, label)| ((*code).to_string(), (*label).to_string()))
                    .collect(),
            )
            .title("Redirect type")
            .default_value(status.to_string())
            .required()
            .weight(2),
        )
        .element(
            "language",
            plain(FormElement::textfield())
                .title("Language")
                .description(text.text(
                    "A language code, such as {example}. Leave blank to match every language.",
                    &[("example", "en")],
                ))
                .default_value(values.language.clone())
                .attribute("size", "10")
                .weight(3),
        )
        .element(
            "op",
            FormElement::submit(if editing {
                "Save changes"
            } else {
                "Create redirect"
            })
            .weight(10),
        )
}

/// Draw the add (`id` none) or edit page with `values` and `errors`.
async fn render_redirect_form(
    state: &AppState,
    session: &Session,
    user: &User,
    id: Option<uuid::Uuid>,
    values: &RedirectValues,
    errors: &[ValidationError],
) -> Response {
    let action = match id {
        Some(id) => format!("/admin/config/redirects/{id}/edit"),
        None => "/admin/config/redirects/add".to_string(),
    };
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;
    let form = match admin_form::render(
        state,
        session,
        user,
        redirect_form(&action, id.is_some(), values, &text),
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
    context.insert("path", &action);
    render_admin_template(state, &viewer, "admin/redirect-form.html", context).await
}

/// Check and save a submission of the add (`id` none) or edit form.
async fn save_redirect(
    state: AppState,
    session: Session,
    posted: PostedForm,
    id: Option<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer redirects").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let (values, errors) = RedirectValues::read(&posted);
    match admin_form::check(&state, &session, &user, &posted, REDIRECT_FORM_ID, errors).await {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_redirect_form(&state, &session, &user, id, &values, &errors).await;
        }
        Err(Err(response)) => return response,
    }
    // One of STATUS_OPTIONS, checked above.
    let status_code: i16 = values.status_code.parse().unwrap_or(301);
    match id {
        None => match state
            .redirects()
            .create(
                &values.source,
                &values.destination,
                status_code,
                &values.language,
            )
            .await
        {
            Ok(_) => Redirect::to("/admin/config/redirects").into_response(),
            Err(e) => {
                tracing::error!(error = %e, "failed to create redirect");
                render_server_error(&format!("Failed to create redirect: {e}"))
            }
        },
        Some(redirect_id) => match state
            .redirects()
            .update(
                redirect_id,
                &values.source,
                &values.destination,
                status_code,
                &values.language,
            )
            .await
        {
            Ok(Some(_)) => Redirect::to("/admin/config/redirects").into_response(),
            Ok(None) => render_not_found(),
            Err(e) => {
                tracing::error!(error = %e, "failed to update redirect");
                render_server_error(&format!("Failed to update redirect: {e}"))
            }
        },
    }
}

/// Redirect display struct for templates.
#[derive(Debug, Serialize)]
struct RedirectDisplay {
    id: uuid::Uuid,
    source: String,
    destination: String,
    status_code: i16,
    language: String,
    created_display: String,
}

// =============================================================================
// Handlers
// =============================================================================

/// List all redirects.
///
/// GET /admin/config/redirects
async fn list_redirects(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, "view redirects").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let page: i64 = params
        .get("page")
        .and_then(|p| p.parse().ok())
        .unwrap_or(1)
        .max(1);
    let per_page: i64 = 50;
    let offset = (page - 1) * per_page;

    let redirects = match RedirectModel::list_all(state.db(), per_page, offset).await {
        Ok(redirects) => redirects,
        Err(e) => {
            tracing::error!(error = %e, "failed to list redirects");
            return render_server_error("Failed to load redirects.");
        }
    };

    let total = RedirectModel::count_all(state.db()).await.unwrap_or(0);
    let total_pages = (total as f64 / per_page as f64).ceil() as i64;

    let redirects_display: Vec<RedirectDisplay> = redirects
        .into_iter()
        .map(|r| RedirectDisplay {
            id: r.id,
            source: r.source,
            destination: r.destination,
            status_code: r.status_code,
            language: r.language,
            created_display: chrono::DateTime::from_timestamp(r.created, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "Unknown".to_string()),
        })
        .collect();

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    let rows = redirects_display
        .iter()
        .map(|r| {
            RowForm::delete(
                format!("/admin/config/redirects/{}/delete", r.id),
                text.text(
                    "Delete the redirect from {source}",
                    &[("source", &r.source)],
                ),
                text.text(
                    "Delete the redirect from {source}?",
                    &[("source", &r.source)],
                ),
            )
        })
        .collect();
    let row_forms = match admin_form::row_forms(&state, &session, &user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("redirects", &redirects_display);
    context.insert("row_forms", &row_forms);
    context.insert("total", &total);
    context.insert("page", &page);
    context.insert("total_pages", &total_pages);
    context.insert("path", "/admin/config/redirects");

    render_admin_template(&state, &viewer, "admin/redirects.html", context).await
}

/// Add redirect form.
///
/// GET /admin/config/redirects/add
async fn add_redirect_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer redirects").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_redirect_form(
        &state,
        &session,
        &user,
        None,
        &RedirectValues::default(),
        &[],
    )
    .await
}

/// Add redirect submit.
///
/// POST /admin/config/redirects/add
async fn add_redirect_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    save_redirect(state, session, PostedForm(pairs), None).await
}

/// Edit redirect form.
///
/// GET /admin/config/redirects/{id}/edit
async fn edit_redirect_form(
    State(state): State<AppState>,
    session: Session,
    Path(redirect_id): Path<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer redirects").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let redirect = match RedirectModel::find_by_id(state.db(), redirect_id).await {
        Ok(Some(redirect)) => redirect,
        Ok(None) => return render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to load redirect");
            return render_server_error("Failed to load redirect.");
        }
    };
    render_redirect_form(
        &state,
        &session,
        &user,
        Some(redirect_id),
        &RedirectValues::of(&redirect),
        &[],
    )
    .await
}

/// Edit redirect submit.
///
/// POST /admin/config/redirects/{id}/edit
async fn edit_redirect_submit(
    State(state): State<AppState>,
    session: Session,
    Path(redirect_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    save_redirect(state, session, PostedForm(pairs), Some(redirect_id)).await
}

/// Delete redirect.
///
/// POST /admin/config/redirects/{id}/delete
async fn delete_redirect(
    State(state): State<AppState>,
    session: Session,
    Path(redirect_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer redirects").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    match state.redirects().delete(redirect_id).await {
        Ok(true) => {
            tracing::info!(redirect_id = %redirect_id, "redirect deleted");
            Redirect::to("/admin/config/redirects").into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete redirect");
            render_server_error("Failed to delete redirect.")
        }
    }
}

// =============================================================================
// Router
// =============================================================================

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/config/redirects", get(list_redirects))
        .route("/admin/config/redirects/add", get(add_redirect_form))
        .route("/admin/config/redirects/add", post(add_redirect_submit))
        .route("/admin/config/redirects/{id}/edit", get(edit_redirect_form))
        .route(
            "/admin/config/redirects/{id}/edit",
            post(edit_redirect_submit),
        )
        .route("/admin/config/redirects/{id}/delete", post(delete_redirect))
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}

// =============================================================================
// JSON API
// =============================================================================

/// A redirect, as the JSON API answers it.
#[derive(Debug, Serialize)]
struct RedirectResponse {
    id: uuid::Uuid,
    source: String,
    destination: String,
    status_code: i16,
    language: String,
}

impl From<RedirectModel> for RedirectResponse {
    fn from(r: RedirectModel) -> Self {
        Self {
            id: r.id,
            source: r.source,
            destination: r.destination,
            status_code: r.status_code,
            language: r.language,
        }
    }
}

/// A redirect create or update request body. `source` is stored normalized
/// (B164): sorted, canonically percent-encoded query parameters, and the
/// response echoes it back as stored rather than as typed.
#[derive(Debug, Deserialize)]
struct RedirectRequest {
    source: String,
    destination: String,
    status_code: i16,
    #[serde(default)]
    language: String,
}

async fn api_list_redirects(
    State(state): State<AppState>,
    session: Session,
    Query(paging): Query<PageParams>,
) -> Result<Json<Page<RedirectResponse>>, AppError> {
    require_permission_json(&state, &session, "view redirects").await?;

    let window = paging.window(LIST_DEFAULT, LIST_MAX);
    let redirects = RedirectModel::list_all(state.db(), window.per_page, window.offset)
        .await
        .map_err(AppError::internal)?;
    let total = RedirectModel::count_all(state.db())
        .await
        .map_err(AppError::internal)?;

    Ok(Json(Page::new(
        redirects.into_iter().map(RedirectResponse::from).collect(),
        total.max(0) as u64,
        window,
    )))
}

async fn api_get_redirect(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
) -> Result<Json<RedirectResponse>, AppError> {
    require_permission_json(&state, &session, "view redirects").await?;

    let redirect = RedirectModel::find_by_id(state.db(), id)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found_id("redirect", id.to_string()))?;

    Ok(Json(redirect.into()))
}

async fn api_create_redirect(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(input): Json<RedirectRequest>,
) -> Result<(StatusCode, Json<RedirectResponse>), AppError> {
    require_permission_json(&state, &session, "administer redirects").await?;
    require_csrf_header(&session, &headers).await?;

    let redirect = state
        .redirects()
        .create(
            &input.source,
            &input.destination,
            input.status_code,
            &input.language,
        )
        .await
        .map_err(|e| AppError::with_status(StatusCode::BAD_REQUEST, e.to_string()))?;

    Ok((StatusCode::CREATED, Json(redirect.into())))
}

async fn api_update_redirect(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<uuid::Uuid>,
    Json(input): Json<RedirectRequest>,
) -> Result<Json<RedirectResponse>, AppError> {
    require_permission_json(&state, &session, "administer redirects").await?;
    require_csrf_header(&session, &headers).await?;

    let redirect = state
        .redirects()
        .update(
            id,
            &input.source,
            &input.destination,
            input.status_code,
            &input.language,
        )
        .await
        .map_err(|e| AppError::with_status(StatusCode::BAD_REQUEST, e.to_string()))?
        .ok_or_else(|| AppError::not_found_id("redirect", id.to_string()))?;

    Ok(Json(redirect.into()))
}

async fn api_delete_redirect(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<uuid::Uuid>,
) -> Result<StatusCode, AppError> {
    require_permission_json(&state, &session, "administer redirects").await?;
    require_csrf_header(&session, &headers).await?;

    let deleted = state
        .redirects()
        .delete(id)
        .await
        .map_err(AppError::internal)?;

    if !deleted {
        return Err(AppError::not_found_id("redirect", id.to_string()));
    }

    Ok(StatusCode::NO_CONTENT)
}

/// The redirect JSON API, under `/api/v1` ([`super::api`]), served while
/// `trovato_redirects` is enabled. Writes take `administer redirects` and the
/// `X-CSRF-Token` header; reads take `view redirects`.
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("redirects")
        .get(
            "/redirects",
            api_list_redirects,
            doc("List redirects").paged(LIST_DEFAULT, LIST_MAX),
        )
        .post(
            "/redirect",
            api_create_redirect,
            doc(
                "Create a redirect; a source with a query matches only that \
                 query, normalized (sorted, canonically percent-encoded)",
            ),
        )
        .get("/redirect/{id}", api_get_redirect, doc("Get a redirect"))
        .put(
            "/redirect/{id}",
            api_update_redirect,
            doc("Update a redirect"),
        )
        .delete(
            "/redirect/{id}",
            api_delete_redirect,
            doc("Delete a redirect"),
        )
        .plugin("trovato_redirects")
}
