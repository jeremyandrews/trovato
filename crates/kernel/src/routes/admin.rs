//! Core admin routes: dashboard, stage management, file management,
//! comment moderation, and AJAX callbacks.

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;

use crate::file::service::{FileStatus, MediaScope};
use crate::form::AjaxRequest;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Comment, CommentStatus, SiteConfig, UpdateComment};
use crate::routes::auth::SESSION_ACTIVE_STAGE;
use crate::state::AppState;

use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::User;

use crate::error::AppError;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::admin_list::{self, ListQuery, PER_PAGE};
use super::helpers::{
    admin_user_context, render_admin_template, render_not_found, render_server_error,
    require_permission,
};

/// The dashboard's Log out button.
const LOGOUT_FORM_ID: &str = "user_logout";

/// A file's alternative text form, on its details page.
const ALT_TEXT_FORM_ID: &str = "file_alt_text";

/// The admin edit form for one comment.
const COMMENT_EDIT_FORM_ID: &str = "admin_comment_edit";

/// The moderation screen's default status setting.
const COMMENT_SETTINGS_FORM_ID: &str = "comment_settings";

/// Stage switch request.
#[derive(Debug, Deserialize)]
struct StageSwitchRequest {
    /// Stage ID to switch to. None means "live" (production).
    stage_id: Option<String>,
}

/// Stage switch response.
#[derive(Debug, Serialize)]
struct StageSwitchResponse {
    success: bool,
    active_stage: Option<String>,
}

/// The caller's context, if they may read stages other than Live; a 403
/// otherwise, anonymous visitors included.
async fn require_use_stages(
    state: &AppState,
    session: &Session,
) -> Result<crate::tap::UserContext, AppError> {
    let viewer = super::helpers::get_user_context(session, state).await;
    if viewer.authenticated && viewer.can(crate::content::USE_STAGES) {
        Ok(viewer)
    } else {
        Err(AppError::forbidden("You may not use stages"))
    }
}

/// Switch the active stage for the current session.
///
/// POST /admin/stage/switch
///
/// CSRF first, then `use stages` (an administrator holds it implicitly). A
/// `stage_id` of `null` or Live's id goes back to Live; any other value must
/// be the id of a stage that exists, or the request is a 400 and the session
/// keeps what it had. What the session's stage is used for is
/// [`super::helpers::read_stages`]'s decision, which asks the permission
/// again on every read.
async fn switch_stage(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(request): Json<StageSwitchRequest>,
) -> Result<Json<StageSwitchResponse>, AppError> {
    super::helpers::require_csrf_header(&session, &headers)
        .await
        .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;

    require_use_stages(&state, &session).await?;

    let stage = match request.stage_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) => {
            let id = value
                .parse::<uuid::Uuid>()
                .map_err(|_| AppError::bad_request("stage_id must be a stage id"))?;
            let view = state
                .items()
                .stage_view()
                .await
                .map_err(|e| AppError::internal_ctx(e, "switch stage"))?;
            if view.stage(id).is_none() {
                return Err(AppError::bad_request("no stage has that id"));
            }
            (id != LIVE_STAGE_ID).then_some(id)
        }
    };
    let stored = stage.map(|id| id.to_string());

    session
        .insert(SESSION_ACTIVE_STAGE, stored.clone())
        .await
        .map_err(|e| AppError::internal_ctx(anyhow::anyhow!(e), "switch stage"))?;

    tracing::info!(stage = ?stored, "stage switched");

    Ok(Json(StageSwitchResponse {
        success: true,
        active_stage: stored,
    }))
}

/// Get the current active stage.
///
/// GET /admin/stage/current, for a holder of `use stages`.
async fn get_current_stage(
    State(state): State<AppState>,
    session: Session,
) -> Result<Json<StageSwitchResponse>, AppError> {
    require_use_stages(&state, &session).await?;

    let active_stage = super::helpers::session_stage(&session)
        .await
        .map(|id| id.to_string());

    Ok(Json(StageSwitchResponse {
        success: true,
        active_stage,
    }))
}

// =============================================================================
// Admin Dashboard
// =============================================================================

