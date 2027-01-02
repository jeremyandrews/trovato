//! Building and checking a kernel admin form through `FormService` (B108).
//!
//! The admin screens added for access rules, text formats, appearance and
//! owned vocabularies all do the same two things: build a [`Form`] for the
//! signed-in user (CSRF token, `tap_form_alter`, saved state) and render it,
//! and on submission verify the token and that the saved state is this form's.
//! These two helpers are that, once. [`render_as`] and [`check_as`] are the
//! same two for a form outside the admin pages, whose viewer may be nobody
//! signed in: the login, registration and account forms (B83b).

use axum::response::Response;
use tower_sessions::Session;

use crate::content::submission::PostedForm;
use crate::form::{Form, FormState, ProcessError, ValidationError};
use crate::models::User;
use crate::state::AppState;
use crate::tap::UserContext;

use super::helpers::{render_error, render_server_error};
use crate::i18n::UiMessage;

/// One problem with a submitted hand written admin form, as the error
/// summary and the field show it (`admin/macros/form.html`): `field` is the
/// id of the field it is about (the summary links to it, and the field gets
/// `aria-invalid` and the message), `None` for the form as a whole. The
/// message is translated when the form is shown again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FieldError {
    /// The id of the field the problem is with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// What went wrong and how to put it right.
    #[serde(flatten)]
    pub message: UiMessage,
}

impl FieldError {
    /// A problem with the field whose id is `field`.
    pub fn on(field: &str, message: impl Into<UiMessage>) -> Self {
        Self {
            field: Some(field.to_string()),
            message: message.into(),
        }
    }

    /// A problem with the form as a whole, tied to no one field.
    pub fn form(message: impl Into<UiMessage>) -> Self {
        Self {
            field: None,
            message: message.into(),
        }
    }
}

/// Build `form` for `user` and render it, showing `errors` beside it.
pub async fn render(
    state: &AppState,
    session: &Session,
    user: &User,
    form: Form,
    errors: &[ValidationError],
) -> Result<String, Response> {
    crate::shallow::shallow(render_boxed(state, session, user, form, errors)).await
}

/// `render`'s body, boxed by it (`crate::shallow`).
async fn render_boxed(
    state: &AppState,
    session: &Session,
    user: &User,
    form: Form,
    errors: &[ValidationError],
) -> Result<String, Response> {
    let viewer = super::helpers::user_context_for(state, user).await;
    // The form templates' own words (a select's "- Select -", "Add
    // another") in the viewer's admin language: every form here is an
    // admin form.
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;
    render_in(state, session, &viewer, &text, form, errors).await
}

/// [`render`] of a form that has the fields of an item of `item_type`, `item` or a
/// new one, so that "Add another" knows whose field it adds a value to, and a search of
/// a `Media` field what `media` listed.
#[allow(clippy::too_many_arguments)] // One form, whose item it is and what it shows.
pub(crate) async fn render_for_item(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    form: Form,
    item_type: &str,
    item: Option<uuid::Uuid>,
    media: &super::item_media::FormMedia,
    errors: &[ValidationError],
) -> Result<String, Response> {
    let mut form_state = FormState::new(form.form_id.clone(), "");
    form_state.user_id = Some(viewer.id);
    form_state.item_type = Some(item_type.to_string());
    form_state.item_id = item;
    media.remember(&mut form_state);
    let text = super::admin_nav::AdminText::for_page(state, viewer, "/admin/").await;
    let form = state
        .forms()
        .build(
            form,
            session,
            &super::item_form::tap_state(state, viewer),
            form_state,
        )
        .await
        .map_err(display_failed)?;
    text.scope(|| state.theme().render_form_with_errors(&form, errors))
        .map_err(display_failed)
}

/// [`render`] for a caller that already holds the viewer and the page's
/// admin text, so several forms on one page look them up once.
pub async fn render_in(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    text: &super::admin_nav::AdminText,
    form: Form,
    errors: &[ValidationError],
) -> Result<String, Response> {
    render_in_with(
        state,
        session,
        viewer,
        text,
        form,
        errors,
        Default::default(),
    )
    .await
}

