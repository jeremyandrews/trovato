//! Comment routes for threaded discussions.
//!
//! Provides endpoints for viewing, creating, and moderating comments on content items.

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::FilterPipeline;
use crate::error::AppError;
use crate::models::comment::{
    NoSubjectOrBody, SUBJECT_MAX_CHARS, normalize_subject, require_subject_or_body,
    subject_too_long,
};
use crate::models::{Comment, CommentStatus, CreateComment, UpdateComment};
use crate::pagination::{Page, PageParams};
use crate::routes::helpers::{require_csrf_header, require_login_json, user_context_for};
use crate::state::AppState;

/// The text format a comment posted through the comment routes is stored in,
/// and so the one its preview is rendered through.
const NEW_COMMENT_FORMAT: &str = "filtered_html";

/// Render a comment body to HTML with safe format whitelisting.
fn render_comment_body(comment: &Comment) -> String {
    render_body(&comment.body_format, &comment.body)
}

/// `body` through `format`, or nothing at all for a blank body: a comment
/// with only a subject renders no empty paragraph, and the templates leave
/// out the body's wrapper when this is empty.
fn render_body(format: &str, body: &str) -> String {
    if body.trim().is_empty() {
        String::new()
    } else {
        FilterPipeline::for_format(format).process(body)
    }
}

/// The 400 a comment with neither a subject nor a body earns on the JSON API.
fn no_subject_or_body(_: NoSubjectOrBody) -> AppError {
    AppError::with_status(StatusCode::BAD_REQUEST, NoSubjectOrBody::MESSAGE)
}

/// Normalize and length-check a submitted subject, or the 400 it earns.
///
/// Shared by every route that accepts one (the JSON API here and the
/// moderation form in [`super::admin`]), so the limit and the "empty means no
/// subject" rule cannot drift between them.
pub(crate) fn validate_subject(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let subject = normalize_subject(raw);
    if let Some(ref s) = subject
        && subject_too_long(s)
    {
        return Err(AppError::with_status(
            StatusCode::BAD_REQUEST,
            format!("Comment subject cannot exceed {SUBJECT_MAX_CHARS} characters"),
        ));
    }
    Ok(subject)
}

// =============================================================================
// Response Types
// =============================================================================

#[derive(Debug, Serialize)]
pub struct CommentResponse {
    pub id: Uuid,
    pub item_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub author_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorInfo>,
    /// Absent when the comment has none, so a client that never sends a
    /// subject never sees the key at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub body: String,
    pub body_html: String,
    pub status: i16,
    pub created: i64,
    pub changed: i64,
    pub depth: i16,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthorInfo {
    pub id: Uuid,
    pub name: String,
}

// =============================================================================
// Request Types
// =============================================================================

#[derive(Debug, Deserialize)]
pub struct CreateCommentRequest {
    /// Left out, it is the empty string: a comment with a subject needs no
    /// body ([`require_subject_or_body`]).
    #[serde(default)]
    pub body: String,
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub subject: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCommentRequest {
    pub body: Option<String>,
    pub status: Option<i16>,
    /// Absent (no `subject` key at all) means unchanged; present — including
    /// an empty string — replaces it, the same shape [`UpdateComment::subject`]
    /// takes once this is validated.
    #[serde(default)]
    pub subject: Option<String>,
}

/// One comment submission, however it arrived.
///
/// The comment form in `elements/comments.html` is an HTML `<form>`, and an HTML
/// form posts `application/x-www-form-urlencoded` with no way to set a header —
/// so posting the form the kernel renders was a 415 by construction, and its
/// CSRF token had nowhere to travel. This route now accepts both encodings and
/// normalizes them here, the same shape
/// [`routes::item::ItemSubmission`](crate::routes::item) uses for the item form.
///
/// JSON requests are unchanged, including where their CSRF token comes from:
///
/// - `application/json` → the existing body; CSRF from the `X-CSRF-Token`
///   header.
/// - `application/x-www-form-urlencoded` → the form `comment_form`, checked
///   through the forms pipeline (the `_token` hidden input, its saved state,
///   `tap_form_validate`), and the response is a redirect rather than JSON,
///   because the caller is a browser following a form submission. A site form
///   written before B83 posts its token in `_csrf` instead, which is accepted
///   until 0.107.0 (`LEGACY_CSRF_FIELD`).
#[derive(Debug, Default)]
pub struct CommentSubmission {
    /// Comment text.
    pub body: String,
    /// Optional plain text subject, from whichever encoding carried it.
    pub subject: Option<String>,
    /// Parent comment, for a threaded reply.
    pub parent_id: Option<Uuid>,
    /// Every posted field of a form submission, for the forms pipeline;
    /// `None` when the request is JSON and its token is in the header.
    pub posted: Option<crate::content::submission::PostedForm>,
    /// Whether the caller is a browser posting a form, and so wants a redirect.
    pub wants_redirect: bool,
}

impl CommentSubmission {
    /// Build a submission from a decoded urlencoded form body.
    fn from_form(pairs: Vec<(String, String)>) -> Self {
        let posted = crate::content::submission::PostedForm(pairs);
        Self {
            body: posted.get("body").unwrap_or_default().to_string(),
            subject: posted.get("subject").map(str::to_string),
            // An empty hidden input posts "", which is "no parent" rather than a
            // malformed UUID.
            parent_id: posted
                .get("parent_id")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .and_then(|v| v.parse().ok()),
            posted: Some(posted),
            wants_redirect: true,
        }
    }
}

impl<S: Send + Sync> axum::extract::FromRequest<S> for CommentSubmission {
    type Rejection = AppError;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let content_type = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let bad_request = |message: String| AppError::with_status(StatusCode::BAD_REQUEST, message);

        if content_type.starts_with("application/x-www-form-urlencoded") {
            let axum::Form(pairs) = axum::Form::<Vec<(String, String)>>::from_request(req, state)
                .await
                .map_err(|e| bad_request(format!("invalid form body: {e}")))?;
            return Ok(Self::from_form(pairs));
        }

        // Everything else keeps the pre-existing JSON behaviour.
        let Json(request) = Json::<CreateCommentRequest>::from_request(req, state)
            .await
            .map_err(|e| bad_request(format!("invalid JSON body: {e}")))?;
        Ok(Self {
            body: request.body,
            subject: request.subject,
            parent_id: request.parent_id,
            posted: None,
            wants_redirect: false,
        })
    }
}

/// What a comment form shows: the subject and body to fill in, and on the
/// item page the reply controls `comment-reply.js` and `comment-post.js` use.
#[derive(Debug, Default)]
struct CommentFormValues<'a> {
    subject: &'a str,
    body: &'a str,
}

/// The comment form's Preview button, and the field a click on it posts.
const PREVIEW_BUTTON: &str = "preview";

/// The form a new comment or reply is posted with, `comment_form`: under the
/// thread on the item page (`inline`), and on the reply page.
fn build_comment_form(
    item_id: Uuid,
    parent_id: Option<Uuid>,
    values: CommentFormValues<'_>,
    inline: bool,
    item_path: &str,
) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let mut form = Form::new("comment_form")
        .action(format!("/api/v1/item/{item_id}/comments"))
        .attribute("class", "comment-form")
        .element(
            "parent_id",
            FormElement::hidden()
                .default_value(parent_id.map(|p| p.to_string()).unwrap_or_default()),
        )
        .element(
            "subject",
            FormElement::textfield()
                .title("Subject (optional)")
                .max_length(crate::models::comment::SUBJECT_MAX_CHARS)
                .default_value(values.subject)
                .weight(0),
        );
    // Not required: a subject alone is a comment too
    // ([`require_subject_or_body`], checked on submit).
    let body = FormElement::textarea(if inline { 4 } else { 8 })
        .default_value(values.body)
        .weight(1);
    // Preview posts the form like the other button; `create_comment` sees
    // `preview` among the posted fields and shows the comment instead of
    // saving it. `comment-post.js` leaves this button's submission alone.
    form = form.element(PREVIEW_BUTTON, FormElement::submit("Preview").weight(99));
    if inline {
        // The form `comment-post.js` posts as JSON and `comment-reply.js`
        // points at a comment.
        form = form
            .attribute("data-comment-form", "")
            .element(
                "body",
                body.title("Your comment")
                    .placeholder("Write your comment..."),
            )
            .element("op", FormElement::submit("Post Comment").weight(100))
            .element(
                "replying",
                FormElement::markup(
                    r#"<span id="replying-to" class="replying-indicator" hidden>Replying to comment <span id="reply-parent-id"></span> <button type="button" class="cancel-reply">Cancel</button></span>"#,
                )
                .weight(101),
            )
            .element(
                "status",
                FormElement::markup(
                    r#"<p class="comment-form__status" data-comment-status role="status" aria-live="polite"></p>"#,
                )
                .weight(102),
            );
    } else {
        form = form.element("body", body.title("Comment")).element(
            "op",
            FormElement::submit("Save")
                .suffix(cancel_link(&format!("{item_path}#comments")))
                .weight(100),
        );
    }
    form
}

/// The Cancel link beside a comment page's button, back to `href`.
fn cancel_link(href: &str) -> String {
    format!(
        r#"<a href="{}" class="button">Cancel</a>"#,
        crate::routes::helpers::html_escape(href)
    )
}

#[derive(Debug, Deserialize)]
pub struct ListCommentsQuery {
    pub include: Option<String>,
}

// =============================================================================
// Public API Routes
// =============================================================================