/// Admin dashboard.
///
/// GET /admin
///
/// Gated on `access administration pages`, which is admission to the section and
/// nothing more. Every screen the dashboard links to still asks for its own
/// permission, so this page can be opened by a role that may use only one of
/// them — which is the point. Before this permission existed the dashboard took
/// `administer site`, so a role delegated `administer comments` could reach
/// `/admin/content/comments` by typing the address and got 403 on the page that
/// would have linked to it.
///
/// The links are filtered to what the viewer may actually open, so the page
/// never offers a door that answers 403.
async fn dashboard(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "access administration pages").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let viewer = admin_user_context(&state, &user).await;

    let content_types = state.content_types().list_all().await;
    // One entry per type the viewer may actually create, built from the same
    // string `/item/add/{type}` checks.
    let creatable: Vec<_> = content_types
        .iter()
        .filter(|ct| viewer.can(&format!("create {} content", ct.machine_name)))
        .cloned()
        .collect();

    // The Log out button. `POST /user/logout` checks its token. Its address
    // is outside `/admin`, so the form is drawn by the site's form templates,
    // whose button prints its text untranslated and adds its own classes: the
    // button is markup here, its text translated for the viewer.
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    let logout = crate::form::Form::new(LOGOUT_FORM_ID)
        .action("/user/logout")
        .attribute("class", "dashboard-inline-form")
        .element(
            "op",
            FormElement::markup(format!(
                r#"<button type="submit" class="link-button">{}</button>"#,
                text.html("Log out", &[])
            )),
        );
    let logout_form = match admin_form::render(&state, &session, &user, logout, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("content_types", &creatable);
    // One card per administration area, each link under the gate and plugin
    // check the sidebar uses, so a viewer is offered no screen that answers
    // 403 or 404.
    let enabled: Vec<String> = state.enabled_plugins().into_iter().collect();
    let nav = state.plugin_admin_nav();
    let mut cards = super::admin_nav::dashboard(&viewer, &enabled, nav.links(), nav.cards());
    // Each group card's status lines, from its offered pages, skipping what
    // a panel below already reports; awaited one after another in this
    // request's own task, so the request profile counts every statement.
    let pages = super::admin_nav::offered_pages(&viewer, &enabled, &[], &[]);
    for card in &mut cards {
        let Some(group) = card.group else { continue };
        for page in pages.iter().filter(|p| p.group == Some(group)) {
            let Some(status) = page.status else { continue };
            if super::admin_nav::DASHBOARD_PANEL_STATUSES.contains(&status) {
                continue;
            }
            if let Some(line) = super::admin_nav::status_line(status, &viewer, &state).await {
                card.status_lines.push(line);
            }
        }
    }
    context.insert("dashboard_cards", &cards);
    // What needs the viewer now: each panel only for someone who may open
    // the page it is about.
    context.insert(
        "dashboard_panels",
        &super::admin_dashboard::panels(&state, &viewer).await,
    );
    context.insert("path", "/admin");
    context.insert("user", &user);
    context.insert("logout_form", &logout_form);

    // The update banner, read from what the last cron check stored. Only here,
    // and only for a viewer holding `administer site`: a visitor has no use for
    // the site's version and no business being told it, and neither has someone
    // admitted to the section to moderate comments — they cannot act on an
    // update, and whether a security release is outstanding is not theirs to
    // know. Keeping it on `administer site` leaves this page's disclosure
    // exactly where it was before the section opened wider. Nothing is fetched
    // on this path — a page render never makes an outbound request.
    if viewer.can("administer site") {
        if let Some(status) = crate::update_status::stored_status(state.db()).await
            && status.is_behind()
        {
            context.insert("update_status", &status);
        }
        context.insert("running_version", crate::update_status::running_version());
    }

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/dashboard.html",
        context,
    )
    .await
}

// =============================================================================
// File Management
// =============================================================================

/// The file listing's sortable columns: key and SQL.
const FILE_SORTS: &[(&str, &str)] = &[
    ("name", "lower(filename)"),
    ("type", "filemime"),
    ("size", "filesize"),
    ("status", "status"),
    ("uploaded", "created"),
];

/// List files, a page at a time, filtered by status and file name.
///
/// GET /admin/content/files
async fn list_files(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, "access files").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let status_filter = params.get("status").and_then(|s| match s.as_str() {
        "0" => Some(FileStatus::Temporary),
        "1" => Some(FileStatus::Permanent),
        _ => None,
    });

    let query = ListQuery::from_params(&params);
    let sort = query.sort(FILE_SORTS, ("uploaded", true));
    let like = query.like();

    let (files, total) = match state
        .files()
        .admin_page(
            status_filter,
            like.as_deref(),
            &sort.order_by(),
            PER_PAGE,
            query.offset(),
        )
        .await
    {
        Ok(page) => page,
        Err(e) => {
            tracing::error!(error = %e, "failed to list files");
            return render_server_error("Failed to load files.");
        }
    };

    // Get owners for display
    let mut owners: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for file in &files {
        if !owners.contains_key(&file.owner_id.to_string())
            && let Ok(Some(user)) = state.users().find_by_id(file.owner_id).await
        {
            owners.insert(file.owner_id.to_string(), user.name);
        }
    }

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    let rows = files
        .iter()
        .map(|file| {
            RowForm::delete(
                format!("/admin/content/files/{}/delete", file.id),
                text.text("Delete {name}", &[("name", &file.filename)]),
                text.text("Are you sure you want to delete this file?", &[]),
            )
        })
        .collect();
    let row_forms = match admin_form::row_forms(&state, &session, &user, rows).await {
        Ok(forms) => forms,
        Err(response) => return response,
    };
    let view = query.view(total, files.len(), Some(&sort));
    let status_value = status_filter
        .map(|s| (s as i16).to_string())
        .unwrap_or_default();
    let list_forms = match admin_list::forms(
        &state,
        &session,
        &user,
        &view,
        "/admin/content/files",
        &text.text("Filter files", &[]),
        vec![
            admin_list::text_filter("File name contains", &view.q),
            (
                "status".to_string(),
                FormElement::select(vec![
                    ("0".to_string(), "Temporary".to_string()),
                    ("1".to_string(), "Permanent".to_string()),
                ])
                .title("Status")
                .default_value(status_value),
            ),
        ],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("files", &files);
    context.insert("list", &view);
    context.insert("list_forms", &list_forms);
    context.insert("row_forms", &row_forms);
    context.insert("owners", &owners);
    context.insert("path", "/admin/content/files");

    render_admin_template(&state, &viewer, "admin/files.html", context).await
}

/// Show file details.
///
/// GET /admin/content/files/{id}
async fn file_details(
    State(state): State<AppState>,
    session: Session,
    Path(file_id): Path<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "access files").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let Some(file) = state.files().get(file_id).await.ok().flatten() else {
        return render_not_found();
    };
    let alt_text = file.alt_text.clone();
    render_file_details(&state, &session, &user, file, alt_text.as_deref(), &[]).await
}

