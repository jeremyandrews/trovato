//! Installer routes for first-time setup.
//!
//! Provides a multi-step installation wizard:
//! 1. Welcome / requirements check
//! 2. Admin account creation
//! 3. Site configuration
//! 4. Installation complete

use crate::routes::routing::{get, post};
use axum::{
    Form, Router,
    extract::State,
    response::{Html, IntoResponse, Redirect, Response},
};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::form::ValidationError;
use crate::models::SiteConfig;
use crate::routes::helpers::{html_escape, is_valid_email, validate_password, validate_username};
use crate::services::install::{
    CreateAdminError, FinishSiteSetupError, create_admin, finish_site_setup,
};
use crate::state::AppState;
use crate::tap::UserContext;

// =============================================================================
// Forms
// =============================================================================

/// The id of the administrator account form (`/install/admin`).
const ADMIN_FORM_ID: &str = "install_admin_form";

/// The id of the site configuration form (`/install/site`).
const SITE_FORM_ID: &str = "install_site_form";

/// Session key holding the id of the administrator this session created.
///
/// The site step finishes the installation, so it belongs to whoever created
/// the administrator: the session holding this key, or one that signs in as an
/// administrator on the site form. Without it, anyone who reached the site
/// between the two steps could name the site and close the installer.
const SESSION_INSTALL_ADMIN: &str = "install_admin_id";

// =============================================================================
// Helpers
// =============================================================================

/// Check if the site is already installed.
async fn check_installed(state: &AppState) -> bool {
    SiteConfig::is_installed(state.db()).await.unwrap_or(false)
}

/// Whether `user` holds a network role with the every permission setting: the
/// installer is the install's, so a site's own administrator does not count.
async fn holds_administrator_role(state: &AppState, user: &crate::models::User) -> bool {
    state.permissions().is_administrator(user).await
}

/// Count users holding such a role (excluding anonymous).
async fn count_admin_users(state: &AppState) -> i64 {
    crate::services::install::admin_count(state.db())
        .await
        .unwrap_or(0)
}

/// Render installer template.
fn render_installer(
    state: &AppState,
    title: &str,
    step: u8,
    total_steps: u8,
    content: &str,
) -> Response {
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>{title} - Trovato Installation</title>
    <!-- The installer renders its own shell rather than extending base.html, so
         the favicon links are repeated here. Keep them in step with
         templates/base.html. -->
    <link rel="icon" type="image/svg+xml" href="/static/brand/trovato-favicon.svg">
    <link rel="icon" type="image/png" sizes="16x16" href="/static/brand/favicon-16.png">
    <link rel="icon" type="image/png" sizes="32x32" href="/static/brand/favicon-32.png">
    <link rel="icon" type="image/png" sizes="64x64" href="/static/brand/favicon-64.png">
    <link rel="apple-touch-icon" sizes="180x180" href="/static/brand/trovato-appicon-180.png">
    <!-- BL-68: this page's CSS used to be a <style> block here; it never
         varied per response, so it moved to static/css/install.css rather
         than sitting behind a nonce. -->
    <link rel="stylesheet" href="{stylesheet}">
</head>
<body>
    <div class="installer">
        <div class="installer-header">
            <h1>{title}</h1>
            <div class="step">Step {step} of {total_steps}</div>
        </div>
        <div class="installer-content">
            {content}
        </div>
    </div>
</body>
</html>"#,
        title = html_escape(title),
        step = step,
        total_steps = total_steps,
        content = content,
        stylesheet = state.theme().asset_address("/static/css/install.css"),
    );

    Html(html).into_response()
}

// =============================================================================
// Routes
// =============================================================================

/// Installation entry point - redirects to appropriate step.
///
/// GET /install
async fn install_index(State(state): State<AppState>) -> Response {
    // If already installed, redirect to home
    if check_installed(&state).await {
        return Redirect::to("/").into_response();
    }

    // Check if we have admin users
    let admin_count = count_admin_users(&state).await;

    if admin_count == 0 {
        // No admin - show welcome page first
        Redirect::to("/install/welcome").into_response()
    } else {
        // Have admin but not marked installed - show site config
        Redirect::to("/install/site").into_response()
    }
}