/// List comments for an item.
///
/// GET /api/item/{id}/comments
async fn list_item_comments(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<Uuid>,
    Query(query): Query<ListCommentsQuery>,
    Query(paging): Query<PageParams>,
) -> Result<Json<Page<CommentResponse>>, AppError> {
    // Verify item exists and is viewable by this user (FR-8 Story 3.3): comments
    // on an item the viewer cannot see must not leak. Denied access returns 404
    // (same as missing) so item existence is not disclosed.
    let item = state.items().load(item_id).await.map_err(|e| {
        tracing::error!(error = %e, "failed to load item");
        AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })?;

    let not_found = || AppError::with_status(StatusCode::NOT_FOUND, "Item not found");

    let Some(item) = item else {
        return Err(not_found());
    };
    let user = crate::routes::item::get_user_context(&session, &state).await;
    if !state
        .items()
        .check_access(&item, "view", &user)
        .await
        .unwrap_or(false)
    {
        return Err(not_found());
    }

    // Hidden (the item's own override, or its type's, B239) shows no
    // comments at all, as the item page's own thread does: an empty page
    // rather than the full list this route served before this check existed.
    if settings_for_item(&state, &item).await.mode
        == crate::content::comment_settings::CommentMode::Hidden
    {
        return Ok(Json(Page::slice(Vec::new(), paging.window(50, 100))));
    }

    let include_author = query
        .include
        .as_ref()
        .map(|s| s.split(',').any(|part| part.trim() == "author"))
        .unwrap_or(false);

    // Get comments (threaded order)
    let comments = state.comments().list_for_item(item_id).await.map_err(|e| {
        tracing::error!(error = %e, "failed to list comments");
        AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })?;

    // The window of the thread, in thread order.
    let page = Page::slice(comments, paging.window(50, 100));

    // Build response with optional author info
    let mut comment_responses = Vec::with_capacity(page.data.len());
    let mut author_cache: std::collections::HashMap<Uuid, AuthorInfo> =
        std::collections::HashMap::new();

    let (total, window) = (page.total, (page.page, page.per_page));
    for comment in page.data {
        let author = if include_author {
            if let Some(cached) = author_cache.get(&comment.author_id) {
                Some(cached.clone())
            } else if let Ok(Some(user)) = state.users().find_by_id(comment.author_id).await {
                let info = AuthorInfo {
                    id: user.id,
                    name: user.shown_name().to_string(),
                };
                author_cache.insert(comment.author_id, info.clone());
                Some(info)
            } else {
                None
            }
        } else {
            None
        };

        let body_html = render_comment_body(&comment);

        comment_responses.push(CommentResponse {
            id: comment.id,
            item_id: comment.item_id,
            parent_id: comment.parent_id,
            author_id: comment.author_id,
            author,
            subject: comment.subject,
            body: comment.body,
            body_html,
            status: comment.status,
            created: comment.created,
            changed: comment.changed,
            depth: comment.depth,
        });
    }

    Ok(Json(Page {
        data: comment_responses,
        total,
        page: window.0,
        per_page: window.1,
    }))
}

/// Create a comment on an item.
///
/// POST /api/item/{id}/comments
async fn create_comment(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(item_id): Path<Uuid>,
    mut submission: CommentSubmission,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    let wants_redirect = submission.wants_redirect;
    // A form submission goes through the forms pipeline first: its CSRF
    // token, its saved state and `tap_form_validate`. A refusal is the reply
    // form again, with the errors and what was written.
    let posted = submission.posted.take();
    let checked = match &posted {
        Some(posted) => {
            let viewer = crate::routes::item::get_user_context(&session, &state).await;
            // The comment needs a subject or a body; said on the form, beside
            // whatever else the pipeline finds. A subject over its limit is
            // reported by `create_comment_inner`, as before.
            let rule = match validate_subject(submission.subject.as_deref()) {
                Ok(subject)
                    if require_subject_or_body(subject.as_deref(), &submission.body).is_err() =>
                {
                    vec![crate::form::ValidationError::field(
                        "body",
                        NoSubjectOrBody::MESSAGE,
                    )]
                }
                _ => Vec::new(),
            };
            let checked = match legacy_csrf_token(posted) {
                // A pre-B83 form: no build id, so no saved state to recall.
                Some(token) if posted.get(FORM_BUILD_ID_FIELD).is_none() => {
                    check_legacy_form(&state, &session, &viewer, posted, token, rule).await
                }
                // `_csrf` beside a build id: the pipeline's own check, the
                // token renamed, so the saved state (its form id, its owner,
                // the fields a plugin added) is recalled as for `_token`.
                Some(token) => {
                    let mut aliased = posted.clone();
                    aliased.0.push((
                        super::helpers::CSRF_FORM_FIELD.to_string(),
                        token.to_string(),
                    ));
                    super::admin_form::check_as(
                        &state,
                        &session,
                        &viewer,
                        &aliased,
                        "comment_form",
                        rule,
                    )
                    .await
                }
                None => {
                    super::admin_form::check_as(
                        &state,
                        &session,
                        &viewer,
                        posted,
                        "comment_form",
                        rule,
                    )
                    .await
                }
            };
            match checked {
                // Preview: the comment as it would be posted, above the form
                // still holding it. Nothing is written.
                Ok(_) if posted.get(PREVIEW_BUTTON).is_some() => {
                    return preview_page(&state, &session, &viewer, item_id, &submission).await;
                }
                Ok(form_state) => Some(Ok((form_state, viewer))),
                Err(Ok(errors)) => {
                    let values = CommentFormValues {
                        subject: submission.subject.as_deref().unwrap_or_default(),
                        body: &submission.body,
                    };
                    return reply_page(
                        &state,
                        &session,
                        item_id,
                        submission.parent_id,
                        values,
                        &errors,
                        None,
                    )
                    .await;
                }
                Err(Err(_)) => Some(Err(AppError::forbidden("Invalid or missing CSRF token"))),
            }
        }
        None => None,
    };
    let result = match checked {
        Some(Err(refusal)) => Err(refusal),
        Some(Ok((form_state, viewer))) => {
            let result =
                create_comment_inner(&state, &session, &headers, item_id, submission, true).await;
            if result.is_ok()
                && let Some(posted) = &posted
            {
                state
                    .forms()
                    .submitted(
                        &form_state,
                        posted,
                        None,
                        &super::item_form::tap_state(&state, &viewer),
                    )
                    .await;
            }
            result
        }
        None => create_comment_inner(&state, &session, &headers, item_id, submission, false).await,
    };

    if !wants_redirect {
        // JSON in, JSON out: byte-for-byte what an API client got before.
        return match result {
            Ok(response) => Json(response).into_response(),
            Err(error) => error.into_response(),
        };
    }

    // A browser posting a form gets a redirect back to the item, so the page it
    // lands on is the page it came from and a reload does not repost.
    let posted = match &result {
        Ok(response) => state.comments().load(response.id).await.ok().flatten(),
        Err(_) => None,
    };
    let (target, anchor) = match &posted {
        // The page of the thread the new comment is on, at the comment.
        Some(comment) if comment.status == CommentStatus::Published.as_i16() => (
            comment_location(&state, comment).await,
            format!("comment-{}", comment.id),
        ),
        _ => (item_path_for(&state, item_id).await, "comments".to_string()),
    };
    let outcome = match &result {
        Ok(response) => {
            if crate::models::CommentStatus::from_i16(response.status)
                .is_some_and(|s| s.awaits_review())
            {
                "pending"
            } else {
                "posted"
            }
        }
        Err(_) => "error",
    };

    if let Err(refusal) = &result {
        tracing::debug!(status = %refusal.status(), error = %refusal.public_message(), "comment form submission refused");
    }

    axum::response::Redirect::to(&format!(
        "{}#{anchor}",
        with_query(&target, "comment", outcome)
    ))
    .into_response()
}

/// The field a site's own comment form posted its CSRF token in before the
/// comment form moved onto the form pipeline (B83), which posts `_token`.
///
/// Deprecated in 0.106.0 and removed in 0.107.0: an alias of `_token` for the
/// comment submit route only, so a site theme's `elements/comments.html`
/// written to the old contract keeps posting for one release. It carries the
/// same token (`csrf_token` in the thread context is the comment form's own
/// `_token`), and is checked by the same function.
const LEGACY_CSRF_FIELD: &str = "_csrf";

/// The field the pipeline names a form's saved state with.
const FORM_BUILD_ID_FIELD: &str = "_form_build_id";

/// The token a pre-B83 site form posted in `_csrf`, when the submission has no
/// `_token`. A submission carrying `_token` is the pipeline's, whatever else
/// it holds, so the alias can never stand in for a `_token` that failed.
fn legacy_csrf_token(posted: &crate::content::submission::PostedForm) -> Option<&str> {
    if posted.get(super::helpers::CSRF_FORM_FIELD).is_some() {
        return None;
    }
    posted.get(LEGACY_CSRF_FIELD)
}

/// Check a pre-B83 site form's submission, whose token is in `_csrf` and
/// which posts no `_form_build_id` (one that does goes through the pipeline's
/// own check, the token renamed).
///
/// Deprecated with [`LEGACY_CSRF_FIELD`], removed in 0.107.0. The token is
/// checked by `form::csrf::verify_csrf_token`, the function
/// `FormService::process` checks `_token` with: single use, bound to the
/// session, an hour long, and an empty or wrong value refused. Such a form has
/// no `_form_build_id`, so there is no saved state to recall; the state is
/// the stock comment form's, built here for `viewer`, so `tap_form_validate`
/// and `tap_form_submit` still hear of the comment under `comment_form` with
/// the fields the stock form has.
async fn check_legacy_form(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    posted: &crate::content::submission::PostedForm,
    token: &str,
    mut errors: Vec<crate::form::ValidationError>,
) -> Result<
    crate::form::FormState,
    Result<Vec<crate::form::ValidationError>, axum::response::Response>,
> {
    use axum::response::IntoResponse;

    if !crate::form::csrf::verify_csrf_token(session, token)
        .await
        .unwrap_or(false)
    {
        return Err(Err(
            AppError::forbidden("Invalid or missing CSRF token").into_response()
        ));
    }
    let form = build_comment_form(Uuid::nil(), None, CommentFormValues::default(), true, "");
    let mut form_state = crate::form::FormState::new(form.form_id.clone(), "");
    form_state.user_id = Some(viewer.id);
    form_state.rendered_fields = form.rendered_inputs();
    errors.extend(
        state
            .forms()
            .validate_values(
                &form_state,
                crate::form::posted_values(posted, &form_state.rendered_fields),
                &super::item_form::tap_state(state, viewer),
            )
            .await,
    );
    if errors.is_empty() {
        Ok(form_state)
    } else {
        Err(Ok(errors))
    }
}

