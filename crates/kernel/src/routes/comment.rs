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
use crate::content::InvalidFieldValues;
use crate::content::comment_kind::{
    CommentFields, CommentItem, CommentNotice, CommentRefused, JudgedAs, NewComment, ThreadCursor,
    ThreadOrder,
};
use crate::content::comment_settings::{MAX_NUMBERED_PAGE, page_shown, pages_of};
use crate::error::AppError;
use crate::models::comment::normalize_subject;
use crate::models::{Comment, CommentStatus, UpdateComment};
use crate::pagination::{Page, PageParams};
use crate::routes::comment_fields::{self, FieldForm};
use crate::routes::helpers::{PageId, require_csrf_header, require_login_json, user_context_for};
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

/// What a save refused that whoever is at a comment form can put right: the
/// rules of the comment type, or a file the body names that they may not view.
/// `None` for any other failure.
pub(crate) fn form_refusal(e: &anyhow::Error) -> Option<Vec<crate::form::ValidationError>> {
    if let Some(denied) = e.downcast_ref::<crate::content::WriteDenied>() {
        return Some(vec![crate::form::ValidationError::form(denied.to_string())]);
    }
    // The type took another field, or lost one, since the form was built, or a guard
    // of fields fails.
    if let Some(
        refused @ (CommentRefused::UnknownField
        | CommentRefused::Format
        | CommentRefused::Unavailable),
    ) = e.downcast_ref::<CommentRefused>()
    {
        return Some(vec![crate::form::ValidationError::form(
            refused.to_string(),
        )]);
    }
    e.downcast_ref::<InvalidFieldValues>().map(field_errors)
}

/// What the rules of the comment type refused, as the errors of a comment
/// form: the item's title is the form's Subject.
pub(crate) fn field_errors(refused: &InvalidFieldValues) -> Vec<crate::form::ValidationError> {
    use crate::form::ValidationError;
    refused
        .0
        .iter()
        .map(|v| {
            if crate::content::constraints::is_form_level(v.code) {
                return ValidationError::form(v.message.clone());
            }
            let element = match v.element.as_deref().unwrap_or(&v.field) {
                "title" => "subject",
                element => element,
            };
            ValidationError::field(element, v.message.clone())
        })
        .collect()
}

/// What a comment form was posted with for the fields its type adds, and what
/// is wrong with it: a value that is none for its field, and what the rules of
/// the comment type refuse of the subject, the body and those fields together,
/// before the form is checked as a whole. A rule that cannot be asked is
/// logged, and the save asks it again.
pub(crate) async fn form_problems(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    fields: &FieldForm,
    posted: &crate::content::submission::PostedForm,
    comment: Option<Uuid>,
) -> (CommentFields, Vec<crate::form::ValidationError>) {
    let (values, unread) = match fields.read(state, viewer, posted).await {
        Ok(values) => (values, Vec::new()),
        Err(errors) => (None, errors),
    };
    let judged = match comment {
        Some(id) => JudgedAs::Edit(id, fields.links()),
        None => JudgedAs::New(fields.item_type()),
    };
    let refused = state
        .items()
        .comment_problems(
            posted.get("subject"),
            posted.get("body").unwrap_or_default(),
            values.clone(),
            judged,
            viewer,
        )
        .await;
    let mut errors = match refused {
        Ok(refused) => refused.as_ref().map(field_errors).unwrap_or_default(),
        Err(e) => form_refusal(&e).unwrap_or_else(|| {
            tracing::error!(error = %e, "failed to check a comment against its type");
            Vec::new()
        }),
    };
    // Values that could not be read were not there to judge: what the rules
    // say of those fields is not what is wrong with them.
    if !unread.is_empty() {
        errors.retain(|e| {
            !e.field
                .as_deref()
                .is_some_and(|element| fields.holds(element))
        });
        errors.extend(unread);
    }
    (values, errors)
}

/// The JSON API's answer to a refused comment write: the comment's own
/// refusals as they have always read, and what any item save answers for the
/// rest, a 422 naming each value its type's rules refuse.
fn write_error(e: anyhow::Error, context: &'static str) -> AppError {
    let Some(refused) = e.downcast_ref::<CommentRefused>() else {
        return super::item::write_error(e, context);
    };
    let status = match refused {
        CommentRefused::HostNotFound => StatusCode::NOT_FOUND,
        CommentRefused::Closed => StatusCode::FORBIDDEN,
        CommentRefused::Denied => {
            return AppError::with_status(
                StatusCode::FORBIDDEN,
                "You do not have permission to post comments",
            );
        }
        CommentRefused::ParentNotFound
        | CommentRefused::ParentElsewhere
        | CommentRefused::TooDeep
        | CommentRefused::NoHost
        | CommentRefused::Fixed
        | CommentRefused::UnknownStatus
        | CommentRefused::UnknownField => StatusCode::BAD_REQUEST,
        CommentRefused::Format => StatusCode::FORBIDDEN,
        CommentRefused::LiveOnly | CommentRefused::NoCommentType => StatusCode::CONFLICT,
        CommentRefused::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    };
    AppError::with_status(status, refused.to_string())
}

