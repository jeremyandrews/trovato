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

/// The form every row action button belongs to (a list's Delete): one
/// build per page, shared by every row ([`row_forms`]).
pub const ROW_FORM_ID: &str = "admin_row_action";

/// The form the confirmation page offers (`routes::admin_confirm`). It
/// stands in for the form that asked: [`check`] for that form accepts it.
pub const CONFIRM_FORM_ID: &str = "admin_confirm";

/// The confirm form's saved state names the form it confirms under this key.
pub const CONFIRMS: &str = "confirms";

/// One row's action button: a form of its own, posting to `action`.
#[derive(Debug, Clone)]
pub struct RowForm {
    /// Where the button posts.
    pub action: String,
    /// The button's text and accessible name, translated ("Delete About us").
    pub label: String,
    /// The question the confirmation page asks, translated; `None` posts
    /// straight to `action` without asking.
    pub question: Option<String>,
    /// The button's classes.
    pub class: String,
    /// Fields the button sends with it.
    pub hidden: Vec<(String, String)>,
}

impl RowForm {
    /// A Delete button that asks `question` first.
    pub fn delete(action: impl Into<String>, label: impl Into<String>, question: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            label: label.into(),
            question: Some(question.into()),
            class: "link-button link-button--danger".to_string(),
            hidden: Vec::new(),
        }
    }

    /// The same button with `class` in place of the link look.
    #[must_use]
    pub fn class(mut self, class: impl Into<String>) -> Self {
        self.class = class.into();
        self
    }

    /// The same button sending `name=value` too.
    #[must_use]
    pub fn hidden(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.hidden.push((name.into(), value.into()));
        self
    }
}

/// Every row's action button on a list page, in order: one form built for
/// `user` (one token, one saved state) and drawn once per row, so a list of
/// fifty rows keeps one state, not fifty. A handler a button posts to checks
/// it with [`check`] and [`ROW_FORM_ID`].
pub async fn row_forms(
    state: &AppState,
    session: &Session,
    user: &User,
    rows: Vec<RowForm>,
) -> Result<Vec<String>, Response> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;
    let base = build_for(
        state,
        session,
        &viewer,
        Form::new(ROW_FORM_ID).action("/admin"),
    )
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (i, row) in rows.into_iter().enumerate() {
        let mut form = base.clone();
        form.action = if row.question.is_some() {
            format!("{}?{}", row.action, super::admin_confirm::CONFIRM_MARKER)
        } else {
            row.action
        };
        form.attributes = Some(serde_json::json!({
            "id": format!("row-action-{}", i + 1),
            "class": "inline-form",
        }));
        let mut hidden = row.hidden;
        if let Some(question) = row.question {
            hidden.push(("_confirm".to_string(), question));
            hidden.push(("_confirm_label".to_string(), row.label.clone()));
        }
        for (weight, (name, value)) in hidden.into_iter().enumerate() {
            form = form.element(
                name.clone(),
                crate::form::FormElement::hidden()
                    .default_value(serde_json::Value::String(value))
                    .attribute("name", name.as_str())
                    .weight(weight as i32),
            );
        }
        form = form.element(
            "op",
            crate::form::FormElement::submit(row.label)
                .attribute("class", row.class)
                .weight(1000),
        );
        let html = text
            .scope(|| state.theme().render_form_with_errors(&form, &[]))
            .map_err(display_failed)?;
        out.push(html);
    }
    Ok(out)
}