/// The reply page showing `submission` as it would look once posted: the
/// subject and body through the text format a posted comment is stored in, in
/// the comment pages' own markup, above the form still holding what was
/// typed. Nothing is saved; the reply page asks every question posting would
/// (signed in, the item visible, `post comments`, comments open).
async fn preview_page(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    item_id: Uuid,
    submission: &CommentSubmission,
) -> axum::response::Response {
    let values = CommentFormValues {
        subject: submission.subject.as_deref().unwrap_or_default(),
        body: &submission.body,
    };
    let (preview, errors) = match validate_subject(submission.subject.as_deref()) {
        Ok(subject) => (
            Some(serde_json::json!({
                "author_name": viewer.name(),
                "created": chrono::Utc::now().timestamp(),
                "subject": subject,
                "body_html": render_body(NEW_COMMENT_FORMAT, &submission.body),
            })),
            Vec::new(),
        ),
        Err(refusal) => (
            None,
            vec![crate::form::ValidationError::field(
                "subject",
                refusal.public_message(),
            )],
        ),
    };
    reply_page(
        state,
        session,
        item_id,
        submission.parent_id,
        values,
        &errors,
        preview,
    )
    .await
}

/// The item's own address, for the post-submit redirect and the comment
/// page's own links back to the item ([`super::helpers::item_path`]).
async fn item_path_for(state: &AppState, item_id: Uuid) -> String {
    super::helpers::item_path(state, item_id).await
}

/// Create a comment. Shared by both request encodings.
async fn create_comment_inner(
    state: &AppState,
    session: &Session,
    headers: &HeaderMap,
    item_id: Uuid,
    request: CommentSubmission,
    form_checked: bool,
) -> Result<CommentResponse, AppError> {
    // Check authentication
    let user = require_login_json(state, session).await?;
    let user_id = user.id;

    // A JSON request's CSRF token is in its header. A form submission's was
    // checked with the rest of the form (`form_checked`) before this.
    if !form_checked {
        require_csrf_header(session, headers).await?;
    }

    // Verify item exists (used for notification below)
    let item = state
        .items()
        .load(item_id)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "failed to load item");
            AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        })?
        .ok_or_else(|| AppError::with_status(StatusCode::NOT_FOUND, "Item not found"))?;

    // And the commenter has to be able to *see* the item. `post comments` used
    // to be the whole rule here, so it was also a way to learn that a draft
    // exists: the refusal is the one a missing item produces, word for word.
    let user_ctx = crate::routes::item::get_user_context(session, state).await;
    if !state
        .items()
        .check_access(&item, "view", &user_ctx)
        .await
        .unwrap_or(false)
    {
        return Err(AppError::with_status(
            StatusCode::NOT_FOUND,
            "Item not found",
        ));
    }

    // Only an item effectively open: its own override if it has one
    // (B239), otherwise its type's. Closed shows the thread and takes
    // nothing new; hidden shows nothing. The form is not offered on either,
    // and this is what stops a post that does not come from it.
    if settings_for_item(state, &item).await.mode
        != crate::content::comment_settings::CommentMode::Open
    {
        return Err(AppError::with_status(
            StatusCode::FORBIDDEN,
            "Comments are closed for this item",
        ));
    }

    // Verify parent comment exists if specified
    if let Some(parent_id) = request.parent_id {
        let parent = state.comments().load(parent_id).await.map_err(|e| {
            tracing::error!(error = %e, "failed to load parent comment");
            AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        })?;

        let Some(parent) = parent else {
            return Err(AppError::with_status(
                StatusCode::BAD_REQUEST,
                "Parent comment not found",
            ));
        };

        // Verify parent is on the same item
        if parent.item_id != item_id {
            return Err(AppError::with_status(
                StatusCode::BAD_REQUEST,
                "Parent comment is on a different item",
            ));
        }
    }

    let subject = validate_subject(request.subject.as_deref())?;
    require_subject_or_body(subject.as_deref(), &request.body).map_err(no_subject_or_body)?;

    // Build UserContext with real permissions for access check
    // One loader, one context shape: the same one every read handler in this
    // module gets from `get_user_context`, reached from an already-loaded user.
    let user_ctx = user_context_for(state, &user).await;

    // Check "post comments" permission
    if !user_ctx.is_admin() && !user_ctx.has_permission("post comments") {
        return Err(AppError::with_status(
            StatusCode::FORBIDDEN,
            "You do not have permission to post comments",
        ));
    }

    // The status a new comment gets: the site's default, unless this commenter is
    // excused from the queue. Two ways to be excused. `skip comment approval` is
    // the explicit grant — declared by `trovato_comments` and, before this, read by
    // nothing. The trust ladder is the earned one: an author with enough approved
    // comments skips the wait, while the classifier still runs and can take the
    // comment down afterwards.
    let default_status = CommentStatus::default_for_new_comments(state.db()).await;
    let may_skip_approval = user_ctx.is_admin() || user_ctx.has_permission("skip comment approval");

    // Only asked when it can change the answer: a site that publishes immediately,
    // or a commenter already excused, needs no count.
    let (approved, threshold) = if default_status.awaits_review() && !may_skip_approval {
        let threshold = CommentStatus::trust_threshold(state.db()).await;
        let approved = if threshold.is_some() {
            Comment::approved_count_for_author(state.db(), user_id)
                .await
                .unwrap_or(0)
        } else {
            0
        };
        (approved, threshold)
    } else {
        (0, None)
    };

    let status =
        CommentStatus::for_new_comment(default_status, may_skip_approval, approved, threshold);

    // Create comment
    let input = CreateComment {
        item_id,
        parent_id: request.parent_id,
        author_id: user_id,
        subject,
        body: request.body.clone(),
        body_format: Some(NEW_COMMENT_FORMAT.to_string()),
        status: Some(status.as_i16()),
    };
    // Get commenter info
    let commenter = state
        .users()
        .find_by_id(user_id)
        .await
        .ok()
        .flatten()
        .map(|u| AuthorInfo {
            id: u.id,
            name: u.shown_name().to_string(),
        });

    // Notify the content author, but only if this comment is visible. A comment
    // created into the review queue must not mail its full text to the author:
    // that would deliver every held comment, including the ones moderation
    // exists to catch. The notification is queued in the comment's own
    // transaction (BG18).
    let mail_ctx = if should_notify_on_publish(None, status.as_i16(), user_id, item.author_id) {
        comment_mail_context(state, &item, commenter.as_ref().map(|a| a.name.as_str())).await
    } else {
        None
    };
    let created = match (state.email(), mail_ctx) {
        (Some(email), Some(ctx)) => {
            let tera = state.theme().tera();
            state
                .comments()
                .create_with_mail(input, &user_ctx, email, |c| {
                    comment_notification(tera, &ctx, c, None)
                })
                .await
        }
        _ => state.comments().create(input, &user_ctx).await,
    };
    let comment = created.map_err(|e| {
        tracing::error!(error = %e, "failed to create comment");
        AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create comment",
        )
    })?;

    let body_html = render_comment_body(&comment);

    Ok(CommentResponse {
        id: comment.id,
        item_id: comment.item_id,
        parent_id: comment.parent_id,
        author_id: comment.author_id,
        author: commenter,
        subject: comment.subject,
        body: comment.body,
        body_html,
        status: comment.status,
        created: comment.created,
        changed: comment.changed,
        depth: comment.depth,
    })
}

/// Get a single comment.
///
/// GET /api/comment/{id}
async fn get_comment(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Query(query): Query<ListCommentsQuery>,
) -> Result<Json<CommentResponse>, AppError> {
    let comment = state.comments().load(id).await.map_err(|e| {
        tracing::error!(error = %e, "failed to load comment");
        AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })?;

    let not_found = || AppError::with_status(StatusCode::NOT_FOUND, "Comment not found");

    let comment = comment.ok_or_else(not_found)?;

    // Enforce parent-item access (FR-8 Story 3.3): a comment on an inaccessible
    // item is not exposed. Denied (or missing) parent ⇒ 404, no existence leak.
    let user = crate::routes::item::get_user_context(&session, &state).await;
    match state.items().load(comment.item_id).await {
        Ok(Some(item))
            if state
                .items()
                .check_access(&item, "view", &user)
                .await
                .unwrap_or(false) => {}
        _ => return Err(not_found()),
    }

    // And the comment's own status. `Comment::list_for_item` filters on it, so
    // the listing never showed a held, unpublished or spam comment; this
    // endpoint returned one to anyone who could see the parent item, one id at
    // a time. The three exceptions are the ones that already exist elsewhere:
    // its author (who has to see what they posted while it waits), an
    // administrator, and a holder of the moderation permission.
    if comment.status != CommentStatus::Published.as_i16() {
        let is_author = user.authenticated && user.id == comment.author_id;
        if !is_author && !user.can("administer comments") {
            return Err(not_found());
        }
    }

    let include_author = query
        .include
        .as_ref()
        .map(|s| s.split(',').any(|part| part.trim() == "author"))
        .unwrap_or(false);

    let author = if include_author {
        state
            .users()
            .find_by_id(comment.author_id)
            .await
            .ok()
            .flatten()
            .map(|u| AuthorInfo {
                id: u.id,
                name: u.shown_name().to_string(),
            })
    } else {
        None
    };

    let body_html = render_comment_body(&comment);

    Ok(Json(CommentResponse {
        id: comment.id,
        item_id: comment.item_id,
        parent_id: comment.parent_id,
        author_id: comment.author_id,
        author,
        subject: comment.subject,
        body: comment.body,
        body_html,
        status: comment.status,
        created: comment.created,
        changed: comment.changed,
        depth: comment.depth,
    }))
}