/// [`render_in`], saving `extra` in the form's state ([`build_with`]).
pub(crate) async fn render_in_with(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    text: &super::admin_nav::AdminText,
    form: Form,
    errors: &[ValidationError],
    extra: std::collections::HashMap<String, serde_json::Value>,
) -> Result<String, Response> {
    let form = build_with(state, session, viewer, form, extra).await?;
    text.scope(|| state.theme().render_form_with_errors(&form, errors))
        .map_err(display_failed)
}

/// Build `form` for `viewer`, who may be anonymous, and render it with
/// `errors`: [`render`] for a form outside the admin pages, in the site's
/// language rather than an admin language.
///
/// The saved state names `viewer.id` (the nil id for nobody signed in), so
/// only a submission from the same viewer finds it.
pub async fn render_as(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    form: Form,
    errors: &[ValidationError],
) -> Result<String, Response> {
    render_as_with(state, session, viewer, form, errors, Default::default()).await
}

/// [`render_as`], saving `extra` in the form's state ([`build_with`]).
pub(crate) async fn render_as_with(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    form: Form,
    errors: &[ValidationError],
    extra: std::collections::HashMap<String, serde_json::Value>,
) -> Result<String, Response> {
    let form = build_with(state, session, viewer, form, extra).await?;
    state
        .theme()
        .render_form_with_errors(&form, errors)
        .map_err(display_failed)
}

/// Render a Log out form (`/user/logout`) carrying `token` and nothing else
/// the endpoint would ignore.
///
/// Log out checks only its CSRF token: it has nothing for a plugin to
/// validate, and `tap_user_logout` is how a plugin hears of it. So this form
/// is drawn by the one form renderer but not built through `FormService`,
/// and saves no form state that nothing would read: a signed-in page view
/// would otherwise write a row for the header's Log out button every time.
pub fn render_logout(state: &AppState, mut form: Form, token: String) -> anyhow::Result<String> {
    form.token = token;
    form.form_build_id.clear();
    state.theme().render_form(&form)
}

/// `form` through `FormService::build` for `viewer`, without rendering it: the
/// step [`render_in`] and [`render_as`] share. `extra` is saved in the form's
/// state, where [`check`] hands
/// it back with the submission of this one build: for a value a later step
/// must keep exactly as an earlier step checked it.
pub(crate) async fn build_with(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    form: Form,
    extra: std::collections::HashMap<String, serde_json::Value>,
) -> Result<Form, Response> {
    let mut form_state = FormState::new(form.form_id.clone(), "");
    form_state.user_id = Some(viewer.id);
    form_state.extra = extra;
    state
        .forms()
        .build(
            form,
            session,
            &super::item_form::tap_state(state, viewer),
            form_state,
        )
        .await
        .map_err(display_failed)
}

/// The page a form that could not be built or rendered gets.
fn display_failed(e: anyhow::Error) -> Response {
    tracing::error!(error = %e, "failed to build a form");
    render_server_error("The form could not be displayed.")
}

/// Check a submission of the form `form_id`: its CSRF token, and that the
/// saved state it names was built for `user` and is that form. `extra` errors
/// (the caller's own validation) are returned with any a plugin adds through
/// `tap_form_validate`.
///
/// On success it returns the saved form state, which the caller hands to
/// [`submitted`] once the submission is saved.
/// `Err(Ok(errors))` is a submission to show again with its errors;
/// `Err(Err(response))` is a refusal to send as is.
pub async fn check(
    state: &AppState,
    session: &Session,
    user: &User,
    posted: &PostedForm,
    form_id: &str,
    extra: Vec<ValidationError>,
) -> Result<FormState, Result<Vec<ValidationError>, Response>> {
    let viewer = super::helpers::user_context_for(state, user).await;
    check_as(state, session, &viewer, posted, form_id, extra).await
}