/// Welcome and requirements check.
///
/// GET /install/welcome
async fn install_welcome(State(state): State<AppState>) -> Response {
    if check_installed(&state).await {
        return Redirect::to("/").into_response();
    }

    // The administrator's role requires a second factor (B676), and an
    // authenticator app needs the key. The installer writes no configuration,
    // so it says what to set; it never makes or shows a key.
    let key = if state.secret_box().is_some() {
        r#"<li><span class="check">✓</span> ENCRYPTION_KEY set, for authenticator apps</li>"#
    } else {
        r#"<li><span class="check">!</span> ENCRYPTION_KEY is not set, so nobody can set up an
            authenticator app, which your administrator account will be asked for. Set it in the
            server's environment to the output of <code>openssl rand -hex 32</code>, keep a copy,
            and restart the server before you continue.</li>"#
    };
    let content = format!(
        r#"
        <p class="installer-intro">
            Welcome to Trovato CMS! Let's get your site set up.
        </p>
        <h3 class="installer-subheading">Requirements Check</h3>
        <ul class="requirements">
            <li><span class="check">✓</span> PostgreSQL connected</li>
            <li><span class="check">✓</span> Redis connected</li>
            <li><span class="check">✓</span> Database migrations applied</li>
            {key}
        </ul>
        <a href="/install/admin" class="button button--full">Continue</a>
    "#
    );

    render_installer(&state, "Welcome", 1, 4, &content)
}

/// Build `form` through the form pipeline for nobody signed in (no account
/// exists yet, or the one that does is not this browser's) and draw it on an
/// installer page under `intro`, with `errors` beside their fields.
///
/// The form service serves the installer: migrations run before the server
/// answers a request, so the table its saved state lives in is there.
async fn render_form_page(
    state: &AppState,
    session: &Session,
    (title, step): (&str, u8),
    intro: &str,
    form: crate::form::Form,
    errors: &[ValidationError],
) -> Response {
    let viewer = UserContext::anonymous();
    match super::admin_form::render_as(state, session, &viewer, form, errors).await {
        Ok(form) => render_installer(
            state,
            title,
            step,
            4,
            &format!(
                r#"
        <p class="installer-intro">
            {}
        </p>
        {form}"#,
                html_escape(intro)
            ),
        ),
        Err(refusal) => refusal,
    }
}

/// What `posted` (a submission being shown again) holds for `name`: the
/// field's value, so a form refused for one mistake comes back with the rest
/// as typed. Empty when the form is shown for the first time.
fn typed(posted: Option<&PostedForm>, name: &str) -> String {
    posted
        .and_then(|p| p.get(name))
        .unwrap_or_default()
        .to_string()
}

/// The administrator account form, with what `posted` holds for its
/// non-password fields. The passwords are never shown again.
fn admin_form(posted: Option<&PostedForm>, min_length: &str) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new(ADMIN_FORM_ID)
        .action("/install/admin")
        .element(
            "username",
            FormElement::textfield()
                .title("Username")
                .default_value(typed(posted, "username"))
                .required()
                .attribute("autocomplete", "username")
                .weight(0),
        )
        .element(
            "email",
            FormElement::input("email")
                .title("Email Address")
                .description("Without an address this account cannot reset its password by email.")
                .default_value(typed(posted, "email"))
                .attribute("autocomplete", "email")
                .weight(1),
        )
        .element(
            "password",
            FormElement::password()
                .title("Password")
                .description(format!("Minimum {min_length} characters"))
                .required()
                .attribute("minlength", min_length)
                .attribute("autocomplete", "new-password")
                .weight(2),
        )
        .element(
            "password_confirm",
            FormElement::password()
                .title("Confirm Password")
                .required()
                .attribute("autocomplete", "new-password")
                .weight(3),
        )
        .element("op", FormElement::submit("Create Admin Account").weight(10))
}

/// Render the administrator form, with `errors` when there are some and the
/// submission they are about (`posted`).
async fn render_admin_form(
    state: &AppState,
    session: &Session,
    posted: Option<&PostedForm>,
    errors: &[ValidationError],
) -> Response {
    render_form_page(
        state,
        session,
        ("Create Admin Account", 2),
        "Create the administrator account for your site.",
        admin_form(posted, &super::helpers::password_minlength(state).await),
        errors,
    )
    .await
}

/// Admin account creation form.
///
/// GET /install/admin
async fn install_admin_form(State(state): State<AppState>, session: Session) -> Response {
    if check_installed(&state).await {
        return Redirect::to("/").into_response();
    }

    // Check if admin already exists
    if count_admin_users(&state).await > 0 {
        return Redirect::to("/install/site").into_response();
    }

    render_admin_form(&state, &session, None, &[]).await
}