/// Update a comment.
///
/// PUT /api/comment/{id}
async fn update_comment(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<UpdateCommentRequest>,
) -> Result<Json<CommentResponse>, AppError> {
    // Check authentication
    let user = require_login_json(&state, &session).await?;

    // Verify CSRF token from header
    require_csrf_header(&session, &headers).await?;

    // Load existing comment
    let existing = state.comments().load(id).await.map_err(|e| {
        tracing::error!(error = %e, "failed to load comment");
        AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })?;

    let existing = existing
        .ok_or_else(|| AppError::with_status(StatusCode::NOT_FOUND, "Comment not found"))?;

    // Build UserContext for the acting user to check access
    // One loader, one context shape: the same one every read handler in this
    // module gets from `get_user_context`, reached from an already-loaded user.
    let user_ctx = user_context_for(&state, &user).await;

    // Check permission via service (admin, tap, or permission fallback)
    let has_access = state
        .comments()
        .check_access(&existing, "edit", &user_ctx)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "failed to check comment access");
            AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        })?;
    if !has_access {
        return Err(AppError::with_status(
            StatusCode::FORBIDDEN,
            "You do not have permission to edit this comment",
        ));
    }

    // `request.subject` is `None` when the JSON carried no `subject` key at
    // all (leave it alone); `Some(raw)` is validated and becomes the new
    // value, including `Some(None)` when `raw` was empty (clear it).
    let subject = match request.subject.as_deref() {
        None => None,
        Some(raw) => Some(validate_subject(Some(raw))?),
    };

    // The comment as it would be saved, the stored value standing in for a
    // key the request left out, still needs a subject or a body.
    require_subject_or_body(
        subject
            .as_ref()
            .map_or(existing.subject.as_deref(), Option::as_deref),
        request.body.as_deref().unwrap_or(&existing.body),
    )
    .map_err(no_subject_or_body)?;

    let input = UpdateComment {
        body: request.body,
        body_format: None,
        status: request.status,
        subject,
    };

    let comment = state
        .comments()
        .update(id, input, &user_ctx)
        .await
        .map_err(|e| {
            // Another edit, saved since the check above, emptied the field
            // this one leaves out: the model refuses what would be stored.
            if let Some(refusal) = e.downcast_ref::<NoSubjectOrBody>() {
                return no_subject_or_body(*refusal);
            }
            tracing::error!(error = %e, "failed to update comment");
            AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update comment",
            )
        })?
        .ok_or_else(|| AppError::with_status(StatusCode::NOT_FOUND, "Comment not found"))?;

    let author = state
        .users()
        .find_by_id(comment.author_id)
        .await
        .ok()
        .flatten()
        .map(|u| AuthorInfo {
            id: u.id,
            name: u.shown_name().to_string(),
        });

    let body_html = render_comment_body(&comment);

    Ok(Json(CommentResponse {
        id: comment.id,
        item_id: comment.item_id,
        parent_id: comment.parent_id,
        author_id: comment.author_id,
        author,
        subject: comment.subject,
        body: comment.body,
        body_html,
        status: comment.status,
        created: comment.created,
        changed: comment.changed,
        depth: comment.depth,
    }))
}

/// Delete a comment.
///
/// DELETE /api/comment/{id}
async fn delete_comment(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    // Check authentication
    let user = require_login_json(&state, &session).await?;

    // Verify CSRF token from header
    require_csrf_header(&session, &headers).await?;

    // Load existing comment
    let existing = state.comments().load(id).await.map_err(|e| {
        tracing::error!(error = %e, "failed to load comment");
        AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })?;

    let existing = existing
        .ok_or_else(|| AppError::with_status(StatusCode::NOT_FOUND, "Comment not found"))?;

    // Build UserContext for access check
    // One loader, one context shape: the same one every read handler in this
    // module gets from `get_user_context`, reached from an already-loaded user.
    let user_ctx = user_context_for(&state, &user).await;

    // Check permission via service
    let has_access = state
        .comments()
        .check_access(&existing, "delete", &user_ctx)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "failed to check comment access");
            AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        })?;
    if !has_access {
        return Err(AppError::with_status(
            StatusCode::FORBIDDEN,
            "You do not have permission to delete this comment",
        ));
    }

    state.comments().delete(id, &user_ctx).await.map_err(|e| {
        tracing::error!(error = %e, "failed to delete comment");
        AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete comment",
        )
    })?;

    Ok(Json(serde_json::json!({"deleted": true})))
}

// =============================================================================
// Front-end rendering
// =============================================================================

/// A content type's comment settings: one query, per page rather than per
/// comment.
pub(crate) async fn settings_for_type(
    state: &AppState,
    item_type: &str,
) -> crate::content::comment_settings::CommentSettings {
    let row = crate::models::ItemType::find_by_type(state.db(), item_type)
        .await
        .ok()
        .flatten();
    crate::content::comment_settings::CommentSettings::of(row.as_ref().map(|t| &t.settings))
}

/// The settings that actually govern `item`: its type's, with `mode`
/// resolved through [`crate::content::comment_settings::effective_mode`] —
/// the item's own override when it has one (B239), otherwise the type's.
/// Threading, order and page size are always the type's; B239 adds no
/// per-item override for those.
///
/// The one place every comment surface reads an item's comment settings
/// through: the thread, every write route (the form and the JSON API,
/// replies included), the comment listing API and the search index (the last
/// through the `item_search_vector` SQL function, which reads the same
/// column directly).
pub(crate) async fn settings_for_item(
    state: &AppState,
    item: &crate::models::Item,
) -> crate::content::comment_settings::CommentSettings {
    let mut settings = settings_for_type(state, &item.item_type).await;
    settings.mode = crate::content::comment_settings::effective_mode(
        item.comment_mode.as_deref(),
        settings.mode,
    );
    settings
}

/// An item's published comments in the order its type shows them: threaded
/// (each reply under its parent) or flat (by date), oldest or newest first.
async fn ordered_thread(
    comments: &crate::services::comment::CommentService,
    item_id: Uuid,
    settings: crate::content::comment_settings::CommentSettings,
) -> anyhow::Result<Vec<Comment>> {
    let mut thread = comments
        .list_for_item_ordered(item_id, settings.newest_first)
        .await?;
    if !settings.threaded {
        thread.sort_by_key(|c| (c.created, c.id));
        if settings.newest_first {
            thread.reverse();
        }
    }
    Ok(thread)
}

/// Add `key=value` to a path that may already carry a query string.
fn with_query(path: &str, key: &str, value: &str) -> String {
    let separator = if path.contains('?') { '&' } else { '?' };
    format!("{path}{separator}{key}={value}")
}

/// Where a comment is read: its item's address, on the page of the thread
/// that holds it (`?page=N` from the second page on).
///
/// For the redirect after a comment is posted or edited, so the writer lands
/// on their comment and not on the first page of a long thread.
pub(crate) async fn comment_location(state: &AppState, comment: &Comment) -> String {
    let item_path = item_path_for(state, comment.item_id).await;
    let (Some(comments), Ok(Some(item))) = (
        state.comments_if_enabled(),
        state.items().load(comment.item_id).await,
    ) else {
        return item_path;
    };
    let settings = settings_for_item(state, &item).await;
    let page = ordered_thread(comments, item.id, settings)
        .await
        .ok()
        .and_then(|thread| thread.iter().position(|c| c.id == comment.id))
        .map_or(1, |index| {
            crate::content::comment_settings::page_of(index, settings.per_page)
        });
    if page > 1 {
        with_query(&item_path, "page", &page.to_string())
    } else {
        item_path
    }
}