/// The confirmation page's form: `fields` posted back to `action` with the
/// button `label`, standing in for the form `confirms`.
pub async fn confirm_form(
    state: &AppState,
    session: &Session,
    user: &User,
    action: &str,
    fields: &[(String, String)],
    label: &str,
    confirms: &str,
) -> Result<String, Response> {
    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, "/admin/").await;
    let mut form = Form::new(CONFIRM_FORM_ID)
        .action(action)
        .attribute("aria-describedby", "confirm-question");
    for (weight, (name, value)) in fields.iter().enumerate() {
        // Each value of a repeated field (ids[]) is a field of its own.
        let key = if form.elements.contains_key(name) {
            format!("{name}#{weight}")
        } else {
            name.clone()
        };
        form = form.element(
            key,
            crate::form::FormElement::hidden()
                .default_value(serde_json::Value::String(value.clone()))
                .attribute("name", name.as_str())
                .weight(weight as i32),
        );
    }
    form = form.element(
        "op",
        crate::form::FormElement::submit(label)
            .attribute("class", "button button--danger")
            .weight(i32::MAX),
    );
    let mut form_state = FormState::new(CONFIRM_FORM_ID, "");
    form_state.user_id = Some(viewer.id);
    form_state
        .extra
        .insert(CONFIRMS.to_string(), serde_json::Value::String(confirms.to_string()));
    let form = state
        .forms()
        .build(form, session, &super::item_form::tap_state(state, &viewer), form_state)
        .await
        .map_err(display_failed)?;
    text.scope(|| state.theme().render_form_with_errors(&form, &[]))
        .map_err(display_failed)
}

/// A GET form (a list's filter, a search) built for `user` and rendered:
/// no token and no saved state, but `tap_form_alter` sees it.
pub async fn render_get(
    state: &AppState,
    session: &Session,
    user: &User,
    form: Form,
) -> Result<String, Response> {
    render(state, session, user, form.method("get"), &[]).await
}

/// Build `form` for `user` and render it, showing `errors` beside it.
pub async fn render(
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
    let form = build_for(state, session, &viewer, form).await?;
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
    let form = build_for(state, session, viewer, form).await?;
    state
        .theme()
        .render_form_with_errors(&form, errors)
        .map_err(display_failed)
}

/// `form` through `FormService::build` for `viewer`.
async fn build_for(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    form: Form,
) -> Result<Form, Response> {
    let mut form_state = FormState::new(form.form_id.clone(), "");
    form_state.user_id = Some(viewer.id);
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

/// Whether the saved `form_state` is the form `form_id`, or the
/// confirmation page's form standing in for it.
fn stands_for(form_state: &FormState, form_id: &str) -> bool {
    form_state.form_id == form_id
        || (form_state.form_id == CONFIRM_FORM_ID
            && form_state.extra.get(CONFIRMS).and_then(|v| v.as_str()) == Some(form_id))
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
/// `Err(Ok(errors))` is a submission to show again with its errors;
/// `Err(Err(response))` is a refusal to send as is.
pub async fn check(
    state: &AppState,
    session: &Session,
    user: &User,
    posted: &PostedForm,
    form_id: &str,
    extra: Vec<ValidationError>,
) -> Result<(), Result<Vec<ValidationError>, Response>> {
    let viewer = super::helpers::user_context_for(state, user).await;
    check_as(state, session, &viewer, posted, form_id, extra)
        .await
        .map(|_| ())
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
    let result = state
        .forms()
        .process(
            posted.get("_form_build_id").unwrap_or_default(),
            posted,
            session,
            &super::item_form::tap_state(state, viewer),
            |form_state| {
                if !stands_for(form_state, form_id) {
                    Err(vec![ValidationError::form(crate::form::FORM_EXPIRED)])
                } else if extra.is_empty() {
                    Ok(())
                } else {
                    Err(extra)
                }
            },
        )
        .await;
    match result {
        Ok((form_state, ())) => Ok(form_state),
        Err(ProcessError::Csrf) => Err(Err(render_error(
            "Invalid or expired form token. Please try again.",
        ))),
        Err(ProcessError::Invalid(errors)) => {
            if errors
                .iter()
                .any(|e| e.field.is_none() && e.message == crate::form::FORM_EXPIRED)
            {
                Err(Err(render_error(
                    "The form has expired. Reload the page and try again.",
                )))
            } else {
                Err(Ok(errors))
            }
        }
    }
}