/// Tell plugins `user`'s submission of the form [`check`] passed was saved:
/// `tap_form_submit`, once, after the save, so a plugin never hears of a
/// submission the save refused.
pub async fn submitted(state: &AppState, user: &User, form_state: &FormState, posted: &PostedForm) {
    let viewer = super::helpers::user_context_for(state, user).await;
    state
        .forms()
        .submitted(
            form_state,
            posted,
            None,
            &super::item_form::tap_state(state, &viewer),
        )
        .await;
}

/// The answer to a submission [`check`] refused with errors, for a form with
/// no fields to show them beside (a delete, clone or row action button):
/// a page saying what was wrong. The errors can only be a plugin's
/// `tap_form_validate` refusal or an expired form, and the first must reach
/// the admin as written, not as "expired", which a reload would not mend.
pub fn refused(errors: &[ValidationError]) -> Response {
    if errors.is_empty()
        || errors
            .iter()
            .any(|e| e.field.is_none() && e.message == crate::form::FORM_EXPIRED)
    {
        return render_error("The form has expired. Reload the page and try again.");
    }
    let message = errors
        .iter()
        .map(|e| e.message.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    render_error(&message)
}

/// [`check`] for a submission from `viewer`, who may be anonymous, as
/// [`render_as`] built it. On success it returns the saved form state, which
/// the caller hands to `FormService::submitted` once the submission is saved.
pub async fn check_as(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    posted: &PostedForm,
    form_id: &str,
    extra: Vec<ValidationError>,
) -> Result<FormState, Result<Vec<ValidationError>, Response>> {
    crate::shallow::shallow(check_as_boxed(
        state, session, viewer, posted, form_id, extra,
    ))
    .await
}

/// `check_as`'s body, boxed by it (`crate::shallow`).
async fn check_as_boxed(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    posted: &PostedForm,
    form_id: &str,
    extra: Vec<ValidationError>,
) -> Result<FormState, Result<Vec<ValidationError>, Response>> {
    let judge = |_: &FormState| {
        if extra.is_empty() { Ok(()) } else { Err(extra) }
    };
    check_with(state, session, viewer, posted, form_id, judge)
        .await
        .map(|(form_state, ())| form_state)
}

/// [`check_as`] with the caller's own validation run on the saved form state, which
/// says what the form showed: what it makes of the submission is handed back.
pub(crate) async fn check_with<T>(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    posted: &PostedForm,
    form_id: &str,
    judge: impl FnOnce(&FormState) -> Result<T, Vec<ValidationError>>,
) -> Result<(FormState, T), Result<Vec<ValidationError>, Response>> {
    let result = state
        .forms()
        .process(
            posted.get("_form_build_id").unwrap_or_default(),
            posted,
            session,
            &super::item_form::tap_state(state, viewer),
            |form_state| {
                if form_state.form_id != form_id {
                    Err(vec![ValidationError::form(crate::form::FORM_EXPIRED)])
                } else {
                    judge(form_state)
                }
            },
        )
        .await;
    match result {
        Ok(checked) => Ok(checked),
        Err(refused) => Err(to_show_again(refused)),
    }
}

/// The errors a refused submission is shown again with, or the answer to one that cannot
/// be: its form has expired.
#[allow(clippy::result_large_err)]
pub(crate) fn to_show_again(refused: ProcessError) -> Result<Vec<ValidationError>, Response> {
    match refused {
        ProcessError::Csrf => Err(render_error(
            "Invalid or expired form token. Please try again.",
        )),
        ProcessError::Invalid(errors)
            if errors
                .iter()
                .any(|e| e.field.is_none() && e.message == crate::form::FORM_EXPIRED) =>
        {
            Err(render_error(
                "The form has expired. Reload the page and try again.",
            ))
        }
        ProcessError::Invalid(errors) => Ok(errors),
    }
}