/// Render the comment thread and form for an item page.
///
/// Returns an empty string when there is nothing to show: comments disabled,
/// or comments hidden for the item's type. A template that failed to render is
/// [`thread_render_failed`]: a notice for whoever can fix it, nothing for
/// anyone else. An item page must not fail because its comment section did.
///
/// The type's comment settings decide the rest: closed shows the thread and
/// no form; the thread is threaded or flat, oldest or newest first, and paged
/// at the type's count (50 unless it says otherwise) with `page` (1-based; a
/// page past the end is the last page).
///
/// `elements/comments.html` existed before this and was rendered by nothing —
/// the only comment template any route used was the admin one. It is resolved
/// through the theme engine, so a theme can override it.
pub(crate) async fn render_thread(
    state: &AppState,
    session: &Session,
    item: &crate::models::Item,
    viewer: &crate::tap::UserContext,
    current_path: &str,
    outcome: Option<&str>,
    requested_page: Option<usize>,
) -> String {
    use crate::content::comment_settings::{CommentMode, page_window};

    let Some(comments) = state.comments_if_enabled() else {
        return String::new();
    };

    let settings = settings_for_item(state, item).await;
    if settings.mode == CommentMode::Hidden {
        return String::new();
    }

    let thread = match ordered_thread(comments, item.id, settings).await {
        Ok(thread) => thread,
        Err(e) => {
            tracing::warn!(item_id = %item.id, error = %e, "failed to load comments for item page");
            return String::new();
        }
    };

    let (page, pages, window) = page_window(thread.len(), settings.per_page, requested_page);
    let shown = &thread[window];

    // Author names, one cached lookup per distinct author on this page.
    // An author's name links to their account page when this viewer may read
    // it (B156): an active account, and `access user profiles`.
    let may_read_profiles = viewer.is_admin()
        || viewer.has_permission(super::user_profile::ACCESS_USER_PROFILES)
        || viewer.has_permission("administer users");
    let depth_of = |comment: &Comment| if settings.threaded { comment.depth } else { 0 };
    // What a reply from depth 4 answers, for "In reply to": the author of
    // the comment it answers when that comment is on this page (`Some(Some)`),
    // and `Some(None)` when it is on an earlier page, whose author would cost
    // a lookup this page does not otherwise make. Only this page's comments
    // are indexed, never the whole thread.
    let on_page: std::collections::HashMap<Uuid, Uuid> =
        shown.iter().map(|c| (c.id, c.author_id)).collect();
    let answered = |comment: &Comment| {
        comment
            .parent_id
            .filter(|_| depth_of(comment) >= 4)
            .map(|parent| on_page.get(&parent).copied())
    };
    let mut names: std::collections::HashMap<Uuid, String> = std::collections::HashMap::new();
    let mut linked: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    for author in shown.iter().map(|comment| comment.author_id) {
        if !names.contains_key(&author)
            && let Ok(Some(user)) = state.users().find_by_id(author).await
        {
            if may_read_profiles && user.is_active() && !user.is_anonymous() {
                linked.insert(user.id);
            }
            names.insert(author, user.shown_name().to_string());
        }
    }
    let places = thread_places(&shown.iter().map(depth_of).collect::<Vec<_>>());

    // Edit and Delete links where the pages behind them would let the viewer
    // in, decided from the permissions already loaded: no query per comment.
    let rendered: Vec<serde_json::Value> = shown
        .iter()
        .zip(places)
        .map(|(comment, (replies_follow, lists_closed))| {
            serde_json::json!({
                "id": comment.id,
                "depth": depth_of(comment),
                "created": comment.created,
                "author_name": names.get(&comment.author_id),
                // Plain text: the template prints it with autoescape on, never
                // `| safe`, the same rule `body_html` is the one exception to.
                "subject": comment.subject,
                "author_url": linked
                    .contains(&comment.author_id)
                    .then(|| format!("/user/{}", comment.author_id)),
                "body_html": render_comment_body(comment),
                "tombstone": comment.tombstone,
                "can_edit": crate::services::comment::permission_allows(comment, "edit", viewer),
                "can_delete": crate::services::comment::permission_allows(comment, "delete", viewer),
                "in_reply_to": answered(comment).flatten().and_then(|author| names.get(&author)),
                "in_reply_to_earlier_page": answered(comment).is_some_and(|author| author.is_none()),
                "replies_follow": replies_follow,
                "lists_closed": lists_closed,
            })
        })
        .collect();

    // Posting is what the create route will actually allow, asked the same way.
    let open = settings.mode == CommentMode::Open;
    let can_comment = open
        && viewer.authenticated
        && (viewer.is_admin() || viewer.has_permission("post comments"));

    let mut context = tera::Context::new();
    context.insert("comments", &rendered);
    context.insert("total", &thread.len());
    context.insert("item_id", &item.id);
    context.insert("comments_open", &open);
    context.insert("can_comment", &can_comment);
    context.insert("can_reply", &can_comment);
    context.insert("user_logged_in", &viewer.authenticated);
    context.insert("current_path", &current_path);
    context.insert("comment_outcome", &outcome);
    context.insert("comment_page", &page);
    context.insert("comment_pages", &pages);
    if can_comment {
        // Built through the forms pipeline, only for a viewer who can post.
        // The form posts its own `_token`; the JS layer reads the meta tag in
        // the head instead.
        let form = build_comment_form(item.id, None, CommentFormValues::default(), true, "");
        match super::admin_form::build_for(state, session, viewer, form).await {
            Ok(form) => {
                // Deprecated in 0.106.0, removed in 0.107.0: `csrf_token`, the
                // value a site's own `elements/comments.html` printed into a
                // hidden `_csrf` input before B83. It is this form's own
                // `_token`, not a second token, so either posting spends it;
                // `check_legacy_form` accepts it under `_csrf`.
                context.insert("csrf_token", &form.token);
                match state.theme().render_form_with_errors(&form, &[]) {
                    Ok(html) => context.insert("comment_form", &html),
                    Err(e) => {
                        tracing::error!(item_id = %item.id, error = %e, "failed to render the comment form");
                    }
                }
            }
            Err(_) => tracing::warn!(item_id = %item.id, "failed to build the comment form"),
        }
    }

    let template = state
        .theme()
        .resolve_template(&["elements/comments"])
        .unwrap_or_else(|| "elements/comments.html".to_string());

    match state.theme().tera().render(&template, &context) {
        Ok(html) => html,
        Err(e) => thread_render_failed(&template, &e, viewer),
    }
}

/// Where each comment of a page sits in the nested lists of
/// `elements/comments.html`, from the page's depths in thread order: whether
/// its replies follow (its `<li>` stays open around their `<ol>`), and how
/// many reply lists close after it. A page that starts inside a thread
/// starts its outer list there.
pub(crate) fn thread_places(depths: &[i16]) -> Vec<(bool, usize)> {
    // The depths of the comments whose reply lists are open, shallowest first.
    let mut open: Vec<i16> = Vec::new();
    depths
        .iter()
        .enumerate()
        .map(|(n, &depth)| match depths.get(n + 1) {
            Some(&next) if next > depth => {
                open.push(depth);
                (true, 0)
            }
            next => {
                // `open` rises from its start, so the lists that close are its
                // deepest end: each depth is pushed and popped once.
                let mut closed = 0;
                while open
                    .last()
                    .is_some_and(|&d| next.is_none_or(|&next| d >= next))
                {
                    open.pop();
                    closed += 1;
                }
                (false, closed)
            }
        })
        .collect()
}

/// The permission whose holders are told a comment thread failed to render.
const THREAD_FAILURE_AUDIENCE: &str = "administer site";

/// What the item page shows when its comment template failed to render.
///
/// The thread used to become an empty string with a `warn` line, and since a
/// template usually fails on a value only some viewers are given, it vanished
/// for exactly those viewers while everyone else still saw it. Now the site
/// log gets the template and Tera's message at `error` (once per template per
/// process, so a busy page does not flood the log), and a viewer who can fix
/// the site, holding `administer site`, gets a notice in the thread's place.
/// Everyone else gets nothing in its place, as before.
fn thread_render_failed(
    template: &str,
    error: &tera::Error,
    viewer: &crate::tap::UserContext,
) -> String {
    if first_thread_failure(template) {
        tracing::error!(
            template = %template,
            error = %crate::theme::tera_error_text(error),
            "the comment thread template failed to render; the thread is not shown"
        );
    }
    if viewer.can(THREAD_FAILURE_AUDIENCE) {
        format!(
            "<p class=\"message message--error comments__notice\" role=\"alert\">\
             This site's comment template failed to render: {}. See the site log.</p>",
            super::helpers::html_escape(template)
        )
    } else {
        String::new()
    }
}

/// Whether this is the first time this process saw `template` fail as a
/// comment thread, recording it if so.
fn first_thread_failure(template: &str) -> bool {
    static LOGGED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::LazyLock::new(Default::default);
    let mut logged = LOGGED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A template already recorded is looked up without copying its name.
    !logged.contains(template) && logged.insert(template.to_string())
}

// =============================================================================
// Comment pages: reply, edit own, delete own
// =============================================================================

/// What a comment page is about: the item, and the address it is read at.
struct PageTarget {
    item: crate::models::Item,
    item_path: String,
}

/// Load an item the viewer may see, or the 404 a missing one gets.
///
/// Denied and missing answer alike, as the item page does, so a comment page
/// cannot be used to learn that an unpublished item exists.
async fn viewable_item(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    item_id: Uuid,
) -> Result<PageTarget, axum::response::Response> {
    use crate::routes::helpers::{render_not_found, render_server_error};
    let item = match state.items().load(item_id).await {
        Ok(Some(item)) => item,
        Ok(None) => return Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load item for a comment page");
            return Err(render_server_error("Failed to load the item"));
        }
    };
    if !state
        .items()
        .check_access(&item, "view", viewer)
        .await
        .unwrap_or(false)
    {
        return Err(render_not_found());
    }
    let item_path = item_path_for(state, item.id).await;
    Ok(PageTarget { item, item_path })
}

/// Load a comment the viewer may see on an item they may see.
///
/// A comment that is not published is seen only by its author and a
/// moderator, the rule [`get_comment`] applies.
async fn viewable_comment(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    id: Uuid,
) -> Result<(Comment, PageTarget), axum::response::Response> {
    use crate::routes::helpers::{render_not_found, render_server_error};
    let comment = match state.comments().load(id).await {
        Ok(Some(comment)) => comment,
        Ok(None) => return Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load comment for a comment page");
            return Err(render_server_error("Failed to load the comment"));
        }
    };
    let target = viewable_item(state, viewer, comment.item_id).await?;
    if comment.status != CommentStatus::Published.as_i16() {
        let is_author = viewer.authenticated && viewer.id == comment.author_id;
        if !is_author && !viewer.can("administer comments") {
            return Err(render_not_found());
        }
    }
    Ok((comment, target))
}

/// A comment as the comment pages show it: author, date and rendered body.
async fn comment_for_page(state: &AppState, comment: &Comment) -> serde_json::Value {
    let author_name = state
        .users()
        .find_by_id(comment.author_id)
        .await
        .ok()
        .flatten()
        .map(|u| u.shown_name().to_string());
    serde_json::json!({
        "id": comment.id,
        "created": comment.created,
        "author_name": author_name,
        "subject": comment.subject,
        "body_html": render_comment_body(comment),
                "tombstone": comment.tombstone,
    })
}

/// Render `comment-page.html` inside the site theme.
///
/// One template for the three pages, switched on `mode`, so a theme overrides
/// all three in one place.
async fn render_comment_page(
    state: &AppState,
    session: &Session,
    path: &str,
    status: StatusCode,
    mut context: tera::Context,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    // The page's own heading is its <title> too.
    if let Some(title) = context.get("page_title").cloned() {
        context.insert("title", &title);
    }
    crate::routes::helpers::inject_site_context(state, session, &mut context, path).await;
    let template = state
        .theme()
        .resolve_template(&["comment-page"])
        .unwrap_or_else(|| "comment-page.html".to_string());
    match state.theme().tera().render(&template, &context) {
        Ok(html) => (status, axum::response::Html(html)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render a comment page");
            crate::routes::helpers::render_server_error("Failed to render the page")
        }
    }
}

/// The refusal a signed-in viewer gets for a comment page they may not use.
fn comment_page_forbidden(message: &str) -> axum::response::Response {
    crate::routes::helpers::render_forbidden(message)
}

