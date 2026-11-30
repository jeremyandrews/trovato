//! The site's password policy (B351): minimum length, which character
//! classes it requires, and how long a password may stand before it must be
//! changed.
//!
//! `/admin/config/people/security`, guarded by `administer site` as
//! `/admin/config/site` is. Saving writes `password.policy_changed`
//! (`audit::SecurityEventKind::PasswordPolicyChanged`) with the policy
//! either side.

use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use tower_sessions::Session;

use super::flash;
use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::{PasswordPolicy, PasswordPolicyInput, PolicyChange};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{render_admin_template, render_server_error, require_permission};

/// The page's address, where the form posts.
const PATH: &str = "/admin/config/people/security";

/// The form id of the password policy form.
const FORM_ID: &str = "password_policy_form";

/// What the form shows: the saved policy, or what was just submitted.
#[derive(Debug)]
struct PolicyValues {
    min_length: String,
    require_lowercase: bool,
    require_uppercase: bool,
    require_digit: bool,
    require_symbol: bool,
    max_age_days: String,
}

impl From<PasswordPolicy> for PolicyValues {
    fn from(policy: PasswordPolicy) -> Self {
        Self {
            min_length: policy.min_length.to_string(),
            require_lowercase: policy.require_lowercase,
            require_uppercase: policy.require_uppercase,
            require_digit: policy.require_digit,
            require_symbol: policy.require_symbol,
            max_age_days: policy.max_age_days.to_string(),
        }
    }
}

impl PolicyValues {
    /// The values as `posted`: a checkbox not submitted is off.
    fn posted(posted: &PostedForm) -> Self {
        Self {
            min_length: posted.get("min_length").unwrap_or_default().to_string(),
            require_lowercase: posted.contains("require_lowercase"),
            require_uppercase: posted.contains("require_uppercase"),
            require_digit: posted.contains("require_digit"),
            require_symbol: posted.contains("require_symbol"),
            max_age_days: posted.get("max_age_days").unwrap_or_default().to_string(),
        }
    }
}

/// The password policy form.
fn policy_form(values: &PolicyValues) -> crate::form::Form {
    crate::form::Form::new(FORM_ID)
        .action(PATH)
        .element(
            "min_length",
            FormElement::input("number")
                .title("Minimum length")
                .description(format!(
                    "Characters, not bytes. At least {}.",
                    crate::models::password_policy::MIN_LENGTH_FLOOR
                ))
                .default_value(values.min_length.clone())
                .attribute(
                    "min",
                    crate::models::password_policy::MIN_LENGTH_FLOOR.to_string(),
                )
                .attribute(
                    "max",
                    crate::models::password_policy::MAX_LENGTH.to_string(),
                )
                .required()
                .weight(0),
        )
        .element(
            "require_lowercase",
            FormElement::checkbox()
                .title("Require a lowercase letter")
                .default_value(values.require_lowercase)
                .weight(1),
        )
        .element(
            "require_uppercase",
            FormElement::checkbox()
                .title("Require an uppercase letter")
                .default_value(values.require_uppercase)
                .weight(2),
        )
        .element(
            "require_digit",
            FormElement::checkbox()
                .title("Require a digit")
                .default_value(values.require_digit)
                .weight(3),
        )
        .element(
            "require_symbol",
            FormElement::checkbox()
                .title("Require a symbol")
                .description("Any character that is not a letter or a digit.")
                .default_value(values.require_symbol)
                .weight(4),
        )
        .element(
            "max_age_days",
            FormElement::input("number")
                .title("Maximum age, in days")
                .description(
                    "0 means no limit. Starts counting from when a password is set or \
                     changed; turning this on does not force an existing password to expire \
                     immediately, since it starts counting from today for every account whose \
                     password predates this setting.",
                )
                .default_value(values.max_age_days.clone())
                .attribute("min", "0")
                .required()
                .weight(5),
        )
        .element("op", FormElement::submit("Save password policy").weight(10))
}