/// The alternative text form for the file `file_id`, holding `alt_text`.
/// `recorded` is whether the file has alternative text recorded at all: with
/// none, the description says so first. `text` gives the translated words of
/// that composed description.
fn alt_text_form(
    file_id: uuid::Uuid,
    alt_text: &str,
    recorded: bool,
    text: &super::admin_nav::AdminText,
) -> crate::form::Form {
    const HELP: &str = "What the image shows, for readers who cannot see it. Leave empty only if the image is decorative and carries no information.";
    // Composed from two translated sentences; the form template's own
    // lookup of the whole finds nothing and prints it as it is.
    let description = if recorded {
        HELP.to_string()
    } else {
        format!("{} {}", text.text("Not set.", &[]), text.text(HELP, &[]))
    };
    crate::form::Form::new(ALT_TEXT_FORM_ID)
        .action(format!("/admin/content/files/{file_id}/alt-text"))
        .attribute("class", "alt-text-form")
        .element(
            "alt_text",
            FormElement::textfield()
                .title("Alternative text")
                .description(description)
                .default_value(alt_text.to_string())
                .max_length(1024)
                .weight(0),
        )
        .element("op", FormElement::submit("Save").weight(10))
}

/// Draw a file's details page: its alternative text form holding `alt_text`
/// and showing `errors`, and its Delete button, which asks first.
async fn render_file_details(
    state: &AppState,
    session: &Session,
    user: &User,
    file: crate::file::service::FileInfo,
    alt_text: Option<&str>,
    errors: &[ValidationError],
) -> Response {
    let file_id = file.id;
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;
    let alt_form = match admin_form::render(
        state,
        session,
        user,
        alt_text_form(
            file_id,
            alt_text.unwrap_or_default(),
            file.alt_text.is_some(),
            &text,
        ),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    // The Delete button is a row action's form: the confirmation page's form
    // stands in for it, and the handler checks it as it checks the listing's.
    let delete = crate::form::Form::new(ROW_FORM_ID)
        .action(format!(
            "/admin/content/files/{file_id}/delete?{}",
            super::admin_confirm::CONFIRM_MARKER
        ))
        .attribute("id", "file-delete")
        .attribute("class", "inline-form")
        .element(
            "_confirm",
            FormElement::hidden()
                .default_value(text.text(
                    "Delete the file {name}? This cannot be undone.",
                    &[("name", &file.filename)],
                ))
                .weight(0),
        )
        .element(
            "_confirm_label",
            FormElement::hidden()
                .default_value(text.text("Delete {name}", &[("name", &file.filename)]))
                .weight(1),
        )
        .element(
            "op",
            FormElement::submit("Delete file")
                .attribute("class", "button button--danger")
                .weight(10),
        );
    let delete_form = match admin_form::render(state, session, user, delete, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };

    let owner = state.users().find_by_id(file.owner_id).await.ok().flatten();
    let public_url = state.files().storage().public_url(&file.uri);

    let mut context = tera::Context::new();
    context.insert("alt_form", &alt_form);
    context.insert("delete_form", &delete_form);
    context.insert("file", &file);
    context.insert("owner", &owner);
    context.insert("public_url", &public_url);
    context.insert("path", &format!("/admin/content/files/{file_id}"));

    render_admin_template(state, &viewer, "admin/file-details.html", context).await
}

/// Delete a file.
///
/// POST /admin/content/files/{id}/delete
async fn delete_file(
    State(state): State<AppState>,
    session: Session,
    Path(file_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer files").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    match state.files().delete(file_id).await {
        Ok(true) => {
            tracing::info!(file_id = %file_id, "file deleted");
            Redirect::to("/admin/content/files").into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete file");
            render_server_error("Failed to delete file.")
        }
    }
}

// =============================================================================
// Media Library
// =============================================================================

/// Set a file's alternative text.
///
/// POST /admin/content/files/{id}/alt-text
async fn set_file_alt_text(
    State(state): State<AppState>,
    session: Session,
    Path(file_id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer files").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    // The alt text. Empty means "explicitly decorative", which is a real
    // answer rather than an absent one.
    let alt_text = posted.get("alt_text").unwrap_or_default().to_string();
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        ALT_TEXT_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let Some(file) = state.files().get(file_id).await.ok().flatten() else {
                return render_not_found();
            };
            return render_file_details(&state, &session, &user, file, Some(&alt_text), &errors)
                .await;
        }
        Err(Err(response)) => return response,
    }

    match state.files().set_alt_text(file_id, Some(&alt_text)).await {
        Ok(true) => {
            // Where to return to, so the media library and the file details
            // page can share one endpoint. Only a same-site path is honoured,
            // so the return target cannot be turned into an open redirect by
            // a crafted form post.
            let target = posted
                .get("redirect_to")
                .map(str::to_string)
                .filter(|path| path.starts_with('/') && !path.starts_with("//"))
                .unwrap_or_else(|| format!("/admin/content/files/{file_id}"));
            Redirect::to(&target).into_response()
        }
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to set file alt text");
            render_server_error("Failed to save alternative text.")
        }
    }
}