/// What is wrong with a submitted administrator form, field by field.
///
/// The policy this checks against is always the default: no site setting is
/// stored yet at this point in the install wizard.
async fn admin_form_errors(state: &AppState, posted: &PostedForm) -> Vec<ValidationError> {
    let username = posted.get("username").unwrap_or_default().trim();
    let email = posted.get("email").unwrap_or_default().trim();
    let password = posted.get("password").unwrap_or_default();
    let mut errors = Vec::new();
    if let Err(msg) = validate_username(username) {
        errors.push(ValidationError::field("username", msg));
    }
    if !email.is_empty() && !is_valid_email(email) {
        errors.push(ValidationError::field(
            "email",
            crate::services::install::INVALID_EMAIL,
        ));
    }
    if let Err(msg) = validate_password(state, password).await {
        errors.push(ValidationError::field("password", msg));
    } else if password != posted.get("password_confirm").unwrap_or_default() {
        errors.push(ValidationError::field(
            "password_confirm",
            "Passwords do not match",
        ));
    }
    errors
}

/// Admin account creation submit.
///
/// POST /install/admin
async fn install_admin_submit(
    State(state): State<AppState>,
    session: Session,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if check_installed(&state).await {
        return Redirect::to("/").into_response();
    }

    // The form pipeline first: the CSRF token and the saved form state, then
    // the fields.
    let posted = PostedForm(pairs);
    let viewer = UserContext::anonymous();
    let errors = admin_form_errors(&state, &posted).await;
    let checked =
        super::admin_form::check_as(&state, &session, &viewer, &posted, ADMIN_FORM_ID, errors)
            .await;
    if let Err(Err(refusal)) = checked {
        return refusal;
    }

    // The wizard creates one administrator; once there is one, the next step
    // is the site form, not a second account.
    if count_admin_users(&state).await > 0 {
        return Redirect::to("/install/site").into_response();
    }

    let form_state = match checked {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return render_admin_form(&state, &session, Some(&posted), &errors).await;
        }
        Err(Err(refusal)) => return refusal,
    };
    let failed = || [ValidationError::form("Failed to create admin account")];
    let username = posted.get("username").unwrap_or_default();
    let email = posted.get("email").unwrap_or_default();
    let password = posted.get("password").unwrap_or_default().to_string();

    // The shared step `trovato install` takes too: it holds the installer's
    // advisory lock while it counts administrators and creates this one, so
    // two submissions at once cannot both create one.
    match create_admin(&state, username, email, password, "installer").await {
        Ok(admin) => {
            if let Err(e) = session.insert(SESSION_INSTALL_ADMIN, admin.id).await {
                tracing::error!(error = %e, "failed to remember the installing administrator");
            }
            submitted(&state, &form_state, &posted).await;
            Redirect::to("/install/site").into_response()
        }
        Err(CreateAdminError::AdminExists) => Redirect::to("/install/site").into_response(),
        Err(CreateAdminError::Username(msg)) => {
            let errors = [ValidationError::field("username", msg)];
            render_admin_form(&state, &session, Some(&posted), &errors).await
        }
        Err(CreateAdminError::Email(msg)) => {
            let errors = [ValidationError::field("email", msg)];
            render_admin_form(&state, &session, Some(&posted), &errors).await
        }
        Err(CreateAdminError::Password(msg)) => {
            let errors = [ValidationError::field("password", msg)];
            render_admin_form(&state, &session, Some(&posted), &errors).await
        }
        Err(CreateAdminError::UsernameTaken) => {
            let errors = [ValidationError::field(
                "username",
                "Username already exists",
            )];
            render_admin_form(&state, &session, Some(&posted), &errors).await
        }
        Err(CreateAdminError::EmailTaken) => {
            let errors = [ValidationError::field("email", "Email already in use")];
            render_admin_form(&state, &session, Some(&posted), &errors).await
        }
        Err(CreateAdminError::Failed(e)) => {
            tracing::error!(error = %e, "failed to create admin user");
            render_admin_form(&state, &session, Some(&posted), &failed()).await
        }
    }
}

/// The administrator this session created, while they still are one.
async fn installing_admin(state: &AppState, session: &Session) -> Option<Uuid> {
    let id: Uuid = session.get(SESSION_INSTALL_ADMIN).await.ok().flatten()?;
    match state.users().find_by_id(id).await {
        Ok(Some(user)) if holds_administrator_role(state, &user).await => Some(id),
        _ => None,
    }
}