/// The reply form for an item, or for one comment on it.
///
/// GET /comment/reply/{item_id} and GET /comment/reply/{item_id}/{parent_id}
///
/// A page of its own, as Drupal's `comment/reply/<nid>` is: the item page's
/// Reply link leads here, so replying works without JavaScript and an old
/// link to the reply form still has somewhere to go. The form posts to the
/// comment route, which redirects back to the item.
///
/// A refused submission of the comment form comes back here, showing
/// `values` and `errors` with a `422`. A preview ([`preview_page`]) comes
/// back here too, with `preview`, the comment as it would be posted, shown
/// above the form.
async fn reply_page(
    state: &AppState,
    session: &Session,
    item_id: Uuid,
    parent_id: Option<Uuid>,
    values: CommentFormValues<'_>,
    errors: &[crate::form::ValidationError],
    preview: Option<serde_json::Value>,
) -> axum::response::Response {
    let viewer = crate::routes::item::get_user_context(session, state).await;
    let path = match parent_id {
        Some(parent) => format!("/comment/reply/{item_id}/{parent}"),
        None => format!("/comment/reply/{item_id}"),
    };
    if !viewer.authenticated {
        // Signed out: the login form, which brings the visitor back here.
        return axum::response::IntoResponse::into_response(axum::response::Redirect::to(
            &format!("/user/login?destination={}", urlencoding::encode(&path)),
        ));
    }
    let target = match viewable_item(state, &viewer, item_id).await {
        Ok(target) => target,
        Err(refusal) => return refusal,
    };
    if !viewer.can("post comments") {
        return comment_page_forbidden("You are not authorized to post comments.");
    }
    if settings_for_item(state, &target.item).await.mode
        != crate::content::comment_settings::CommentMode::Open
    {
        return comment_page_forbidden("Comments are closed for this item.");
    }
    let parent = match parent_id {
        Some(parent_id) => match viewable_comment(state, &viewer, parent_id).await {
            Ok((parent, _)) if parent.item_id == item_id => Some(parent),
            Ok(_) => return crate::routes::helpers::render_not_found(),
            Err(refusal) => return refusal,
        },
        None => None,
    };

    let mut context = tera::Context::new();
    context.insert("mode", "reply");
    context.insert(
        "page_title",
        &crate::i18n::text(
            if parent.is_some() {
                "Reply to comment"
            } else {
                "Add new comment"
            },
            &[],
        ),
    );
    if let Some(parent) = &parent {
        context.insert("comment", &comment_for_page(state, parent).await);
    }
    if let Some(preview) = &preview {
        context.insert("preview", preview);
    }
    context.insert("item_title", &target.item.title);
    context.insert("item_path", &target.item_path);
    let form = build_comment_form(item_id, parent_id, values, false, &target.item_path);
    match super::admin_form::render_as(state, session, &viewer, form, errors).await {
        Ok(html) => context.insert("comment_form", &html),
        Err(refusal) => return refusal,
    }
    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    render_comment_page(state, session, &path, status, context).await
}

async fn reply_to_item(
    State(state): State<AppState>,
    session: Session,
    Path(item_id): Path<Uuid>,
) -> axum::response::Response {
    reply_page(
        &state,
        &session,
        item_id,
        None,
        CommentFormValues::default(),
        &[],
        None,
    )
    .await
}

async fn reply_to_comment(
    State(state): State<AppState>,
    session: Session,
    Path((item_id, parent_id)): Path<(Uuid, Uuid)>,
) -> axum::response::Response {
    reply_page(
        &state,
        &session,
        item_id,
        Some(parent_id),
        CommentFormValues::default(),
        &[],
        None,
    )
    .await
}

/// The signed-in viewer and a comment they may perform `operation` on, or the
/// page that refuses them.
async fn comment_for_operation(
    state: &AppState,
    session: &Session,
    id: Uuid,
    operation: &str,
) -> Result<(crate::tap::UserContext, Comment, PageTarget), axum::response::Response> {
    let user = crate::routes::helpers::require_login(state, session).await?;
    let viewer = user_context_for(state, &user).await;
    let (comment, target) = viewable_comment(state, &viewer, id).await?;
    let allowed = state
        .comments()
        .check_access(&comment, operation, &viewer)
        .await
        .unwrap_or(false);
    if !allowed {
        return Err(comment_page_forbidden(match operation {
            "edit" => "You are not authorized to edit this comment.",
            _ => "You are not authorized to delete this comment.",
        }));
    }
    Ok((viewer, comment, target))
}

/// The edit form for a comment, `comment_edit`, showing `body` and `subject`.
fn build_edit_form(
    comment: &Comment,
    target: &PageTarget,
    body: &str,
    subject: &str,
) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new("comment_edit")
        .action(format!("/comment/{}/edit", comment.id))
        .attribute("class", "comment-form")
        .element(
            "subject",
            FormElement::textfield()
                .title("Subject (optional)")
                .max_length(crate::models::comment::SUBJECT_MAX_CHARS)
                .default_value(subject)
                .weight(0),
        )
        .element(
            "body",
            FormElement::textarea(8)
                .title("Comment")
                .default_value(body)
                .weight(1),
        )
        .element(
            "op",
            FormElement::submit("Save")
                .suffix(cancel_link(&format!(
                    "{}#comment-{}",
                    target.item_path, comment.id
                )))
                .weight(100),
        )
}

/// The delete confirmation form for a comment, `comment_delete`.
fn build_delete_form(comment: &Comment, target: &PageTarget) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new("comment_delete")
        .action(format!("/comment/{}/delete", comment.id))
        .attribute("class", "comment-delete-form")
        .element(
            "warning",
            FormElement::markup(
                "<p>Are you sure you want to delete this comment? Any replies to it will be \
                 deleted too. This action cannot be undone.</p>",
            )
            .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Delete")
                .suffix(cancel_link(&format!(
                    "{}#comment-{}",
                    target.item_path, comment.id
                )))
                .weight(100),
        )
}

/// Render the edit page for `comment`, its form showing `body`, `subject`
/// and `errors`.
#[allow(clippy::too_many_arguments)]
async fn render_edit_page(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    comment: &Comment,
    target: &PageTarget,
    body: &str,
    subject: &str,
    errors: &[crate::form::ValidationError],
) -> axum::response::Response {
    let mut context = tera::Context::new();
    context.insert("mode", "edit");
    context.insert("page_title", &crate::i18n::text("Edit comment", &[]));
    context.insert("comment", &comment_for_page(state, comment).await);
    context.insert("item_title", &target.item.title);
    context.insert("item_path", &target.item_path);
    let form = build_edit_form(comment, target, body, subject);
    match super::admin_form::render_as(state, session, viewer, form, errors).await {
        Ok(html) => context.insert("comment_form", &html),
        Err(refusal) => return refusal,
    }
    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    render_comment_page(
        state,
        session,
        &format!("/comment/{}/edit", comment.id),
        status,
        context,
    )
    .await
}

/// The edit form for a comment.
///
/// GET /comment/{id}/edit
///
/// For the comment's author with `edit own comments`, and for anyone with
/// `administer comments`. The moderation screen's edit form, with its status
/// control, stays the administrator's; this one edits the text only.
async fn edit_page(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    let (viewer, comment, target) = match comment_for_operation(&state, &session, id, "edit").await
    {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    render_edit_page(
        &state,
        &session,
        &viewer,
        &comment,
        &target,
        &comment.body,
        comment.subject.as_deref().unwrap_or(""),
        &[],
    )
    .await
}

/// Save an edited comment.
///
/// POST /comment/{id}/edit
async fn edit_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    axum::Form(pairs): axum::Form<Vec<(String, String)>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let posted = crate::content::submission::PostedForm(pairs);
    let (viewer, comment, target) = match comment_for_operation(&state, &session, id, "edit").await
    {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let body = posted.get("body").unwrap_or_default().to_string();
    // The form always carries the field's full, current value rather than a
    // partial change, so an empty subject clears it.
    let subject_field = posted.get("subject").unwrap_or_default().to_string();
    let mut errors = Vec::new();
    let subject = validate_subject(Some(&subject_field));
    match &subject {
        Ok(subject) => {
            if require_subject_or_body(subject.as_deref(), &body).is_err() {
                errors.push(crate::form::ValidationError::field(
                    "body",
                    NoSubjectOrBody::MESSAGE,
                ));
            }
        }
        Err(_) => errors.push(crate::form::ValidationError::form(format!(
            "Subject cannot exceed {SUBJECT_MAX_CHARS} characters."
        ))),
    }
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "comment_edit",
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => {
            return render_edit_page(
                &state,
                &session,
                &viewer,
                &comment,
                &target,
                &body,
                &subject_field,
                &errors,
            )
            .await;
        }
    };
    let Ok(subject) = subject else {
        return crate::routes::helpers::render_server_error("Failed to update the comment");
    };
    let input = UpdateComment {
        body: Some(body),
        body_format: None,
        status: None,
        subject: Some(subject),
    };
    match state.comments().update(id, input, &viewer).await {
        Ok(Some(updated)) => {
            state
                .forms()
                .submitted(
                    &form_state,
                    &posted,
                    None,
                    &super::item_form::tap_state(&state, &viewer),
                )
                .await;
            axum::response::Redirect::to(&format!(
                "{}#comment-{id}",
                with_query(
                    &comment_location(&state, &updated).await,
                    "comment",
                    "updated"
                )
            ))
            .into_response()
        }
        Ok(None) => crate::routes::helpers::render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to update comment");
            crate::routes::helpers::render_server_error("Failed to update the comment")
        }
    }
}

/// The confirmation page before a comment is deleted.
///
/// GET /comment/{id}/delete
///
/// For the comment's author with `delete own comments`, and for anyone with
/// `administer comments`. Deleting takes the comment's replies with it, as
/// Drupal's does, and the page says so.
async fn delete_page(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    let (viewer, comment, target) =
        match comment_for_operation(&state, &session, id, "delete").await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
    render_delete_page(&state, &session, &viewer, &comment, &target, &[]).await
}

/// Render the delete confirmation for `comment`, its form showing `errors`.
async fn render_delete_page(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    comment: &Comment,
    target: &PageTarget,
    errors: &[crate::form::ValidationError],
) -> axum::response::Response {
    let mut context = tera::Context::new();
    context.insert("mode", "delete");
    context.insert("page_title", &crate::i18n::text("Delete comment", &[]));
    context.insert("comment", &comment_for_page(state, comment).await);
    context.insert("item_title", &target.item.title);
    context.insert("item_path", &target.item_path);
    let form = build_delete_form(comment, target);
    match super::admin_form::render_as(state, session, viewer, form, errors).await {
        Ok(html) => context.insert("comment_form", &html),
        Err(refusal) => return refusal,
    }
    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    render_comment_page(
        state,
        session,
        &format!("/comment/{}/delete", comment.id),
        status,
        context,
    )
    .await
}