/// Media library page with grid display.
///
/// GET /admin/media
async fn media_library(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, "access files").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    let type_filter = params.get("type").map(String::as_str);
    // "All files" is the type select's default, not a filter: left in the
    // query it would make every submitted form count as filtered.
    let mut list_params = params.clone();
    if type_filter == Some("all") {
        list_params.remove("type");
    }
    let query = ListQuery::from_params(&list_params);
    let search = Some(query.q.as_str()).filter(|q| !q.is_empty());

    let mime_prefix: Option<&str> = match type_filter {
        Some("image") => Some("image/"),
        Some("document") => Some("application/"),
        _ => None,
    };

    let files = match state
        .files()
        .list_filtered_media(
            Some(FileStatus::Permanent),
            mime_prefix,
            search,
            MediaScope::All,
            "newest",
            PER_PAGE,
            query.offset(),
        )
        .await
    {
        Ok(f) => f,
        Err(e) => {
            tracing::error!(error = %e, "failed to list media");
            return render_server_error("Failed to load media library.");
        }
    };

    let total = state
        .files()
        .count_filtered_media(
            Some(FileStatus::Permanent),
            mime_prefix,
            search,
            MediaScope::All,
        )
        .await
        .unwrap_or(0);

    // Build public URLs for each file
    let storage = state.files().storage().clone();
    let file_urls: std::collections::HashMap<String, String> = files
        .iter()
        .map(|f| (f.id.to_string(), storage.public_url(&f.uri)))
        .collect();

    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let text = super::admin_nav::AdminText::for_page(&state, &viewer, "/admin/").await;
    let view = query.view(total, files.len(), None);
    // The type select's empty choice is every file.
    let type_value = type_filter
        .filter(|t| matches!(*t, "image" | "document"))
        .unwrap_or_default();
    let list_forms = match admin_list::forms(
        &state,
        &session,
        &user,
        &view,
        "/admin/media",
        &text.text("Filter media", &[]),
        vec![
            admin_list::text_filter("File name contains", &view.q),
            (
                "type".to_string(),
                FormElement::select(vec![
                    ("image".to_string(), "Images".to_string()),
                    ("document".to_string(), "Documents".to_string()),
                ])
                .title("Type")
                .default_value(type_value),
            ),
        ],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("files", &files);
    context.insert("file_urls", &file_urls);
    context.insert("list", &view);
    context.insert("list_forms", &list_forms);
    context.insert("path", "/admin/media");

    render_admin_template(&state, &viewer, "admin/media-library.html", context).await
}

// =============================================================================
// AJAX Endpoint
// =============================================================================

/// AJAX form callback endpoint.
///
/// POST /system/ajax
///
/// Every request carries the form's AJAX token in `X-CSRF-Token`; tokens are
/// single use, so a request that passes gets the next one in the same response
/// header. `add_field` is the content type field screen's trigger and stays
/// with `administer site`; every other trigger is the form pipeline's
/// ([`super::item_form::ajax`]), held to whoever may open the form.
async fn ajax_callback(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(request): Json<AjaxRequest>,
) -> Response {
    // Who is asking comes before whether the request is forged, so nobody
    // gets the 401 the refusal rule promises rather than a CSRF 403.
    let mut admin_lang = state.default_language().to_string();
    if request.trigger == "add_field" {
        match super::helpers::require_permission_json(&state, &session, "administer site").await {
            Ok(user) => {
                let prefs = super::admin_nav::Preferences::load(state.db(), user.id).await;
                admin_lang = super::admin_nav::admin_language(&state, &prefs);
            }
            Err(refusal) => return refusal.into_response(),
        }
    }
    if let Err(refusal) = super::helpers::require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }

    let mut response = if request.trigger == "add_field" {
        super::admin_content_type::handle_ajax_add_field(&state, &request, &admin_lang).await
    } else {
        super::item_form::ajax(&state, &session, &request).await
    };

    let next = crate::form::csrf::generate_csrf_token(&session).await;
    if let Ok(value) = axum::http::HeaderValue::from_str(&next) {
        response.headers_mut().insert("X-CSRF-Token", value);
    }
    response
}

// =============================================================================
// Comment Moderation
// =============================================================================

/// A comment as the moderation list renders it.
///
/// The list used to decide the label in the template with
/// `{% if comment.status == 1 %}`, which is why an unpublished comment displayed
/// as "Pending" — one branch for four states. The status name now comes from
/// [`CommentStatus`], so the screen and the model cannot disagree.
#[derive(Debug, Serialize)]
struct CommentRow<'a> {
    #[serde(flatten)]
    comment: &'a Comment,
    /// Human-readable status.
    status_label: &'static str,
    /// CSS class suffix for the status badge.
    status_class: &'static str,
    /// What the row's actions name the comment by ([`comment_name`]).
    name: String,
    /// The status buttons that apply (approve, unpublish, mark as spam), as
    /// built forms, in that order.
    status_forms: Vec<String>,
    /// The row's Delete button, a built form.
    delete_form: String,
}

/// The status changes the moderation list offers for a comment in `status`:
/// the action path's last segment and the button's label source, in order.
fn comment_status_actions(status: CommentStatus) -> Vec<(&'static str, &'static str)> {
    let mut actions = Vec::new();
    if !status.is_visible() {
        actions.push(("approve", "Approve {name}"));
    }
    if status.is_visible() {
        actions.push(("unpublish", "Unpublish {name}"));
    }
    if status != CommentStatus::Spam {
        actions.push(("spam", "Mark {name} as spam"));
    }
    actions
}