/// The site form, with what `posted` holds for its non-password fields. A
/// session that did not create the administrator (`ask_admin`) is also asked
/// to sign in as one.
fn site_form(ask_admin: bool, posted: Option<&PostedForm>) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let mut form = Form::new(SITE_FORM_ID).action("/install/site");
    if ask_admin {
        form = form
            .element(
                "admin_intro",
                FormElement::markup(
                    "<p class=\"installer-intro\">\
                     The administrator account was created in another browser session. \
                     Sign in as that administrator to finish.</p>",
                )
                .weight(0),
            )
            .element(
                "admin_name",
                FormElement::textfield()
                    .title("Administrator username")
                    .default_value(typed(posted, "admin_name"))
                    .required()
                    .attribute("autocomplete", "username")
                    .weight(1),
            )
            .element(
                "admin_password",
                FormElement::password()
                    .title("Administrator password")
                    .required()
                    .attribute("autocomplete", "current-password")
                    .weight(2),
            );
    }
    form.element(
        "site_name",
        FormElement::textfield()
            .title("Site Name")
            .default_value(match posted {
                Some(_) => typed(posted, "site_name"),
                None => "Trovato".to_string(),
            })
            .required()
            .weight(3),
    )
    .element(
        "site_slogan",
        FormElement::textfield()
            .title("Site Slogan")
            .default_value(typed(posted, "site_slogan"))
            .placeholder("Optional tagline")
            .weight(4),
    )
    .element(
        "site_mail",
        FormElement::input("email")
            .title("Site Email")
            .default_value(typed(posted, "site_mail"))
            .description("Used for system notifications")
            .placeholder("admin@example.com")
            .weight(5),
    )
    .element("op", FormElement::submit("Save and Continue").weight(10))
}

/// Render the site form, with `errors` when there are some and the
/// submission they are about (`posted`).
async fn render_site_form(
    state: &AppState,
    session: &Session,
    posted: Option<&PostedForm>,
    errors: &[ValidationError],
) -> Response {
    let ask_admin = installing_admin(state, session).await.is_none();
    render_form_page(
        state,
        session,
        ("Site Configuration", 3),
        "Configure your site's basic information.",
        site_form(ask_admin, posted),
        errors,
    )
    .await
}