/// Parse and check the submitted values, every problem at once. `Ok` only
/// when every field parsed and is in range, so the caller may build
/// [`PasswordPolicyInput`] from it without a fallback for a value this
/// already refused.
fn validate(values: &PolicyValues) -> Result<PasswordPolicyInput, Vec<ValidationError>> {
    let mut errors = Vec::new();

    let min_length = match values.min_length.trim().parse::<usize>() {
        Ok(n) if n < crate::models::password_policy::MIN_LENGTH_FLOOR => {
            errors.push(ValidationError::field(
                "min_length",
                format!(
                    "Minimum length must be at least {}.",
                    crate::models::password_policy::MIN_LENGTH_FLOOR
                ),
            ));
            None
        }
        Ok(n) if n > crate::models::password_policy::MAX_LENGTH => {
            errors.push(ValidationError::field(
                "min_length",
                format!(
                    "Minimum length can be at most {}.",
                    crate::models::password_policy::MAX_LENGTH
                ),
            ));
            None
        }
        Ok(n) => Some(n),
        Err(_) => {
            errors.push(ValidationError::field(
                "min_length",
                "Minimum length must be a number.",
            ));
            None
        }
    };

    let max_age_days = match values.max_age_days.trim().parse::<u32>() {
        Ok(n) => Some(n),
        Err(_) => {
            errors.push(ValidationError::field(
                "max_age_days",
                "Maximum age must be a non-negative number of days.",
            ));
            None
        }
    };

    match (min_length, max_age_days) {
        (Some(min_length), Some(max_age_days)) => Ok(PasswordPolicyInput {
            min_length,
            require_lowercase: values.require_lowercase,
            require_uppercase: values.require_uppercase,
            require_digit: values.require_digit,
            require_symbol: values.require_symbol,
            max_age_days,
        }),
        _ => Err(errors),
    }
}

/// Render the page: the policy form with `values` and `errors`.
async fn render_page(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    values: &PolicyValues,
    errors: &[ValidationError],
) -> Response {
    let html = match admin_form::render(state, session, user, policy_form(values), errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("policy_form", &html);
    context.insert("path", PATH);

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/config/security.html",
        context,
    )
    .await
}

/// GET /admin/config/people/security
async fn security_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    match PasswordPolicy::load(state.db()).await {
        Ok(policy) => render_page(&state, &session, &user, &policy.into(), &[]).await,
        Err(e) => {
            // Shown as the default with the failure named, so saving the form
            // replaces a stored value that does not decode.
            tracing::error!(error = %e, "failed to load the password policy");
            let errors = [ValidationError::form(
                "The saved password policy could not be read, so the defaults are shown. \
                 Saving this form replaces it.",
            )];
            render_page(
                &state,
                &session,
                &user,
                &PasswordPolicy::default().into(),
                &errors,
            )
            .await
        }
    }
}

/// POST /admin/config/people/security
async fn security_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "administer site").await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let values = PolicyValues::posted(&posted);
    let (parsed, errors) = match validate(&values) {
        Ok(input) => (Some(input), Vec::new()),
        Err(errors) => (None, errors),
    };
    let form_state =
        match admin_form::check(&state, &session, &user, &posted, FORM_ID, errors).await {
            Ok(form_state) => form_state,
            Err(Ok(errors)) => return render_page(&state, &session, &user, &values, &errors).await,
            Err(Err(response)) => return response,
        };
    // `admin_form::check` answers `Ok` only when the errors passed to it were
    // empty, which `validate` returns alongside `Some` and never otherwise.
    let Some(input) = parsed else {
        return render_server_error("Failed to save the password policy.");
    };

    // The before value is the one the save itself replaced, read under its
    // lock, so another administrator saving at the same moment cannot put
    // their values in this record.
    let PolicyChange { before, after } = match PasswordPolicy::save(state.db(), input).await {
        Ok(change) => change,
        Err(e) => {
            tracing::error!(error = %e, "failed to save the password policy");
            return render_server_error("Failed to save the password policy.");
        }
    };

    let event = SecurityEvent::new(SecurityEventKind::PasswordPolicyChanged)
        .actor(user.id)
        .with_request_context(&crate::services::audit::AuditActor::current())
        .detail("before", before)
        .detail("after", after);
    state.security_audit().emit(event).await;

    tracing::info!(user_id = %user.id, ?before, ?after, "password policy changed");
    admin_form::submitted(&state, &user, &form_state, &posted).await;
    flash::set(&session, flash::Level::Status, "Password policy saved.").await;
    Redirect::to(PATH).into_response()
}

/// Build the password policy admin router.
pub fn router() -> Router<AppState> {
    Router::new().route(PATH, get(security_form).post(security_submit))
}