/// What each row action names a comment by: its subject, else the start of
/// its body as plain text (30 characters, then an ellipsis).
fn comment_name(comment: &Comment) -> String {
    if let Some(subject) = comment.subject.as_deref().filter(|s| !s.is_empty()) {
        return subject.to_string();
    }
    let mut plain = String::with_capacity(comment.body.len());
    let mut in_tag = false;
    for c in comment.body.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => plain.push(c),
            _ => {}
        }
    }
    let plain = plain.trim();
    if plain.chars().count() > 30 {
        let mut short: String = plain.chars().take(30).collect();
        short.push('…');
        short
    } else {
        plain.to_string()
    }
}

/// The status options both comment screens offer, as value and label source.
fn comment_status_options() -> Vec<(String, String)> {
    COMMENT_STATUS_FILTERS
        .iter()
        .map(|s| (s.as_i16().to_string(), s.label().to_string()))
        .collect()
}

/// The statuses the moderation screens offer, in display order.
const COMMENT_STATUS_FILTERS: [CommentStatus; 4] = [
    CommentStatus::Pending,
    CommentStatus::Published,
    CommentStatus::Unpublished,
    CommentStatus::Spam,
];

/// The comment listing's sortable columns: key and SQL (`c` is the comment,
/// `u` its author).
const COMMENT_SORTS: &[(&str, &str)] = &[
    ("author", "lower(u.name)"),
    ("status", "c.status"),
    ("posted", "c.created"),
];

/// The default status form, holding `value` (`published` or `pending`).
fn comment_settings_form(value: &str) -> crate::form::Form {
    crate::form::Form::new(COMMENT_SETTINGS_FORM_ID)
        .action("/admin/content/comments/settings")
        // The anchor links to the form use.
        .attribute("id", "comment-settings")
        .attribute("class", "settings-form")
        .element(
            "default_status",
            FormElement::select(vec![
                ("published".to_string(), "Publish immediately".to_string()),
                ("pending".to_string(), "Hold for review".to_string()),
            ])
            .title("New comments")
            .description("Whether a comment posted from now on is shown at once or waits in this list for approval. Comments already posted keep their status.")
            .default_value(value.to_string())
            .required()
            .weight(0),
        )
        .element("op", FormElement::submit("Save").weight(10))
}

/// List comments for moderation, a page at a time, filtered by status and by
/// subject, body or author.
///
/// GET /admin/content/comments
async fn list_comments(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer comments").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    render_comments_page(&state, &session, &user, &params, None).await
}