/// Tell plugins a submission of an installer form was saved
/// (`tap_form_submit`), once, after the save.
async fn submitted(state: &AppState, form_state: &crate::form::FormState, posted: &PostedForm) {
    let viewer = UserContext::anonymous();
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

/// Site configuration form.
///
/// GET /install/site
async fn install_site_form(State(state): State<AppState>, session: Session) -> Response {
    if check_installed(&state).await {
        return Redirect::to("/").into_response();
    }

    // Require admin user
    if count_admin_users(&state).await == 0 {
        return Redirect::to("/install/admin").into_response();
    }

    render_site_form(&state, &session, None, &[]).await
}

/// Site configuration submit.
///
/// POST /install/site
async fn install_site_submit(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if check_installed(&state).await {
        return Redirect::to("/").into_response();
    }

    // The form pipeline first: the CSRF token, the saved form state and the
    // fields.
    let posted = PostedForm(pairs);
    let site_name = posted.get("site_name").unwrap_or_default().trim();
    let mut errors = Vec::new();
    if site_name.is_empty() {
        errors.push(ValidationError::field("site_name", "Site name is required"));
    }
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &UserContext::anonymous(),
        &posted,
        SITE_FORM_ID,
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return render_site_form(&state, &session, Some(&posted), &errors).await,
        Err(Err(refusal)) => return refusal,
    };
    let refuse = |message: &str| [ValidationError::form(message)];

    // The step belongs to the administrator: the session that created them,
    // or one that signs in as an administrator on this form.
    if installing_admin(&state, &session).await.is_none() {
        let name = posted.get("admin_name").unwrap_or_default().trim();
        let password = posted.get("admin_password").unwrap_or_default();
        // The same lockout as the sign-in form, by name and address, so the
        // password cannot be guessed here at a rate sign-in would refuse.
        if let Ok(true) = state.lockout().is_locked(name, &client_ip.0).await {
            let errors = refuse("Too many failed attempts. Try again in a few minutes.");
            return render_site_form(&state, &session, Some(&posted), &errors).await;
        }
        let admin = match state.users().find_by_name(name).await {
            Ok(Some(user)) if holds_administrator_role(&state, &user).await => Some(user),
            _ => None,
        };
        // Verified against a dummy hash when there is no such administrator,
        // so the answer takes as long either way.
        if !crate::models::User::verify_password_or_dummy(admin.as_ref(), password) {
            if let Err(e) = state
                .lockout()
                .record_failed_attempt(name, &client_ip.0)
                .await
            {
                tracing::warn!(error = %e, "failed to record a failed installer sign in");
            }
            let errors = refuse("Sign in as the site's administrator to finish the installation");
            return render_site_form(&state, &session, Some(&posted), &errors).await;
        }
        if let Err(e) = state.lockout().clear_attempts(name, &client_ip.0).await {
            tracing::warn!(error = %e, "failed to clear installer sign in attempts");
        }
        if let Some(admin) = admin
            && let Err(e) = session.insert(SESSION_INSTALL_ADMIN, admin.id).await
        {
            tracing::error!(error = %e, "failed to remember the installing administrator");
        }
    }

    // The shared step `trovato install` takes too.
    match finish_site_setup(
        state.db(),
        site_name,
        posted.get("site_slogan"),
        posted.get("site_mail"),
    )
    .await
    {
        Ok(()) => {
            // It changed a stored item type.
            if let Err(e) = state.content_types().reload_from_db().await {
                tracing::error!(error = %e, "failed to reload the item types");
            }
        }
        Err(FinishSiteSetupError::SiteNameRequired) => {
            let errors = [ValidationError::field("site_name", "Site name is required")];
            return render_site_form(&state, &session, Some(&posted), &errors).await;
        }
        Err(FinishSiteSetupError::SiteNameSaveFailed(e)) => {
            tracing::error!(error = %e, "failed to set site name");
            let errors = refuse("Failed to save configuration");
            return render_site_form(&state, &session, Some(&posted), &errors).await;
        }
        Err(FinishSiteSetupError::MarkInstalledFailed(e)) => {
            tracing::error!(error = %e, "failed to mark site as installed");
            let errors = refuse("Failed to complete installation");
            return render_site_form(&state, &session, Some(&posted), &errors).await;
        }
    }

    submitted(&state, &form_state, &posted).await;
    Redirect::to("/install/complete").into_response()
}

/// Installation complete page.
///
/// GET /install/complete
async fn install_complete(State(state): State<AppState>) -> Response {
    // This page is accessible even after installation to show success
    let site_name = SiteConfig::site_name(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());

    // What the administrator will be asked at sign in (B676): where nobody
    // could set a factor up, the requirement their role has by default is not
    // asked for, and the page says what to set instead of promising it.
    let factor = match (
        state.secret_box().is_some(),
        state.factors_here().can_set_up(),
    ) {
        (true, _) => {
            "When you first sign in you will be asked to set up a second factor: an \
             authenticator app on your phone, such as the one in your password manager, or a \
             passkey. It keeps your administrator account safe if your password is ever stolen."
        }
        (false, true) => {
            "When you first sign in you will be asked to set up a passkey as your second factor. \
             It keeps your administrator account safe if your password is ever stolen. To use an \
             authenticator app instead, set ENCRYPTION_KEY and restart the server."
        }
        (false, false) => crate::services::second_factor::DEFAULTS_UNASKED,
    };
    let content = format!(
        r#"
        <div class="success-icon">🎉</div>
        <h2 class="installer-success-title">Congratulations!</h2>
        <p class="installer-success-text">
            <strong>{}</strong> has been successfully installed.
        </p>
        <p class="installer-success-text">{factor}</p>
        <div class="installer-actions">
            <a href="/" class="button">View Site</a>
            <a href="/admin" class="button button--dark">Admin Dashboard</a>
        </div>
    "#,
        html_escape(&site_name)
    );

    render_installer(&state, "Installation Complete", 4, 4, &content)
}

// =============================================================================
// Router
// =============================================================================

/// Create the installer router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/install", get(install_index))
        .route("/install/welcome", get(install_welcome))
        .route("/install/admin", get(install_admin_form))
        .route("/install/admin", post(install_admin_submit))
        .route("/install/site", get(install_site_form))
        .route("/install/site", post(install_site_submit))
        .route("/install/complete", get(install_complete))
}