/// `tap_form_validate` for a JSON request, with the values the form `form_id`
/// posts: a plugin that refuses a comment on the form refuses it here too. Its
/// first error is the 400's message, as on the item API.
async fn validate_json(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    form_id: &str,
    values: serde_json::Value,
) -> Result<(), AppError> {
    let values = values.as_object().cloned().unwrap_or_default();
    let errors = state
        .forms()
        .validate_submission(
            form_id,
            &values,
            None,
            &super::item_form::tap_state(state, viewer),
        )
        .await;
    match errors.into_iter().next() {
        Some(first) => Err(AppError::with_status(
            StatusCode::BAD_REQUEST,
            first.message,
        )),
        None => Ok(()),
    }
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
    /// The fields the comment's type adds, by name: those the viewer may see.
    /// Absent when there is none.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

impl CommentResponse {
    /// `comment` as the API shows it, with `fields` for those of its type's own
    /// fields the viewer may see.
    fn of(
        comment: CommentItem,
        author: Option<AuthorInfo>,
        fields: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        let comment = comment.comment;
        Self {
            body_html: render_comment_body(&comment),
            id: comment.id,
            item_id: comment.item_id,
            parent_id: comment.parent_id,
            author_id: comment.author_id,
            author,
            subject: comment.subject,
            body: comment.body,
            status: comment.status,
            created: comment.created,
            changed: comment.changed,
            depth: comment.depth,
            fields,
        }
    }

    /// [`Self::of`] for one comment, asking what `viewer` may see of it.
    async fn of_one(
        state: &AppState,
        viewer: &crate::tap::UserContext,
        comment: CommentItem,
        author: Option<AuthorInfo>,
    ) -> Self {
        let fields = comment_fields::values(state, viewer, std::slice::from_ref(&comment))
            .await
            .pop()
            .unwrap_or_default();
        Self::of(comment, author, fields)
    }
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
    /// body, by the rule of the comment type.
    #[serde(default)]
    pub body: String,
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub subject: Option<String>,
    /// Values for the fields the comment type adds, by name.
    #[serde(default)]
    pub fields: CommentFields,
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
    /// Values for the fields the comment's type adds, by name: one it does not
    /// name stays as it is, and a null takes a value away.
    #[serde(default)]
    pub fields: CommentFields,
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
///   because the caller is a browser following a form submission.
#[derive(Debug, Default, Clone)]
pub struct CommentSubmission {
    /// Comment text.
    pub body: String,
    /// Optional plain text subject, from whichever encoding carried it.
    pub subject: Option<String>,
    /// Parent comment, for a threaded reply.
    pub parent_id: Option<Uuid>,
    /// Values for the fields the comment type adds: a JSON request's, and a
    /// form's once it was checked.
    pub fields: CommentFields,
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
            fields: None,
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
            fields: request.fields,
            posted: None,
            wants_redirect: false,
        })
    }
}

/// What a comment form shows: the subject and body to fill in, and on the
/// item page the reply controls `comment-reply.js` and `comment-post.js` use.
#[derive(Default)]
struct CommentFormValues<'a> {
    subject: &'a str,
    body: &'a str,
    /// The submission the form is shown again for, which holds what was typed
    /// into the fields the comment type adds.
    posted: Option<&'a crate::content::submission::PostedForm>,
    /// Those fields as that submission was read: `None` for a form not posted yet.
    fields: Option<FieldForm>,
}