/// Draw the moderation screen for the query `params`. `settings` is a
/// submission of the settings form to show again: its value and problems.
async fn render_comments_page(
    state: &AppState,
    session: &Session,
    user: &User,
    params: &std::collections::HashMap<String, String>,
    settings: Option<(&str, &[ValidationError])>,
) -> Response {
    let status_filter = params.get("status").and_then(|s| s.parse::<i16>().ok());
    let query = ListQuery::from_params(params);
    let sort = query.sort(COMMENT_SORTS, ("posted", true));
    let like = query.like();

    let (comments, total) = match state
        .comments()
        .admin_page(
            status_filter,
            like.as_deref(),
            &sort.order_by(),
            PER_PAGE,
            query.offset(),
        )
        .await
    {
        Ok(page) => page,
        Err(e) => {
            tracing::error!(error = %e, "failed to list comments");
            return render_server_error("Failed to load comments.");
        }
    };

    // Get author names
    let mut authors: std::collections::HashMap<uuid::Uuid, String> =
        std::collections::HashMap::new();
    for comment in &comments {
        if !authors.contains_key(&comment.author_id)
            && let Ok(Some(user)) = state.users().find_by_id(comment.author_id).await
        {
            authors.insert(comment.author_id, user.name);
        }
    }

    // Get item titles
    let mut items: std::collections::HashMap<uuid::Uuid, String> = std::collections::HashMap::new();
    for comment in &comments {
        if !items.contains_key(&comment.item_id)
            && let Ok(Some(item)) = state.items().load(comment.item_id).await
        {
            items.insert(comment.item_id, item.title);
        }
    }

    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;

    // Every row's buttons, built in one go: each row's status buttons, then
    // its Delete. An unrecognised stored status is shown as unpublished,
    // matching how the read paths treat it: not visible.
    let statuses: Vec<CommentStatus> = comments
        .iter()
        .map(|c| CommentStatus::from_i16(c.status).unwrap_or(CommentStatus::Unpublished))
        .collect();
    let mut buttons = Vec::new();
    for (comment, status) in comments.iter().zip(&statuses) {
        let name = comment_name(comment);
        for (action, label) in comment_status_actions(*status) {
            buttons.push(
                RowForm {
                    action: format!("/admin/content/comments/{}/{action}", comment.id),
                    label: text.text(label, &[("name", &name)]),
                    question: None,
                    class: String::new(),
                    hidden: Vec::new(),
                }
                .class("link-button"),
            );
        }
        buttons.push(RowForm::delete(
            format!("/admin/content/comments/{}/delete", comment.id),
            text.text("Delete {name}", &[("name", &name)]),
            text.text("Are you sure you want to delete this comment?", &[]),
        ));
    }
    let mut built = match admin_form::row_forms(state, session, user, buttons).await {
        Ok(forms) => forms.into_iter(),
        Err(response) => return response,
    };
    let rows: Vec<CommentRow<'_>> = comments
        .iter()
        .zip(&statuses)
        .map(|(comment, status)| {
            let status_forms = comment_status_actions(*status)
                .iter()
                .filter_map(|_| built.next())
                .collect();
            CommentRow {
                comment,
                status_label: status.label(),
                status_class: status.css_suffix(),
                name: comment_name(comment),
                status_forms,
                delete_form: built.next().unwrap_or_default(),
            }
        })
        .collect();

    let view = query.view(total, rows.len(), Some(&sort));
    let list_forms = match admin_list::forms(
        state,
        session,
        user,
        &view,
        "/admin/content/comments",
        &text.text("Filter comments", &[]),
        vec![
            admin_list::text_filter("Comment or author contains", &view.q),
            // Options come from CommentStatus, so the filter cannot drift
            // from the statuses the model actually stores.
            (
                "status".to_string(),
                FormElement::select(comment_status_options())
                    .title("Status")
                    .default_value(status_filter.map(|s| s.to_string()).unwrap_or_default()),
            ),
        ],
    )
    .await
    {
        Ok(forms) => forms,
        Err(response) => return response,
    };

    // The current default for new comments, so the screen that moderates
    // comments is also where the queue is turned on.
    let (default_status, settings_errors) = match settings {
        Some((value, errors)) => (value.to_string(), errors),
        None => {
            let pending = CommentStatus::default_for_new_comments(state.db())
                .await
                .awaits_review();
            let value = if pending { "pending" } else { "published" };
            (value.to_string(), &[][..])
        }
    };
    let settings_form = match admin_form::render(
        state,
        session,
        user,
        comment_settings_form(&default_status),
        settings_errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let mut context = tera::Context::new();
    context.insert("comments", &rows);
    context.insert("authors", &authors);
    context.insert("items", &items);
    context.insert("list", &view);
    context.insert("list_forms", &list_forms);
    context.insert("settings_form", &settings_form);
    context.insert("path", "/admin/content/comments");

    render_admin_template(state, &viewer, "admin/comments.html", context).await
}

/// The admin edit form for the comment `id`, holding `subject`, `body` and
/// `status`.
fn comment_edit_form(id: uuid::Uuid, subject: &str, body: &str, status: &str) -> crate::form::Form {
    crate::form::Form::new(COMMENT_EDIT_FORM_ID)
        .action(format!("/admin/content/comments/{id}/edit"))
        .element(
            "subject",
            FormElement::textfield()
                .title("Subject")
                .default_value(subject.to_string())
                .max_length(crate::models::comment::SUBJECT_MAX_CHARS)
                .weight(0),
        )
        .element(
            "body",
            FormElement::textarea(6)
                .title("Comment Body")
                .default_value(body.to_string())
                .required()
                .weight(1),
        )
        // Options come from CommentStatus, so this form offers every status
        // the model stores and labels each one the way the moderation list
        // does.
        .element(
            "status",
            FormElement::select(comment_status_options())
                .title("Status")
                .default_value(status.to_string())
                .required()
                .weight(2),
        )
        .element("op", FormElement::submit("Save").weight(10))
}

/// Draw the edit page for `comment` with its form holding `subject`, `body`
/// and `status`, and showing `errors`.
async fn render_comment_edit(
    state: &AppState,
    session: &Session,
    user: &User,
    comment: &Comment,
    values: [&str; 3],
    errors: &[ValidationError],
) -> Response {
    let [subject, body, status] = values;
    let form = match admin_form::render(
        state,
        session,
        user,
        comment_edit_form(comment.id, subject, body, status),
        errors,
    )
    .await
    {
        Ok(html) => html,
        Err(response) => return response,
    };

    let author_name = state
        .users()
        .find_by_id(comment.author_id)
        .await
        .ok()
        .flatten()
        .map(|u| u.name);

    let item_title = state
        .items()
        .load(comment.item_id)
        .await
        .ok()
        .flatten()
        .map(|i| i.title);

    let mut context = tera::Context::new();
    context.insert("comment", comment);
    context.insert("form", &form);
    context.insert("author_name", &author_name);
    context.insert("item_title", &item_title);
    context.insert("path", "/admin/content/comments");

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/comment-form.html",
        context,
    )
    .await
}

/// Load the comment `id`, or the page to answer with.
async fn load_comment(state: &AppState, id: uuid::Uuid) -> Result<Comment, Response> {
    match state.comments().load(id).await {
        Ok(Some(c)) => Ok(c),
        Ok(None) => Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load comment");
            Err(render_server_error("Failed to load comment"))
        }
    }
}

/// Edit a comment form.
///
/// GET /admin/content/comments/{id}/edit
async fn edit_comment_form(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
) -> Response {
    let user = match require_permission(&state, &session, "administer comments").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let comment = match load_comment(&state, id).await {
        Ok(c) => c,
        Err(response) => return response,
    };
    let subject = comment.subject.clone().unwrap_or_default();
    let status = comment.status.to_string();
    render_comment_edit(
        &state,
        &session,
        &user,
        &comment,
        [&subject, &comment.body, &status],
        &[],
    )
    .await
}