/// Delete a comment, once confirmed.
///
/// POST /comment/{id}/delete
async fn delete_submit(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    axum::Form(pairs): axum::Form<Vec<(String, String)>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let posted = crate::content::submission::PostedForm(pairs);
    let (viewer, comment, target) =
        match comment_for_operation(&state, &session, id, "delete").await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "comment_delete",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => {
            return render_delete_page(&state, &session, &viewer, &comment, &target, &errors).await;
        }
    };
    match state.comments().delete(id, &viewer).await {
        Ok(true) => {
            state
                .forms()
                .submitted(
                    &form_state,
                    &posted,
                    None,
                    &super::item_form::tap_state(&state, &viewer),
                )
                .await;
            axum::response::Redirect::to(&format!("{}?comment=deleted#comments", target.item_path))
                .into_response()
        }
        Ok(false) => crate::routes::helpers::render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, "failed to delete comment");
            crate::routes::helpers::render_server_error("Failed to delete the comment")
        }
    }
}

/// The query a comment permalink passes on: what just happened to it.
#[derive(Debug, Deserialize)]
pub struct PermalinkQuery {
    /// `posted`, `pending` or `updated`; anything else is dropped.
    pub comment: Option<String>,
}

/// A comment's own address.
///
/// GET /comment/{id}
///
/// Redirects to the item, on the page of the thread that holds the comment,
/// at the comment. comment-post.js goes here after a comment is posted, with
/// `?comment=posted`, so the writer sees their comment and the confirmation
/// whichever page of a long thread it landed on. An id that is not one, a
/// comment that does not exist and one the viewer may not see are all 404.
async fn permalink(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Query(query): Query<PermalinkQuery>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Ok(id) = id.parse::<Uuid>() else {
        return crate::routes::helpers::render_not_found();
    };
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let comment = match viewable_comment(&state, &viewer, id).await {
        Ok((comment, _)) => comment,
        Err(refusal) => return refusal,
    };
    let mut target = comment_location(&state, &comment).await;
    if let Some(outcome) = query
        .comment
        .as_deref()
        .filter(|o| matches!(*o, "posted" | "pending" | "updated"))
    {
        target = with_query(&target, "comment", outcome);
    }
    axum::response::Redirect::to(&format!("{target}#comment-{id}")).into_response()
}

/// The comment pages, served while `trovato_comments` is enabled.
pub fn router() -> Router<AppState> {
    use axum::routing::get;
    Router::new()
        .route("/comment/{id}", get(permalink))
        .route("/comment/reply/{item_id}", get(reply_to_item))
        .route(
            "/comment/reply/{item_id}/{parent_id}",
            get(reply_to_comment),
        )
        .route("/comment/{id}/edit", get(edit_page).post(edit_submit))
        .route("/comment/{id}/delete", get(delete_page).post(delete_submit))
}

// =============================================================================
// Notification helpers
// =============================================================================

/// Whether a status change should mail the content author.
///
/// The rule is "on becoming visible", not "on being created". A comment created
/// straight to published notifies (`previous` is `None`); a comment approved out
/// of the review queue notifies; re-saving an already published comment does
/// not, so an edit or a re-approval cannot mail the author twice; and a comment
/// entering any non-visible status — held, hidden, marked spam — never notifies.
///
/// The author commenting on their own content never notifies either, which is
/// the one part of this rule that predates moderation.
pub(crate) fn should_notify_on_publish(
    previous: Option<i16>,
    new: i16,
    comment_author: uuid::Uuid,
    item_author: uuid::Uuid,
) -> bool {
    let becomes_visible = CommentStatus::from_i16(new).is_some_and(CommentStatus::is_visible);
    let was_visible = previous
        .and_then(CommentStatus::from_i16)
        .is_some_and(CommentStatus::is_visible);

    becomes_visible && !was_visible && comment_author != item_author
}

/// What a comment notification needs besides the comment: loaded before the
/// write, so the message can be queued inside the write's transaction (BG18).
pub(crate) struct CommentMail {
    to: String,
    site_name: String,
    action_url: String,
    item_title: String,
    item_author_id: uuid::Uuid,
    commenter_name: String,
}

/// Load what [`comment_notification`] needs to mail `item`'s author, or `None`
/// when there is no mail to send: mail is not configured, the site has turned
/// the notice off ([`crate::models::comment::notify_authors`]), or the author
/// is gone or has no address.
///
/// Both notice paths, a comment posted visible here and a held one approved
/// in `routes::admin`, come through this, so the setting is read in one place.
pub(crate) async fn comment_mail_context(
    state: &AppState,
    item: &crate::models::Item,
    commenter_name: Option<&str>,
) -> Option<CommentMail> {
    // No notice without a mail service.
    state.email()?;
    if !crate::models::comment::notify_authors(state.db()).await {
        return None;
    }
    let author = match state.users().find_by_id(item.author_id).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            tracing::debug!("comment notification: author not found");
            return None;
        }
        Err(e) => {
            tracing::warn!(error = %e, "comment notification: failed to load author");
            return None;
        }
    };
    let to = author.mail_address()?.to_string();
    let site_name = crate::models::SiteConfig::site_name(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());
    Some(CommentMail {
        to,
        site_name,
        // The item's own blog address (hosted tenancy part 5).
        action_url: format!("{}/item/{}", state.base_url(), item.id),
        item_title: item.title.clone(),
        item_author_id: item.author_id,
        commenter_name: commenter_name.unwrap_or("Someone").to_string(),
    })
}