impl<'a> CommentFormValues<'a> {
    /// What `submission`, posted as `posted` and read as `fields`, holds.
    fn posted(
        submission: &'a CommentSubmission,
        posted: &'a crate::content::submission::PostedForm,
        fields: Option<FieldForm>,
    ) -> Self {
        Self {
            subject: submission.subject.as_deref().unwrap_or_default(),
            body: &submission.body,
            posted: Some(posted),
            fields,
        }
    }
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
    // Not required: a subject alone is a comment too, by the rule of the
    // comment type, checked on submit.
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
                FormElement::markup(format!(
                    r#"<span id="replying-to" class="replying-indicator" hidden>{} <span id="reply-parent-id"></span> <button type="button" class="cancel-reply">{}</button></span>"#,
                    crate::i18n::html("Replying to comment", &[]),
                    crate::i18n::html("Cancel", &[])
                ))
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
        r#"<a href="{}" class="button">{}</a>"#,
        crate::routes::helpers::html_escape(href),
        crate::i18n::html("Cancel", &[])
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
    let item = state.items().load_shown(item_id).await.map_err(|e| {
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

    // The window of the thread, in thread order: where it starts is found by
    // walking the keys before it, and only its own comments are read.
    let failed = |e: anyhow::Error| AppError::internal_ctx(e, "list comments");
    let window = paging.window(50, 100);
    let comments = state.comments();
    let total = comments.count(item_id).await.map_err(failed)?;
    let skip = usize::try_from(window.offset).unwrap_or(usize::MAX);
    let start = comments
        .page_start(item_id, ThreadOrder::OldestFirst, skip)
        .await
        .map_err(failed)?;
    let data = if skip > 0 && start.is_none() {
        Vec::new()
    } else {
        let limit = usize::try_from(window.per_page).unwrap_or(1);
        comments
            .thread(item_id, ThreadOrder::OldestFirst, start.as_ref(), limit)
            .await
            .map_err(failed)?
            .comments
    };
    let page = Page::new(data, u64::try_from(total).unwrap_or(0), window);

    // Build response with optional author info
    let mut comment_responses = Vec::with_capacity(page.data.len());
    let mut author_cache: std::collections::HashMap<Uuid, AuthorInfo> =
        std::collections::HashMap::new();

    let (total, window) = (page.total, (page.page, page.per_page));
    let fields = comment_fields::values(&state, &user, &page.data).await;
    for (comment, fields) in page.data.into_iter().zip(fields) {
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

        comment_responses.push(CommentResponse::of(comment, author, fields));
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
    let mut asked = None;
    let checked = match &posted {
        Some(posted) => {
            let viewer = crate::routes::item::get_user_context(&session, &state).await;
            // What the comment type refuses, said on the form beside whatever
            // else the pipeline finds.
            let fields = FieldForm::of_new(
                &state,
                &viewer,
                &comment_type_for(&state, item_id).await,
                Some(posted),
            )
            .await;
            let (values, rule) = form_problems(&state, &viewer, &fields, posted, None).await;
            submission.fields = values;
            let checked = super::admin_form::check_as(
                &state,
                &session,
                &viewer,
                posted,
                "comment_form",
                rule,
            )
            .await;
            match checked {
                // Preview: the comment as it would be posted, above the form
                // still holding it. Nothing is written.
                Ok(_) if posted.get(PREVIEW_BUTTON).is_some() => {
                    let values = CommentFormValues::posted(&submission, posted, Some(fields));
                    return preview_page(&state, &session, &viewer, item_id, &submission, values)
                        .await;
                }
                Ok(form_state) => {
                    asked = Some(fields);
                    Some(Ok((form_state, viewer)))
                }
                Err(Ok(errors)) => {
                    let values = CommentFormValues::posted(&submission, posted, Some(fields));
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
        Some(Err(refusal)) => Err(NotPosted::Answer(refusal)),
        Some(Ok((form_state, viewer))) => {
            let written = submission.clone();
            let result =
                create_comment_inner(&state, &session, &headers, item_id, submission, true).await;
            // What only the save finds (a value another comment has) is said on
            // the form too, which keeps what was written.
            if let Err(NotPosted::OnForm(errors)) = &result
                && let Some(posted) = &posted
            {
                let values = CommentFormValues::posted(&written, posted, asked);
                return reply_page(
                    &state,
                    &session,
                    item_id,
                    written.parent_id,
                    values,
                    errors,
                    None,
                )
                .await;
            }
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
    }
    .map_err(|refused| match refused {
        NotPosted::Answer(error) => error,
        NotPosted::OnForm(errors) => {
            AppError::bad_request(errors.first().map_or("Bad request", |e| e.message.as_str()))
        }
    });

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
    values: CommentFormValues<'_>,
) -> axum::response::Response {
    // The fields its type adds, as they would be read once posted.
    let written = CommentItem::preview(
        comment_type_for(state, item_id).await,
        submission.fields.clone(),
    );
    let drawn = comment_fields::shown(state, viewer, std::slice::from_ref(&written)).await;
    let fields = drawn.comments.first().cloned().unwrap_or_default();
    let preview = serde_json::json!({

        "author_name": viewer.name(),
        "created": chrono::Utc::now().timestamp(),
        "subject": normalize_subject(submission.subject.as_deref()),
        "body_html": render_body(NEW_COMMENT_FORMAT, &submission.body),
        "fields": fields.fields,
        "fields_html": fields.html,
    });
    reply_page(
        state,
        session,
        item_id,
        submission.parent_id,
        values,
        &[],
        Some((preview, drawn)),
    )
    .await
}

/// The item's own address, for the post-submit redirect and the comment
/// page's own links back to the item ([`super::helpers::item_path`]).
async fn item_path_for(state: &AppState, item_id: Uuid) -> String {
    super::helpers::item_path(state, item_id).await
}

/// Why a comment was not created.
enum NotPosted {
    /// Refused for something its writer can put right on the form it came from.
    OnForm(Vec<crate::form::ValidationError>),
    /// Any other answer.
    Answer(AppError),
}

impl From<AppError> for NotPosted {
    fn from(error: AppError) -> Self {
        Self::Answer(error)
    }
}

/// Create a comment. Shared by both request encodings.
async fn create_comment_inner(
    state: &AppState,
    session: &Session,
    headers: &HeaderMap,
    item_id: Uuid,
    request: CommentSubmission,
    form_checked: bool,
) -> Result<CommentResponse, NotPosted> {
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
        .load_shown(item_id)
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
        return Err(AppError::with_status(StatusCode::NOT_FOUND, "Item not found").into());
    }

    // Only an item effectively open: its own override if it has one
    // (B239), otherwise its type's. Closed shows the thread and takes
    // nothing new; hidden shows nothing. The save asks again; asked here
    // first, so that no plugin hears of a comment that could not be posted.
    let (settings, comment_type) = rules_for_item(state, &item).await;
    if settings.mode != crate::content::comment_settings::CommentMode::Open {
        return Err(write_error(CommentRefused::Closed.into(), "create a comment").into());
    }

    // One loader, one context shape: the same one every read handler in this
    // module gets from `get_user_context`, reached from an already-loaded user.
    let user_ctx = user_context_for(state, &user).await;
    if !user_ctx.can("post comments") {
        return Err(write_error(CommentRefused::Denied.into(), "create a comment").into());
    }
    // The form's plugins were asked with the form.
    if !form_checked {
        let mut values = serde_json::json!({
            "parent_id": request.parent_id,
            "subject": request.subject.as_deref().unwrap_or_default(),
            "body": request.body,
        });
        FieldForm::of_new(state, &user_ctx, &comment_type, None)
            .await
            .as_posted(&request.fields, &mut values);
        validate_json(state, &user_ctx, "comment_form", values).await?;
    }

    let failed = |e| write_error(e, "create a comment");
    let status = state
        .comments()
        .status_of_new_comment(&user_ctx)
        .await
        .map_err(failed)?;
    let input = NewComment {
        host_id: item_id,
        parent_id: request.parent_id,
        subject: request.subject,
        body: Some(request.body),
        body_format: Some(NEW_COMMENT_FORMAT.to_string()),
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
    let notice = match (state.email(), mail_ctx) {
        (Some(email), Some(ctx)) => Some(CommentNotice {
            email,
            build: Box::new(move |_, c| comment_notification(state.theme().tera(), &ctx, c, None)),
        }),
        _ => None,
    };
    let comment = state
        .comments()
        .post(input, request.fields, status, notice, &user_ctx)
        .await
        .map_err(|e| match form_refusal(&e).filter(|_| form_checked) {
            Some(errors) => NotPosted::OnForm(errors),
            None => failed(e).into(),
        })?;

    Ok(CommentResponse::of_one(state, &user_ctx, comment, commenter).await)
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
    let comment = state.comments().load_whole(id).await.map_err(|e| {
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

    // And the comment's own status. A thread is read by it, so the listing never showed a held, unpublished or spam comment; this
    // endpoint returned one to anyone who could see the parent item, one id at
    // a time. The three exceptions are the ones that already exist elsewhere:
    // its author (who has to see what they posted while it waits), an
    // administrator, and a holder of the moderation permission.
    if comment.status != CommentStatus::Published.as_i16() {
        let is_author = user.is_author(comment.author_id);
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

    Ok(Json(
        CommentResponse::of_one(&state, &user, comment, author).await,
    ))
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
    let existing = state.comments().load_whole(id).await.map_err(|e| {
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

    // The comment as the edit form would post it: a key the request leaves out
    // stands at its stored value.
    let mut values = serde_json::json!({
        "subject": request.subject.as_deref().or(existing.subject.as_deref()).unwrap_or_default(),
        "body": request.body.as_deref().unwrap_or(&existing.body),
    });
    if let Some(status) = request.status {
        values["status"] = status.into();
    }
    FieldForm::of_edit(&state, &user_ctx, &existing, None)
        .await
        .as_posted(&request.fields, &mut values);
    validate_json(&state, &user_ctx, "comment_edit", values).await?;

    let input = UpdateComment {
        body: request.body,
        body_format: None,
        status: request.status,
        // `None` when the JSON carried no `subject` key at all, which leaves it
        // alone; an empty one clears it.
        subject: request.subject.map(|raw| normalize_subject(Some(&raw))),
    };

    let comment = state
        .comments()
        .update_with(id, input, request.fields, None, None, &user_ctx)
        .await
        .map_err(|e| write_error(e, "update a comment"))?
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

    Ok(Json(
        CommentResponse::of_one(&state, &user_ctx, comment, author).await,
    ))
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

    validate_json(&state, &user_ctx, "comment_delete", serde_json::json!({})).await?;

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
    rules_for_type(state, item_type).await.0
}

/// [`settings_for_type`], and the comment type its settings name.
async fn rules_for_type(
    state: &AppState,
    item_type: &str,
) -> (crate::content::comment_settings::CommentSettings, String) {
    let row = crate::models::ItemType::find_by_type(state.db(), item_type)
        .await
        .ok()
        .flatten();
    let settings = row.as_ref().map(|t| &t.settings);
    (
        crate::content::comment_settings::CommentSettings::of(settings),
        crate::content::comment_fields::type_of(settings).to_string(),
    )
}

/// The type a new comment on item `item_id` is of, for a form posted to it: the
/// kernel's own for an item that is not there, which the form's page answers.
async fn comment_type_for(state: &AppState, item_id: Uuid) -> String {
    match state.items().load_shown(item_id).await {
        Ok(Some(item)) => state.content_types().comment_type_of(&item.item_type).await,
        _ => crate::content::comment_kind::COMMENT_TYPE.to_string(),
    }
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
/// in SQL, `crate::search::entries`, which reads the same column directly).
pub(crate) async fn settings_for_item(
    state: &AppState,
    item: &crate::models::Item,
) -> crate::content::comment_settings::CommentSettings {
    rules_for_item(state, item).await.0
}

/// [`settings_for_item`], and the type a new comment on `item` is of.
async fn rules_for_item(
    state: &AppState,
    item: &crate::models::Item,
) -> (crate::content::comment_settings::CommentSettings, String) {
    let (mut settings, comment_type) = rules_for_type(state, &item.item_type).await;
    settings.mode = crate::content::comment_settings::effective_mode(
        item.comment_mode.as_deref(),
        settings.mode,
    );
    (settings, comment_type)
}

/// Where a page of a thread is read: `path`, with the cursor it starts at and
/// its number, which only the pager reads.
fn thread_address(path: &str, start: Option<&ThreadCursor>, number: Option<usize>) -> String {
    let Some(start) = start else {
        return path.to_string();
    };
    // A cursor is digits, lower case letters and `.`, `/`, `~`, `-`: nothing a
    // query has to encode.
    let address = with_query(path, "after", &start.to_param());
    match number {
        Some(number) => with_query(&address, "page", &number.to_string()),
        None => address,
    }
}

/// What an item page's address says of its thread.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ThreadPlace<'a> {
    /// `?after=`: the cursor the page starts at.
    pub after: Option<&'a str>,
    /// `?page=`: the page's number. Beside a cursor it is what the pager
    /// shows; alone it is an address of before the cursors, which
    /// [`numbered_page`] answers.
    pub page: Option<usize>,
}

/// Where `?page=N` alone goes: the address of that page by its cursor, for a
/// permanent redirect. Page 200 is the last one found, and a larger number is
/// the first page. `None` when the item's thread has no second page, where the
/// parameter is some other list's on the page, or nobody's.
///
/// `query` is the request's query; what else it says is kept.
pub(crate) async fn numbered_page(
    state: &AppState,
    item: &crate::models::Item,
    path: &str,
    place: ThreadPlace<'_>,
    query: &str,
) -> Option<String> {
    let (None, Some(asked), Some(comments)) =
        (place.after, place.page, state.comments_if_enabled())
    else {
        return None;
    };
    let settings = settings_for_item(state, item).await;
    if settings.mode == crate::content::comment_settings::CommentMode::Hidden {
        return None;
    }
    let found = async {
        let pages = pages_of(comments.count(item.id).await?, settings.per_page);
        if pages < 2 {
            return anyhow::Ok(None);
        }
        let page = page_shown(asked, pages);
        let skip = (page - 1) * settings.per_page;
        let start = comments.page_start(item.id, settings.order(), skip).await?;
        Ok(Some(start))
    };
    let start = match found.await {
        Ok(found) => found?,
        Err(e) => {
            tracing::warn!(item_id = %item.id, error = %e, "failed to find a page of a comment thread");
            return None;
        }
    };
    let mut kept = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key != "page" && key != "after" {
            kept.append_pair(&key, &value);
        }
    }
    let kept = kept.finish();
    let path = if kept.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{kept}")
    };
    // The number as it was asked, which the pager holds to the thread's own: a
    // longer list on the page may be at it.
    Some(thread_address(&path, start.as_ref(), Some(asked)))
}

/// Add `key=value` to a path that may already carry a query string.
fn with_query(path: &str, key: &str, value: &str) -> String {
    let separator = if path.contains('?') { '&' } else { '?' };
    format!("{path}{separator}{key}={value}")
}

/// Where a comment is read: its item's address, on the page of the thread
/// that holds it (`?after=` and its cursor, from the second page on).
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
    match comments
        .page_of(
            comment,
            settings.order(),
            settings.per_page,
            MAX_NUMBERED_PAGE,
        )
        .await
    {
        Ok(Some(page)) => thread_address(&item_path, page.start.as_ref(), page.number),
        // Not one a visitor sees: the start of the thread.
        Ok(None) => item_path,
        Err(e) => {
            tracing::warn!(comment_id = %comment.id, error = %e, "failed to find a comment's page");
            item_path
        }
    }
}

/// A comment thread as an item page shows it.
#[derive(Debug, Default)]
pub(crate) struct Thread {
    /// Its markup.
    pub html: String,
    /// The stylesheets the fields of its comments need in the page.
    pub stylesheets: Vec<String>,
    /// The scripts they need.
    pub scripts: Vec<String>,
}

/// Render the comment thread and form for an item page.
///
/// Its HTML is empty when there is nothing to show: comments disabled,
/// or comments hidden for the item's type. A template that failed to render is
/// [`thread_render_failed`]: a notice for whoever can fix it, nothing for
/// anyone else. An item page must not fail because its comment section did.
///
/// The type's comment settings decide the rest: closed shows the thread and
/// no form; the thread is threaded or flat, oldest or newest first, and paged
/// at the type's count (50 unless it says otherwise), each page starting at the
/// cursor its address carries. The pager numbers up to
/// [`MAX_NUMBERED_PAGE`] pages; a longer thread has a link to the next page
/// (`comment_next`) and to the first (`comment_first`).
///
/// `elements/comments.html` existed before this and was rendered by nothing —
/// the only comment template any route used was the admin one. It is resolved
/// through the theme engine, so a theme can override it.
///
/// `notice` is the line naming the site's privacy notice
/// ([`crate::services::privacy_notice::form_line`]), which the form shows.
pub(crate) async fn render_thread(
    state: &AppState,
    session: &Session,
    item: &crate::models::Item,
    viewer: &crate::tap::UserContext,
    current_path: &str,
    outcome: Option<&str>,
    place: ThreadPlace<'_>,
    notice: Option<crate::form::FormElement>,
) -> Thread {
    use crate::content::comment_settings::CommentMode;

    let Some(comments) = state.comments_if_enabled() else {
        return Thread::default();
    };

    let (settings, comment_type) = rules_for_item(state, item).await;
    if settings.mode == CommentMode::Hidden {
        return Thread::default();
    }

    let order = settings.order();
    let after = place
        .after
        .and_then(|text| ThreadCursor::from_param(order, text));
    let read = async {
        let thread = comments
            .thread(item.id, order, after.as_ref(), settings.per_page)
            .await?;
        // A thread with no comment at all, or a cursor past its end.
        let total = match thread.total {
            Some(total) => total,
            None if after.is_none() => 0,
            None => comments.count(item.id).await?,
        };
        anyhow::Ok((total, thread))
    };
    let (total, thread) = match read.await {
        Ok(read) => read,
        Err(e) => {
            tracing::warn!(item_id = %item.id, error = %e, "failed to load comments for item page");
            return Thread::default();
        }
    };
    let pages = pages_of(total, settings.per_page);
    let page = match (&after, place.page) {
        (None, _) => 1,
        (Some(_), Some(page)) => page.clamp(1, pages),
        // A cursor without a number is past the numbered pages.
        (Some(_), None) => (MAX_NUMBERED_PAGE + 1).min(pages),
    };
    let numbered = pages <= MAX_NUMBERED_PAGE;
    let next = thread.next.as_ref().filter(|_| !numbered).map(|next| {
        let number = (place.page.is_some() || after.is_none()).then_some(page + 1);
        thread_address(current_path, Some(next), number)
    });
    let first = (!numbered && after.is_some()).then(|| current_path.to_string());
    let shown = thread.comments.as_slice();
    // The fields their types add, read and decided once for the page.
    let drawn = comment_fields::shown(state, viewer, shown).await;

    // Author names, one cached lookup per distinct author on this page.
    // An author's name links to their account page when this viewer may read
    // it (B156): an active account, and `access user profiles`.
    let may_read_profiles = viewer.is_network_admin()
        || viewer.has_permission(super::user_profile::ACCESS_USER_PROFILES)
        || viewer.has_permission("administer users");
    let depth_of = |comment: &Comment| if settings.threaded { comment.depth } else { 0 };
    // What a reply answers, for "In reply to": the author of the comment it
    // answers when that comment is on this page (`Some(Some)`), and
    // `Some(None)` when it is on an earlier page, whose author would cost a
    // lookup this page does not otherwise make. Only this page's comments
    // are indexed, never the whole thread. The kernel's template says it
    // from depth 4, where the indent stops; a theme that stacks shallower
    // replies as siblings says it from depth 1.
    let on_page: std::collections::HashMap<Uuid, Uuid> =
        shown.iter().map(|c| (c.id, c.author_id)).collect();
    let answered = |comment: &Comment| {
        comment
            .parent_id
            .filter(|_| depth_of(comment) >= 1)
            .map(|parent| on_page.get(&parent).copied())
    };
    let mut names: std::collections::HashMap<Uuid, String> = std::collections::HashMap::new();
    let mut linked: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    for author in shown.iter().map(|comment| comment.author_id) {
        if !names.contains_key(&author)
            && let Ok(Some(user)) = state.users().find_by_id(author).await
        {
            if may_read_profiles && user.is_active() && !user.is_service() {
                linked.insert(user.id);
            }
            names.insert(author, user.shown_name().to_string());
        }
    }
    let depths: Vec<i16> = shown.iter().map(|comment| depth_of(comment)).collect();
    let places = thread_places(&depths).into_iter().zip(threads(&depths));

    // Edit and Delete links where the pages behind them would let the viewer
    // in, decided from the permissions already loaded: no query per comment.
    let rendered: Vec<serde_json::Value> = shown
        .iter()
        .zip(&drawn.comments)
        .zip(places)
        .map(|((comment, extra), ((replies_follow, lists_closed), (thread_replies, ends_thread)))| {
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
                "fields": extra.fields,
                "fields_html": extra.html,
                "tombstone": comment.tombstone,
                "can_edit": crate::services::comment::permission_allows(comment, "edit", viewer),
                "can_delete": crate::services::comment::permission_allows(comment, "delete", viewer),
                "in_reply_to": answered(comment).flatten().and_then(|author| names.get(&author)),
                "in_reply_to_earlier_page": answered(comment).is_some_and(|author| author.is_none()),
                "replies_follow": replies_follow,
                "lists_closed": lists_closed,
                "thread_replies": thread_replies,
                "ends_thread": ends_thread,
            })
        })
        .collect();

    // Posting is what the create route will actually allow, asked the same way.
    let open = settings.mode == CommentMode::Open;
    let can_comment = open && viewer.authenticated && viewer.can("post comments");

    let mut context = tera::Context::new();
    context.insert("comments", &rendered);
    context.insert("total", &total);
    context.insert("item_id", &item.id);
    context.insert("comments_open", &open);
    context.insert("can_comment", &can_comment);
    context.insert("can_reply", &can_comment);
    context.insert("user_logged_in", &viewer.authenticated);
    context.insert("current_path", &current_path);
    context.insert("comment_outcome", &outcome);
    context.insert("comment_page", &page);
    context.insert("comment_pages", &pages);
    context.insert("comment_next", &next);
    context.insert("comment_first", &first);
    if can_comment {
        // Built through the forms pipeline, only for a viewer who can post.
        // The form posts its own `_token`; the JS layer reads the meta tag in
        // the head instead.
        let form = build_comment_form(item.id, None, CommentFormValues::default(), true, "");
        let form = crate::services::privacy_notice::with_line(form, notice, 98);
        let fields = FieldForm::of_new(state, viewer, &comment_type, None).await;
        let form = fields.add_to(state, session, viewer, form, None).await;
        let saved = fields.state();
        match super::admin_form::render_as_with(state, session, viewer, form, &[], saved).await {
            Ok(html) => context.insert("comment_form", &html),
            // `render_as` has logged why; this names the thread without its form.
            Err(_) => tracing::warn!(item_id = %item.id, "failed to display the comment form"),
        }
    }

    let template = state
        .theme()
        .resolve_template(&["elements/comments"])
        .unwrap_or_else(|| "elements/comments.html".to_string());

    let html = match state.theme().tera().render(&template, &context) {
        Ok(html) => html,
        Err(e) => thread_render_failed(&template, &e, viewer),
    };
    Thread {
        html,
        stylesheets: drawn.stylesheets,
        scripts: drawn.scripts,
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

/// For each comment of a page, from the page's depths in thread order: how
/// many replies its thread has on the page when the comment starts one, and
/// whether it is the last reply of a thread that starts on the page. A theme
/// wraps a thread's replies with these.
fn threads(depths: &[i16]) -> Vec<(usize, bool)> {
    let mut threads = vec![(0, false); depths.len()];
    let mut start = None;
    for (n, &depth) in depths.iter().enumerate() {
        if depth == 0 {
            start = Some(n);
        } else if let Some(start) = start {
            threads[start].0 += 1;
            threads[n].1 = depths.get(n + 1).is_none_or(|&next| next == 0);
        }
    }
    threads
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
    let item = match state.items().load_shown(item_id).await {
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

/// Whether the comment pages, and the comment JSON API, show `viewer` the
/// comment `id`: `trovato_comments` is enabled, and the comment is one they
/// may see on an item they may see. What another address asks before it sends
/// the viewer there.
pub(crate) async fn opens_for(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    id: Uuid,
) -> bool {
    state.is_plugin_enabled(crate::plugin::names::COMMENTS)
        && viewable_comment(state, viewer, id).await.is_ok()
}

/// Load a comment the viewer may see on an item they may see.
///
/// A comment that is not published is seen only by its author and a
/// moderator, the rule [`get_comment`] applies.
async fn viewable_comment(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    id: Uuid,
) -> Result<(CommentItem, PageTarget), axum::response::Response> {
    use crate::routes::helpers::{render_not_found, render_server_error};
    let comment = match state.comments().load_whole(id).await {
        Ok(Some(comment)) => comment,
        Ok(None) => return Err(render_not_found()),
        Err(e) => {
            tracing::error!(error = %e, "failed to load comment for a comment page");
            return Err(render_server_error("Failed to load the comment"));
        }
    };
    let target = viewable_item(state, viewer, comment.item_id).await?;
    if comment.status != CommentStatus::Published.as_i16() {
        let is_author = viewer.is_author(comment.author_id);
        if !is_author && !viewer.can("administer comments") {
            return Err(render_not_found());
        }
    }
    Ok((comment, target))
}

/// Give `context` the comment a comment page is about, as `viewer` sees it: its
/// author, date, rendered body and the fields its type adds, with what these
/// need of the page.
async fn insert_comment(
    state: &AppState,
    viewer: &crate::tap::UserContext,
    comment: &CommentItem,
    context: &mut tera::Context,
) {
    let author_name = state
        .users()
        .find_by_id(comment.author_id)
        .await
        .ok()
        .flatten()
        .map(|u| u.shown_name().to_string());
    let drawn = comment_fields::shown(state, viewer, std::slice::from_ref(comment)).await;
    insert_assets(state, context, &drawn);
    let fields = drawn.comments.into_iter().next().unwrap_or_default();
    let shown = serde_json::json!({
        "id": comment.id,
        "created": comment.created,
        "author_name": author_name,
        "subject": comment.subject,
        "body_html": render_comment_body(comment),
        "fields": fields.fields,
        "fields_html": fields.html,
        "tombstone": comment.tombstone,
    });
    context.insert("comment", &shown);
}

/// Give `context` the stylesheets and scripts of `drawn`.
fn insert_assets(state: &AppState, context: &mut tera::Context, drawn: &comment_fields::ShownPage) {
    crate::routes::helpers::merge_page_assets(
        state.theme(),
        context,
        &drawn.stylesheets,
        &drawn.scripts,
        state.runtime().map_tiles.as_ref(),
    );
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
    comment_page_context(state, session, path, &mut context).await;
    draw_comment_page(state, status, &context)
}

/// Fill `context`, which names the page already, in with the site's values.
async fn comment_page_context(
    state: &AppState,
    session: &Session,
    path: &str,
    context: &mut tera::Context,
) {
    // The page's own heading is its <title> too.
    if let Some(title) = context.get("page_title").cloned() {
        context.insert("title", &title);
    }
    crate::routes::helpers::inject_site_context(state, session, context, path).await;
}

/// The page [`comment_page_context`] filled `context` in for.
fn draw_comment_page(
    state: &AppState,
    status: StatusCode,
    context: &tera::Context,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let template = state
        .theme()
        .resolve_template(&["comment-page"])
        .unwrap_or_else(|| "comment-page.html".to_string());
    match state.theme().tera().render(&template, context) {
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
    mut values: CommentFormValues<'_>,
    errors: &[crate::form::ValidationError],
    preview: Option<(serde_json::Value, comment_fields::ShownPage)>,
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
    let (settings, comment_type) = rules_for_item(state, &target.item).await;
    if settings.mode != crate::content::comment_settings::CommentMode::Open {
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
        insert_comment(state, &viewer, parent, &mut context).await;
    }
    if let Some((preview, drawn)) = &preview {
        context.insert("preview", preview);
        insert_assets(state, &mut context, drawn);
    }
    context.insert("item_title", &target.item.title);
    context.insert("item_path", &target.item_path);
    let (posted, fields) = (values.posted, values.fields.take());
    // Before the form, which says where the site's privacy notice is.
    comment_page_context(state, session, &path, &mut context).await;
    let form = build_comment_form(item_id, parent_id, values, false, &target.item_path);
    let notice = crate::services::privacy_notice::form_line(&context);
    let form = crate::services::privacy_notice::with_line(form, notice, 98);
    let fields = match fields {
        Some(fields) => fields,
        None => FieldForm::of_new(state, &viewer, &comment_type, None).await,
    };
    let form = fields.add_to(state, session, &viewer, form, posted).await;
    let saved = fields.state();
    match super::admin_form::render_as_with(state, session, &viewer, form, errors, saved).await {
        Ok(html) => context.insert("comment_form", &html),
        Err(refusal) => return refusal,
    }
    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    draw_comment_page(state, status, &context)
}

async fn reply_to_item(
    State(state): State<AppState>,
    session: Session,
    PageId(item_id): PageId<Uuid>,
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
    PageId((item_id, parent_id)): PageId<(Uuid, Uuid)>,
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

/// The signed-in viewer and a comment they may edit, or the page that refuses them.
///
/// The edit decision alone lets them in, as it does on the API of items: they may not
/// see the item the comment is on, or not this comment on it. The item is given only
/// where they may view it. Who may not edit gets the answers of
/// [`comment_for_operation`].
async fn comment_to_edit(
    state: &AppState,
    session: &Session,
    id: Uuid,
) -> Result<(crate::tap::UserContext, CommentItem, Option<PageTarget>), axum::response::Response> {
    let user = crate::routes::helpers::require_login(state, session).await?;
    let viewer = user_context_for(state, &user).await;
    let comments = state.comments();
    if let Ok(Some(comment)) = comments.load_whole(id).await
        && comments
            .check_access(&comment, "edit", &viewer)
            .await
            .unwrap_or(false)
    {
        let target = viewable_item(state, &viewer, comment.item_id).await.ok();
        return Ok((viewer, comment, target));
    }
    let (viewer, comment, target) = comment_for_operation(state, session, id, "edit").await?;
    Ok((viewer, comment, Some(target)))
}

/// The signed-in viewer and a comment they may perform `operation` on, or the
/// page that refuses them.
async fn comment_for_operation(
    state: &AppState,
    session: &Session,
    id: Uuid,
    operation: &str,
) -> Result<(crate::tap::UserContext, CommentItem, PageTarget), axum::response::Response> {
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

/// The edit form for a comment, `comment_edit`, showing `body` and `subject`; with a
/// way back to `target`, when there is one.
fn build_edit_form(
    comment: &Comment,
    target: Option<&PageTarget>,
    body: &str,
    subject: &str,
) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let mut save = FormElement::submit("Save").weight(100);
    if let Some(target) = target {
        let back = format!("{}#comment-{}", target.item_path, comment.id);
        save = save.suffix(cancel_link(&back));
    }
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
        .element("op", save)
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

/// Render the edit page for `comment`, its form showing what was `posted` in the
/// fields it had, else what is stored, and `errors`. Without a `target`, the item the
/// comment is on, nothing says which that is. `saved` says that a save led here.
#[allow(clippy::too_many_arguments)] // One page's every input; a struct would only rename them.
async fn render_edit_page(
    state: &AppState,
    session: &Session,
    viewer: &crate::tap::UserContext,
    comment: &CommentItem,
    target: Option<&PageTarget>,
    posted: Option<(&crate::content::submission::PostedForm, FieldForm)>,
    errors: &[crate::form::ValidationError],
    saved: bool,
) -> axum::response::Response {
    let (posted, fields) = posted.unzip();
    let mut context = tera::Context::new();
    context.insert("mode", "edit");
    context.insert("page_title", &crate::i18n::text("Edit comment", &[]));
    context.insert("comment_saved", &saved);
    insert_comment(state, viewer, comment, &mut context).await;
    // Empty and not absent, for a theme's own template that prints them unasked.
    context.insert("item_title", target.map_or("", |t| t.item.title.as_str()));
    context.insert("item_path", target.map_or("", |t| t.item_path.as_str()));
    let (body, subject) = match posted {
        Some(posted) => (
            posted.get("body").unwrap_or_default(),
            posted.get("subject").unwrap_or_default(),
        ),
        None => (
            comment.body.as_str(),
            comment.subject.as_deref().unwrap_or_default(),
        ),
    };
    let form = build_edit_form(comment, target, body, subject);
    let fields = match fields {
        Some(fields) => fields,
        None => FieldForm::of_edit(state, viewer, comment, None).await,
    };
    let form = fields.add_to(state, session, viewer, form, posted).await;
    let saved = fields.state();
    match super::admin_form::render_as_with(state, session, viewer, form, errors, saved).await {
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
/// For whoever the edit decision lets edit it ([`comment_to_edit`]): the comment's
/// author with `edit own comments`, and anyone with `administer comments` or `edit any
/// comment`. The moderation screen's edit form, with its status control, stays the
/// administrator's; this one edits the text only.
async fn edit_page(
    State(state): State<AppState>,
    session: Session,
    PageId(id): PageId<Uuid>,
    Query(outcome): Query<EditOutcome>,
) -> axum::response::Response {
    let (viewer, comment, target) = match comment_to_edit(&state, &session, id).await {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let (target, saved) = (
        target.as_ref(),
        outcome.comment.as_deref() == Some("updated"),
    );
    render_edit_page(
        &state,
        &session,
        &viewer,
        &comment,
        target,
        None,
        &[],
        saved,
    )
    .await
}

/// What the address of an edit page says of the save that led there.
#[derive(Debug, Deserialize)]
struct EditOutcome {
    comment: Option<String>,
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
    let (viewer, comment, target) = match comment_to_edit(&state, &session, id).await {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let target = target.as_ref();
    let body = posted.get("body").unwrap_or_default().to_string();
    // The form always carries the field's full, current value rather than a
    // partial change, so an empty subject clears it.
    let subject_field = posted.get("subject").unwrap_or_default().to_string();
    let fields = FieldForm::of_edit(&state, &viewer, &comment, Some(&posted)).await;
    let (values, errors) = form_problems(&state, &viewer, &fields, &posted, Some(id)).await;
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
                target,
                Some((&posted, fields)),
                &errors,
                false,
            )
            .await;
        }
    };
    let input = UpdateComment {
        body: Some(body),
        body_format: None,
        status: None,
        subject: Some(normalize_subject(Some(&subject_field))),
    };
    match state
        .comments()
        .update_with(id, input, values, Some(fields.links()), None, &viewer)
        .await
    {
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
            // Back to the comment where it is read, else to this form.
            let back = match target {
                Some(_) => comment_location(&state, &updated).await,
                None => {
                    let prefix = crate::i18n::request_language_prefix();
                    format!("{prefix}/comment/{id}/edit")
                }
            };
            let back = with_query(&back, "comment", "updated");
            axum::response::Redirect::to(&format!("{back}#comment-{id}")).into_response()
        }
        Ok(None) => crate::routes::helpers::render_not_found(),
        // Refused by the save: a file, or the comment changed since the check.
        Err(e) if let Some(errors) = form_refusal(&e) => {
            render_edit_page(
                &state,
                &session,
                &viewer,
                &comment,
                target,
                Some((&posted, fields)),
                &errors,
                false,
            )
            .await
        }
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
    PageId(id): PageId<Uuid>,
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
    comment: &CommentItem,
    target: &PageTarget,
    errors: &[crate::form::ValidationError],
) -> axum::response::Response {
    let mut context = tera::Context::new();
    context.insert("mode", "delete");
    context.insert("page_title", &crate::i18n::text("Delete comment", &[]));
    insert_comment(state, viewer, comment, &mut context).await;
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
    use crate::routes::routing::{Erase as _, get};
    Router::new()
        .route("/comment/{id}", get(permalink))
        .route("/comment/reply/{item_id}", get(reply_to_item))
        .route(
            "/comment/reply/{item_id}/{parent_id}",
            get(reply_to_comment),
        )
        .route(
            "/comment/{id}/edit",
            get(edit_page).post(edit_submit.erased()),
        )
        .route(
            "/comment/{id}/delete",
            get(delete_page).post(delete_submit.erased()),
        )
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
    let site_name = crate::models::SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());
    Some(CommentMail {
        to,
        site_name,
        // The item's own site address (hosted tenancy part 5).
        action_url: format!("{}/item/{}", state.mail_base_url(), item.id),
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
        .plugin(crate::plugin::names::COMMENTS)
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

    /// A thread that started on an earlier page is not one of this page's.
    #[test]
    fn threads_count_the_replies_of_each_that_starts_on_the_page() {
        assert_eq!(
            threads(&[2, 1, 0, 1, 2, 0, 0, 1]),
            [
                (0, false),
                (0, false),
                (2, false),
                (0, false),
                (0, true),
                (0, false),
                (1, false),
                (0, true)
            ]
        );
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

    /// The forms pipeline the comment route hands a form submission to, with a
    /// database it never reaches: the token check comes before anything is
    /// loaded, and a submission naming no saved state is answered as expired
    /// without a lookup. `FormService::new` asks for a dispatcher and a theme,
    /// so the test builds empty ones.
    fn pipeline_without_a_database() -> crate::form::FormService {
        use crate::plugin::{PluginConfig, PluginRuntime};
        use crate::tap::{TapDispatcher, TapRegistry};
        use std::sync::Arc;

        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody@127.0.0.1:1/none")
            .expect("lazy pool");
        let runtime = PluginRuntime::new(&PluginConfig::default()).expect("plugin runtime");
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = Arc::new(TapDispatcher::new(Arc::new(runtime), registry));
        let templates = tempfile::tempdir().expect("an empty template directory");
        let theme = crate::theme::ThemeEngine::new(
            &[templates.path().to_path_buf()],
            None,
            Default::default(),
        )
        .expect("an empty theme");
        crate::form::FormService::new(pool, dispatcher, Arc::new(theme))
    }

    /// `_csrf` is no longer an alias of `_token` (deprecated in 0.106.0,
    /// removed in 0.108.0). The comment route hands a form submission's fields
    /// to this check unchanged, so this is the whole of its token handling: a
    /// submission carrying the session's live token in `_csrf` alone is refused
    /// exactly as one with no token is, and does not spend the token, which
    /// then passes the check from `_token`. That the `_token` submission goes on
    /// to post a comment, and that the route itself refuses `_csrf`, needs a
    /// database: `comment_site_template_test` posts both through the route.
    #[tokio::test]
    async fn only_the_token_field_passes_the_comment_forms_token_check() {
        use crate::form::ProcessError;

        let session = tower_sessions::Session::new(
            None,
            std::sync::Arc::new(tower_sessions::MemoryStore::default()),
            None,
        );
        let token = crate::form::csrf::generate_csrf_token(&session).await;
        let forms = pipeline_without_a_database();
        let state =
            crate::tap::RequestState::without_services(crate::tap::UserContext::anonymous());
        let check = |submission: CommentSubmission| {
            let forms = &forms;
            let session = &session;
            let state = &state;
            async move {
                let posted = submission.posted.expect("a form submission");
                forms
                    .process(
                        posted.get("_form_build_id").unwrap_or_default(),
                        &posted,
                        session,
                        state,
                        |_| Ok(()),
                    )
                    .await
            }
        };

        for (case, submission) in [
            (
                "`_csrf` alone",
                form(&[("body", "Hello"), ("_csrf", &token)]),
            ),
            (
                "`_csrf` beside a build id",
                form(&[
                    ("body", "Hello"),
                    ("_csrf", &token),
                    ("_form_build_id", "form-build"),
                ]),
            ),
            ("no token", form(&[("body", "Hello")])),
        ] {
            assert!(
                matches!(check(submission).await, Err(ProcessError::Csrf)),
                "{case} must fail the token check"
            );
        }

        // None of the refusals spent the token: posted as `_token`, it passes
        // the token check, and the pipeline goes on to look for the form's
        // saved state, which a submission naming none does not have.
        let posted = check(form(&[("body", "Hello"), ("_token", &token)])).await;
        assert!(
            matches!(&posted, Err(ProcessError::Invalid(errors))
                if errors.iter().any(|e| e.message == crate::form::FORM_EXPIRED)),
            "`_token` must pass the token check, got {posted:?}"
        );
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
        let template = format!("elements/comments-{}.html", Uuid::now_v7().simple());
        let error = tera::Error::msg("Variable `csrf_token` not found in context");
        let viewer = crate::tap::UserContext::anonymous();
        let ((), log) = crate::test_log::capture_logs(tracing::Level::TRACE, || {
            thread_render_failed(&template, &error, &viewer);
            thread_render_failed(&template, &error, &viewer);
        });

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