/// Edit a comment submit.
///
/// POST /admin/content/comments/{id}/edit
async fn edit_comment_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer comments").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let body = posted.get("body").unwrap_or_default().to_string();
    // The form always carries the field's full, current value, so an empty
    // subject clears it rather than meaning "unchanged".
    let subject_field = posted.get("subject").unwrap_or_default().to_string();
    let status_field = posted.get("status").unwrap_or_default().to_string();

    let mut errors = Vec::new();
    if body.trim().is_empty() {
        errors.push(ValidationError::field("body", "Comment Body is required."));
    }
    // A status the model does not recognise is a malformed submission, not a
    // new state to store.
    let status = status_field
        .parse::<i16>()
        .ok()
        .filter(|s| CommentStatus::from_i16(*s).is_some());
    if status.is_none() {
        errors.push(ValidationError::field("status", "Unknown comment status"));
    }
    let subject = crate::routes::comment::validate_subject(Some(&subject_field));
    if subject.is_err() {
        errors.push(ValidationError::field(
            "subject",
            format!(
                "Subject cannot exceed {} characters.",
                crate::models::comment::SUBJECT_MAX_CHARS
            ),
        ));
    }
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        COMMENT_EDIT_FORM_ID,
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            let comment = match load_comment(&state, id).await {
                Ok(c) => c,
                Err(response) => return response,
            };
            return render_comment_edit(
                &state,
                &session,
                &user,
                &comment,
                [&subject_field, &body, &status_field],
                &errors,
            )
            .await;
        }
        Err(Err(response)) => return response,
    }
    let (Some(status), Ok(subject)) = (status, subject) else {
        return render_server_error("Failed to update comment");
    };

    let user_ctx = admin_user_context(&state, &user).await;
    let input = UpdateComment {
        body: Some(body),
        body_format: None,
        status: Some(status),
        subject: Some(subject),
    };

    // Approving out of the queue notifies the content author; re-saving an
    // already published comment does not.
    match update_comment_notifying(&state, id, input, &user_ctx).await {
        Ok(Some(_)) => Redirect::to("/admin/content/comments").into_response(),
        Ok(None) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to update comment");
            render_server_error("Failed to update comment")
        }
    }
}

/// Update a comment, queueing the content author's notification in the same
/// transaction when the update makes the comment visible (BG18).
///
/// The notification used to fire when a comment was created, which under a
/// hold-for-review default would have mailed the author the full text of every
/// comment the queue exists to catch. It belongs on the transition into
/// published, which is here and in the create route. One rule, in one place:
/// `should_notify_on_publish` decides, against the comment as it was inside the
/// transaction.
async fn update_comment_notifying(
    state: &AppState,
    id: uuid::Uuid,
    input: UpdateComment,
    user_ctx: &crate::tap::UserContext,
) -> anyhow::Result<Option<Comment>> {
    use crate::routes::comment::{
        comment_mail_context, comment_notification, should_notify_on_publish,
    };
    let before = state.comments().load(id).await.ok().flatten();
    let mut ctx = None;
    if let (Some(before), Some(status), Some(_)) = (&before, input.status, state.email())
        && let Ok(Some(item)) = state.items().load(before.item_id).await
        && should_notify_on_publish(
            Some(before.status),
            status,
            before.author_id,
            item.author_id,
        )
    {
        let commenter = state
            .users()
            .find_by_id(before.author_id)
            .await
            .ok()
            .flatten()
            .map(|u| u.name);
        ctx = comment_mail_context(state, &item, commenter.as_deref()).await;
    }
    match (state.email(), ctx) {
        (Some(email), Some(ctx)) => {
            let tera = state.theme().tera();
            state
                .comments()
                .update_with_mail(id, input, user_ctx, email, |before, c| {
                    comment_notification(tera, &ctx, c, before.map(|b| b.status))
                })
                .await
        }
        _ => state.comments().update(id, input, user_ctx).await,
    }
}

/// Set a comment's publication status (shared by approve/unpublish), from a
/// row button of the moderation list.
async fn set_comment_status(
    state: &AppState,
    session: &Session,
    id: uuid::Uuid,
    pairs: Vec<(String, String)>,
    status: i16,
    action: &str,
) -> Response {
    let user = match require_permission(state, session, "administer comments").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(state, session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    let user_ctx = admin_user_context(state, &user).await;
    let input = UpdateComment {
        body: None,
        body_format: None,
        status: Some(status),
        subject: None,
    };

    match update_comment_notifying(state, id, input, &user_ctx).await {
        Ok(Some(_)) => Redirect::to("/admin/content/comments").into_response(),
        Ok(None) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to {} comment", action);
            render_server_error(&format!("Failed to {action} comment"))
        }
    }
}

/// Approve a comment.
///
/// POST /admin/content/comments/{id}/approve
async fn approve_comment(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    set_comment_status(
        &state,
        &session,
        id,
        pairs,
        CommentStatus::Published.as_i16(),
        "approve",
    )
    .await
}

/// Unpublish a comment.
///
/// POST /admin/content/comments/{id}/unpublish
async fn unpublish_comment(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    set_comment_status(
        &state,
        &session,
        id,
        pairs,
        CommentStatus::Unpublished.as_i16(),
        "unpublish",
    )
    .await
}

/// Mark a comment as spam.
///
/// Kept rather than deleted, so a false positive can be recovered and a
/// classifier has something to learn from.
///
/// POST /admin/content/comments/{id}/spam
async fn mark_comment_spam(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    set_comment_status(
        &state,
        &session,
        id,
        pairs,
        CommentStatus::Spam.as_i16(),
        "mark as spam",
    )
    .await
}

/// The comment settings form.
///
/// GET /admin/content/comments/settings
///
/// The form is part of the moderation screen, so this serves that screen, with
/// its permission check; it used to be a POST-only route, and a bookmarked or
/// typed settings address answered 405.
async fn comment_settings_page(State(state): State<AppState>, session: Session) -> Response {
    list_comments(
        State(state),
        session,
        axum::extract::Query(std::collections::HashMap::new()),
    )
    .await
}