/// What the notification quotes of `comment`: its body, at most 500 bytes,
/// or its subject when it has no body, so a subject only comment is not
/// quoted as an empty block. Walks back to a char boundary: a multi-byte
/// character straddling byte 500 would panic a bare slice.
fn mail_preview(comment: &Comment) -> &str {
    let text = if comment.body.trim().is_empty() {
        comment.subject.as_deref().unwrap_or_default()
    } else {
        comment.body.as_str()
    };
    if text.len() <= 500 {
        return text;
    }
    let mut end = 500;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The notification mailing the content author that `comment` has just become
/// visible, or `None` when [`should_notify_on_publish`] says it has not.
/// `previous` is the status before the change, `None` for a new comment.
///
/// One message per comment: the dedupe key makes a second approval, or a
/// retried request, queue nothing.
pub(crate) fn comment_notification(
    tera: &tera::Tera,
    ctx: &CommentMail,
    comment: &Comment,
    previous: Option<i16>,
) -> Option<crate::services::email::NewMail> {
    if !should_notify_on_publish(
        previous,
        comment.status,
        comment.author_id,
        ctx.item_author_id,
    ) {
        return None;
    }
    // The comment's own subject when it has one; otherwise the mail's own
    // subject text, as it has always read.
    let subject = comment
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("New comment on \"{}\" at {}", ctx.item_title, ctx.site_name));

    let preview = mail_preview(comment);

    let mut context = tera::Context::new();
    context.insert("site_name", &ctx.site_name);
    context.insert("commenter_name", &ctx.commenter_name);
    context.insert("content_title", &ctx.item_title);
    context.insert("comment_text", preview);
    context.insert("action_url", &ctx.action_url);
    context.insert("subject", &subject);

    match crate::services::email_templates::render(tera, "comment_notification", &context) {
        Ok((html, text)) => {
            let message = crate::services::email::NewMail::notification(
                "comment_notification",
                &ctx.to,
                &subject,
                &text,
            )
            .html(html)
            .dedupe(format!("comment-published:{}", comment.id));
            // A notification that cannot be sent (an author address the mail
            // library will not parse) must not cost the commenter their comment.
            match message.validate() {
                Ok(()) => Some(message),
                Err(e) => {
                    tracing::warn!(error = %e, comment_id = %comment.id, "comment notification cannot be sent; comment kept");
                    None
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "comment notification: failed to render template");
            None
        }
    }
}

// =============================================================================
// Router
// =============================================================================

/// The comment JSON API, under `/api/v1` ([`super::api`]), served while
/// `trovato_comments` is enabled.
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("comments")
        .get(
            "/item/{id}/comments",
            list_item_comments,
            doc("List an item's comments in thread order")
                .query("include", "`author` to embed each comment's author")
                .paged(50, 100),
        )
        .post(
            "/item/{id}/comments",
            create_comment,
            doc("Post a comment on an item (JSON or form body; CSRF token)"),
        )
        .get("/comment/{id}", get_comment, doc("Get a comment"))
        .put("/comment/{id}", update_comment, doc("Edit a comment"))
        .delete("/comment/{id}", delete_comment, doc("Delete a comment"))
        .plugin("trovato_comments")
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// BG27fa: where each comment of a page sits in the nested lists, for a
    /// page starting at the top, one starting inside a thread, and a jump past
    /// the depth cap.
    #[test]
    fn thread_places_open_and_close_the_reply_lists() {
        for (depths, places) in [
            (
                &[0, 1, 2, 1, 0][..],
                &[(true, 0), (true, 0), (false, 1), (false, 1), (false, 0)][..],
            ),
            (&[2, 3, 0], &[(true, 0), (false, 1), (false, 0)]),
            (&[3, 2, 3], &[(false, 0), (true, 0), (false, 1)]),
            (&[6, 7, 9], &[(true, 0), (true, 0), (false, 2)]),
        ] {
            assert_eq!(thread_places(depths), places, "{depths:?}");
        }
    }

    const UNPUBLISHED: i16 = 0;
    const PUBLISHED: i16 = 1;
    const PENDING: i16 = 2;
    const SPAM: i16 = 3;

    fn commenter() -> Uuid {
        Uuid::from_u128(1)
    }

    fn item_author() -> Uuid {
        Uuid::from_u128(2)
    }

    fn form(pairs: &[(&str, &str)]) -> CommentSubmission {
        CommentSubmission::from_form(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }

    /// A form submission carries its CSRF token in the body, because an HTML form
    /// cannot set a header. That is why posting the rendered form used to fail.
    #[test]
    fn a_form_submission_takes_its_csrf_token_from_the_body() {
        let submission = form(&[("body", "Hello"), ("_token", "token-value")]);

        assert_eq!(submission.body, "Hello");
        assert_eq!(
            submission.posted.as_ref().and_then(|p| p.get("_token")),
            Some("token-value")
        );
        assert!(
            submission.wants_redirect,
            "a browser posting a form wants a page, not JSON"
        );
    }

    /// `_csrf` (deprecated, removed in 0.107.0) is read only when there is no
    /// `_token`: a submission carrying `_token` is the pipeline's, so a wrong
    /// `_token` cannot be rescued by a second field.
    #[test]
    fn the_old_csrf_field_is_an_alias_only_when_there_is_no_token() {
        let legacy = form(&[("body", "Hello"), ("_csrf", "old")]);
        assert_eq!(
            legacy_csrf_token(legacy.posted.as_ref().unwrap()),
            Some("old")
        );

        let both = form(&[("_token", "new"), ("_csrf", "old")]);
        assert_eq!(legacy_csrf_token(both.posted.as_ref().unwrap()), None);

        let empty_token = form(&[("_token", ""), ("_csrf", "old")]);
        assert_eq!(
            legacy_csrf_token(empty_token.posted.as_ref().unwrap()),
            None,
            "an empty `_token` is still a `_token`, refused by the pipeline"
        );

        let neither = form(&[("body", "Hello")]);
        assert_eq!(legacy_csrf_token(neither.posted.as_ref().unwrap()), None);
    }

    /// A failed thread template is logged once per template per process.
    #[test]
    fn a_failed_thread_template_is_logged_once_per_template() {
        let first = format!("elements/comments-{}.html", Uuid::now_v7().simple());
        let second = format!("elements/comments-{}.html", Uuid::now_v7().simple());
        assert!(first_thread_failure(&first));
        assert!(!first_thread_failure(&first), "the second failure is quiet");
        assert!(first_thread_failure(&second), "another template is its own");
    }

    /// A failed thread is logged at `error` with the template and Tera's
    /// message, and only the first time for that template.
    #[test]
    fn a_failed_thread_is_logged_at_error_once_with_the_template_and_message() {
        #[derive(Clone, Default)]
        struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
            type Writer = Captured;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let template = format!("elements/comments-{}.html", Uuid::now_v7().simple());
        let error = tera::Error::msg("Variable `csrf_token` not found in context");
        let viewer = crate::tap::UserContext::anonymous();
        tracing::subscriber::with_default(subscriber, || {
            thread_render_failed(&template, &error, &viewer);
            thread_render_failed(&template, &error, &viewer);
        });

        let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = log.lines().filter(|l| l.contains(&template)).collect();
        assert_eq!(lines.len(), 1, "logged once per template, log was:\n{log}");
        assert!(lines[0].contains("ERROR"), "at error, log was:\n{log}");
        assert!(
            lines[0].contains("Variable `csrf_token` not found in context"),
            "with Tera's message, log was:\n{log}"
        );
    }

    /// The notice is for whoever can fix the site, and names the template
    /// escaped; everyone else gets nothing in the thread's place.
    #[test]
    fn a_failed_thread_tells_an_administrator_and_no_one_else() {
        let error = tera::Error::msg("Variable `csrf_token` not found");
        let template = format!("elements/<comments>-{}.html", Uuid::now_v7().simple());

        let administrator = crate::tap::UserContext::administrator(Uuid::nil(), Vec::new());
        let notice = thread_render_failed(&template, &error, &administrator);
        assert!(notice.contains("This site's comment template failed to render: "));
        assert!(notice.contains("&lt;comments&gt;"), "{notice}");
        assert!(notice.contains("See the site log."));

        let site_administrator = crate::tap::UserContext::authenticated(
            Uuid::from_u128(8),
            vec![THREAD_FAILURE_AUDIENCE.to_string()],
        );
        assert!(
            thread_render_failed(&template, &error, &site_administrator)
                .contains("comment template failed to render"),
            "holding `administer site` is enough, without being the administrator"
        );

        let member = crate::tap::UserContext::authenticated(
            Uuid::from_u128(7),
            vec!["post comments".to_string()],
        );
        assert_eq!(thread_render_failed(&template, &error, &member), "");
        assert_eq!(
            thread_render_failed(&template, &error, &crate::tap::UserContext::anonymous()),
            ""
        );
    }

    /// The reply field is an empty hidden input on a top-level comment, and ""
    /// means "no parent" rather than a malformed UUID.
    #[test]
    fn an_empty_parent_id_field_is_no_parent() {
        for value in ["", "   "] {
            let submission = form(&[("body", "Hello"), ("parent_id", value)]);
            assert_eq!(
                submission.parent_id, None,
                "{value:?} must not be read as a parent"
            );
        }
    }

    #[test]
    fn a_parent_id_field_is_read_when_it_holds_one() {
        let parent = Uuid::now_v7();
        let submission = form(&[("body", "Hello"), ("parent_id", &parent.to_string())]);

        assert_eq!(submission.parent_id, Some(parent));
    }

    /// A missing `_token` still routes to the form check rather than falling
    /// through to the header one, so a form post cannot skip CSRF by omitting the
    /// field.
    #[test]
    fn a_form_submission_without_a_token_still_checks_the_body() {
        let submission = form(&[("body", "Hello")]);

        assert!(submission.posted.is_some());
        assert_eq!(
            submission.posted.as_ref().and_then(|p| p.get("_token")),
            None
        );
    }

    fn mailed(subject: Option<&str>, body: &str) -> Comment {
        Comment {
            tombstone: false,
            id: Uuid::nil(),
            item_id: Uuid::nil(),
            parent_id: None,
            author_id: commenter(),
            subject: subject.map(str::to_string),
            body: body.to_string(),
            body_format: NEW_COMMENT_FORMAT.to_string(),
            status: PUBLISHED,
            created: 0,
            changed: 0,
            depth: 0,
        }
    }

    /// The notice quotes the body, or the subject of a comment that has only
    /// a subject, never an empty block.
    #[test]
    fn the_notice_quotes_the_body_or_else_the_subject() {
        assert_eq!(
            mail_preview(&mailed(Some("Hello"), "<p>Body</p>")),
            "<p>Body</p>"
        );
        assert_eq!(mail_preview(&mailed(Some("Hello"), "")), "Hello");
        assert_eq!(mail_preview(&mailed(Some("Hello"), "  ")), "Hello");
        assert_eq!(mail_preview(&mailed(None, "Body")), "Body");
        let long = "é".repeat(300);
        assert_eq!(mail_preview(&mailed(None, &long)).len(), 500);
    }

    /// A blank body renders as nothing, so the templates print no empty
    /// body wrapper for a comment with only a subject.
    #[test]
    fn a_blank_body_renders_as_nothing() {
        assert_eq!(render_body(NEW_COMMENT_FORMAT, ""), "");
        assert_eq!(render_body(NEW_COMMENT_FORMAT, " \n "), "");
        assert!(render_body(NEW_COMMENT_FORMAT, "Text").contains("Text"));
    }

    /// The behaviour the defect was about: a comment created into the review
    /// queue must not mail the content author. Under a hold-for-review default
    /// the old code mailed the full text of every held comment, including the
    /// ones moderation exists to catch.
    #[test]
    fn a_comment_created_into_the_queue_does_not_notify() {
        for status in [PENDING, SPAM, UNPUBLISHED] {
            assert!(
                !should_notify_on_publish(None, status, commenter(), item_author()),
                "status {status} must not notify on create"
            );
        }
    }

    /// A site that publishes immediately still notifies on create, which is what
    /// it did before.
    #[test]
    fn a_comment_created_published_notifies() {
        assert!(should_notify_on_publish(
            None,
            PUBLISHED,
            commenter(),
            item_author()
        ));
    }

    /// Approving out of the queue is where the mail belongs.
    #[test]
    fn approving_a_held_comment_notifies() {
        for previous in [PENDING, SPAM, UNPUBLISHED] {
            assert!(
                should_notify_on_publish(Some(previous), PUBLISHED, commenter(), item_author()),
                "{previous} -> published must notify"
            );
        }
    }

    /// Re-saving an already published comment must not mail again, so an edit or
    /// a second approval cannot double-notify.
    #[test]
    fn re_publishing_an_already_published_comment_does_not_notify() {
        assert!(!should_notify_on_publish(
            Some(PUBLISHED),
            PUBLISHED,
            commenter(),
            item_author()
        ));
    }

    /// Leaving published never notifies either.
    #[test]
    fn hiding_a_comment_does_not_notify() {
        for status in [UNPUBLISHED, PENDING, SPAM] {
            assert!(
                !should_notify_on_publish(Some(PUBLISHED), status, commenter(), item_author()),
                "published -> {status} must not notify"
            );
        }
    }

    /// Predates moderation and still holds: nobody is told about their own
    /// comment on their own content.
    #[test]
    fn the_content_author_commenting_on_their_own_item_does_not_notify() {
        assert!(!should_notify_on_publish(
            None,
            PUBLISHED,
            item_author(),
            item_author()
        ));
        assert!(!should_notify_on_publish(
            Some(PENDING),
            PUBLISHED,
            item_author(),
            item_author()
        ));
    }

    /// A status this build does not know is not visible, so it cannot notify —
    /// the same fail-closed reading the read paths use.
    #[test]
    fn an_unknown_status_does_not_notify() {
        assert!(!should_notify_on_publish(
            None,
            99,
            commenter(),
            item_author()
        ));
        assert!(!should_notify_on_publish(
            Some(99),
            99,
            commenter(),
            item_author()
        ));
        // Unknown -> published is a transition into visible, and does notify.
        assert!(should_notify_on_publish(
            Some(99),
            PUBLISHED,
            commenter(),
            item_author()
        ));
    }
}