/// Set whether new comments are published immediately or held for review.
///
/// The setting lives on the moderation screen because that is where its
/// consequences are: turning the queue on fills the list below it.
///
/// POST /admin/content/comments/settings
async fn save_comment_settings(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer comments").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    let submitted = posted.get("default_status").unwrap_or_default().to_string();

    // Only the two statuses a new comment can meaningfully take.
    let value = match submitted.as_str() {
        "published" => Some("published"),
        "pending" => Some("pending"),
        other => {
            tracing::warn!(value = %other, "rejected unknown comment default status");
            None
        }
    };
    let errors = if value.is_none() {
        vec![ValidationError::field(
            "default_status",
            "Unknown comment status",
        )]
    } else {
        Vec::new()
    };
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        COMMENT_SETTINGS_FORM_ID,
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return render_comments_page(
                &state,
                &session,
                &user,
                &std::collections::HashMap::new(),
                Some((&submitted, &errors)),
            )
            .await;
        }
        Err(Err(response)) => return response,
    }
    let Some(value) = value else {
        return render_server_error("Unknown comment status");
    };

    match SiteConfig::set(
        state.db(),
        crate::models::comment::DEFAULT_STATUS_KEY,
        serde_json::Value::String(value.to_string()),
    )
    .await
    {
        Ok(_) => Redirect::to("/admin/content/comments").into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to save comment default status");
            render_server_error("Failed to save setting")
        }
    }
}

/// Delete a comment.
///
/// POST /admin/content/comments/{id}/delete
async fn delete_comment_admin(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<uuid::Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "administer comments").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    let user_ctx = admin_user_context(&state, &user).await;
    match state.comments().delete(id, &user_ctx).await {
        Ok(true) => Redirect::to("/admin/content/comments").into_response(),
        Ok(false) => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete comment");
            render_server_error("Failed to delete comment")
        }
    }
}

/// Create the admin router.
/// Core admin routes (always registered).
pub fn router() -> Router<AppState> {
    Router::new()
        // Dashboard
        .route("/admin", get(dashboard))
        // Stage management
        .route("/admin/stage/switch", post(switch_stage))
        .route("/admin/stage/current", get(get_current_stage))
        // User, role, and permission management
        .merge(super::admin_user::router())
        // Content management
        .merge(super::admin_content::router())
        // File management
        .route("/admin/content/files", get(list_files))
        .route("/admin/content/files/{id}", get(file_details))
        .route("/admin/content/files/{id}/delete", post(delete_file))
        .route(
            "/admin/content/files/{id}/alt-text",
            post(set_file_alt_text),
        )
        // Media library
        .route("/admin/media", get(media_library))
        // Content type and search configuration management
        .merge(super::admin_content_type::router())
        .merge(super::admin_record_type::router())
        // URL Alias management
        .merge(super::admin_alias::router())
        // Menu link management
        .merge(super::admin_menu::router())
        // Editorial stage management
        .merge(super::admin_stage::router())
        // Pathauto configuration
        .merge(super::admin_pathauto::router())
        // AI Provider management
        .merge(super::admin_ai_provider::router())
        // AI Budget management
        .merge(super::admin_ai_budget::router())
        // AI Chat configuration
        .merge(super::admin_ai_chat::router())
        // The assistant, beside the other AI screens it shares a provider with.
        .merge(super::admin_ai_assistant::router())
        // Site configuration
        .merge(super::admin_config::router())
        // Clear all caches (B161)
        .merge(super::admin_performance::router())
        // Languages (B161)
        .merge(super::admin_language::router())
        // Search settings and the search report
        .merge(super::admin_search::router())
        .merge(super::admin_shell::router())
        .merge(super::admin_search_report::router())
        // The cron report and the site log (B107)
        .merge(super::admin_reports::router())
        .merge(super::admin_who_can::router())
        // Access rules (B108)
        .merge(super::admin_access_rules::router())
        // Text formats (B108)
        .merge(super::admin_text_format::router())
        // Appearance: the default and admin themes (B108)
        .merge(super::admin_appearance::router())
        // Plugin-queue dead-letter admin (P11d / D-46)
        // Async auto-embed lifecycle admin (P11f / D-51, D-52)
        .merge(super::admin_embed::router())
        // AJAX endpoint
        .route("/system/ajax", post(ajax_callback))
        // The confirmation page for destructive actions
        .merge(super::admin_confirm::router())
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}

/// Category and tag admin routes (registered when "categories" plugin is enabled).
pub fn category_admin_router() -> Router<AppState> {
    super::admin_taxonomy::router()
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}

/// Comment moderation admin routes (registered when "comments" plugin is enabled).
pub fn comment_admin_router() -> Router<AppState> {
    Router::new()
        .route("/admin/content/comments", get(list_comments))
        .route("/admin/content/comments/{id}/edit", get(edit_comment_form))
        .route(
            "/admin/content/comments/{id}/edit",
            post(edit_comment_submit),
        )
        .route(
            "/admin/content/comments/{id}/approve",
            post(approve_comment),
        )
        .route(
            "/admin/content/comments/{id}/unpublish",
            post(unpublish_comment),
        )
        .route("/admin/content/comments/{id}/spam", post(mark_comment_spam))
        .route(
            "/admin/content/comments/settings",
            get(comment_settings_page).post(save_comment_settings),
        )
        .route(
            "/admin/content/comments/{id}/delete",
            post(delete_comment_admin),
        )
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}
