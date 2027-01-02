//! Authentication routes (login, logout, registration, email verification).

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Json, Router};
use serde::Deserialize;
use tower_sessions::Session;
use tracing::info;

use crate::error::AppError;
use crate::models::email_verification::{
    EmailVerificationToken, PURPOSE_EMAIL_CHANGE, PURPOSE_REGISTRATION,
};
use crate::models::{CreateUser, SiteConfig, User};
use crate::routes::helpers::{
    CsrfOnlyForm, JsonSuccess, is_valid_email, is_valid_timezone, require_csrf, validate_password,
    validate_username,
};
use crate::routes::sign_in::{self, Asked, By, Client, Decision, SignedIn};
use crate::services::email::{MailSecret, NewMail};
use crate::state::AppState;

/// Check if an anyhow error wraps a sqlx unique constraint violation.
fn is_unique_violation(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        if let Some(sqlx::Error::Database(db_err)) = cause.downcast_ref::<sqlx::Error>() {
            db_err.is_unique_violation()
        } else {
            false
        }
    })
}

/// Session key for storing the authenticated user ID.
pub const SESSION_USER_ID: &str = "user_id";

/// The session key holding the tenant the session signed in on. A session
/// whose tenant is not the request's is another host's: it is signed out
/// here, whatever cookie domain carried it. A session with no such key (made
/// before accounts belonged to a tenant) is judged by its account instead.
pub const SESSION_TENANT_ID: &str = "tenant_id";

/// The user a session names on this host: `None` when it names nobody, or
/// signed in on another tenant's host.
pub(crate) async fn session_user_id_in_scope(session: &Session) -> Option<uuid::Uuid> {
    let id = session
        .get::<uuid::Uuid>(SESSION_USER_ID)
        .await
        .ok()
        .flatten()?;
    match session
        .get::<uuid::Uuid>(SESSION_TENANT_ID)
        .await
        .ok()
        .flatten()
    {
        Some(tenant) if tenant != crate::tenant_scope::write_tenant() => None,
        _ => Some(id),
    }
}

/// Session key for a one-time notice the login page shows and removes, such as
/// "your password has been reset".
pub const SESSION_LOGIN_NOTICE: &str = "login_notice";

/// Session key for storing the active stage.
pub const SESSION_ACTIVE_STAGE: &str = "active_stage";

/// Session key for the "Remember me" box of the sign in form: whether the
/// browser keeps the session cookie after it is closed
/// (`session::end_cookie_with_browser`).
pub const SESSION_REMEMBER_ME: &str = "remember_me";

/// Login request body.
#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub remember_me: bool,
    /// The second factor, a code from the app or a recovery code, for an
    /// account that has one.
    #[serde(default)]
    pub code: Option<String>,
    /// Every other field of a JSON sign in, where a client sends the human
    /// check token when `HUMAN_CHECK_FORMS` names `user_login`.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Typed login error for explicit status code mapping.
///
/// Avoids brittle substring matching on error strings by encoding
/// the error category in the enum variant.
#[derive(Debug)]
pub(crate) enum LoginError {
    /// Account temporarily locked due to too many failed attempts (429).
    Locked(String),
    /// Invalid credentials — wrong username or password (401).
    InvalidCredentials,
    /// An access rule turns this username or address away (403).
    Blocked(String),
    /// The code is not the second factor's, or was used before (401).
    WrongCode,
    /// The account's codes were tried too often in a minute: how many seconds
    /// to wait (429).
    Limited(u64),
    /// The account has a second factor this server cannot check (403).
    Unavailable,
    /// A role requires a second factor of the account and the one it has is a
    /// passkey, which it did not sign in with (403). The words name where
    /// passkeys work ([`LoginError::passkey_only`]).
    PasskeyOnly(String),
    /// The sign in that waited for a code is over: too old, or the account
    /// changed since (401).
    Ended,
    /// The sign in that waited for a code made its session already (401).
    Used,
    /// Internal server error — database failure, etc. (500).
    Internal(String),
}

impl LoginError {
    /// The refusal of the account named `name`, which signs in with its
    /// passkey, at `address`. A passkey sign in takes the name and not the
    /// email address (it answers whether there is such an account), so
    /// somebody who proved the password is told the name; and somebody at
    /// another address of the site is told where.
    pub(crate) fn passkey_only(name: &str, address: Option<&str>) -> Self {
        let place = address.map_or_else(String::new, |at| format!(" Passkeys work at {at}."));
        Self::PasskeyOnly(format!(
            "This account signs in with its passkey. Its username is {name}.{place} If you no \
             longer have the passkey, contact the site's administrator."
        ))
    }

    pub(crate) fn status_code(&self) -> StatusCode {
        match self {
            LoginError::Locked(_) => StatusCode::TOO_MANY_REQUESTS,
            LoginError::InvalidCredentials => StatusCode::UNAUTHORIZED,
            LoginError::Blocked(_) | LoginError::Unavailable | LoginError::PasskeyOnly(_) => {
                StatusCode::FORBIDDEN
            }
            LoginError::WrongCode | LoginError::Ended | LoginError::Used => {
                StatusCode::UNAUTHORIZED
            }
            LoginError::Limited(_) => StatusCode::TOO_MANY_REQUESTS,
            LoginError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            LoginError::Locked(msg) => msg,
            LoginError::InvalidCredentials => "Invalid username or password",
            LoginError::Blocked(msg) => msg,
            LoginError::WrongCode => super::two_factor::WRONG_CODE,
            LoginError::Limited(_) => "Too many codes were tried. Wait a minute and try again.",
            LoginError::Unavailable => {
                "This account has two-factor authentication, and this site cannot check codes at \
                 the moment. Contact the site's administrator."
            }
            LoginError::PasskeyOnly(msg) => msg,
            LoginError::Ended => "This sign in took too long or is no longer valid. Sign in again.",
            LoginError::Used => "This sign in was already completed. Sign in again if you need to.",
            LoginError::Internal(msg) => msg,
        }
    }
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// Whether `destination` is a page on this site that a sign in may land on.
///
/// A local absolute path (`routes::front::is_local_path`: no scheme, no host,
/// no `//` or `/\` that a browser reads as another host), and not the login
/// form itself, which would only show the form again. Anything else is
/// dropped and the sign in lands on `/`, so the parameter can never be used to
/// send a freshly signed-in visitor to another site.
pub fn is_safe_destination(destination: &str) -> bool {
    let path = destination.split(['?', '#']).next().unwrap_or("");
    super::front::is_local_path(destination) && path != "/user/login"
}

/// The `?destination=` a login form was opened with.
#[derive(Debug, Default, Deserialize)]
pub struct LoginQuery {
    #[serde(default)]
    pub destination: Option<String>,
}

/// Login form handler.
///
/// GET /user/login
/// - Renders login form with CSRF token
/// - `?destination=/some/page` is carried in the form, and a successful sign
///   in lands there (`comments.html` and the access-denied page link to it so)
async fn login_form(
    State(state): State<AppState>,
    session: Session,
    Query(query): Query<LoginQuery>,
) -> Response {
    let notice = session
        .remove::<String>(SESSION_LOGIN_NOTICE)
        .await
        .ok()
        .flatten();
    render_login_page(
        &state,
        &session,
        &[],
        notice.as_deref(),
        query.destination.as_deref(),
    )
    .await
}

/// The login form, `user_login`, carrying `destination` when there is a
/// safe one. Also the form the access-denied page offers nobody signed in
/// (`middleware::error_page`).
pub fn build_login_form(destination: Option<&str>) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let mut form = Form::new("user_login")
        .action("/user/login")
        .attribute("class", "login-form")
        .element(
            "username",
            FormElement::textfield()
                .title("Username or e-mail address")
                .placeholder("Enter your username or e-mail address")
                .required()
                .attribute("autocomplete", "username")
                .weight(0),
        )
        .element(
            "password",
            FormElement::password()
                .title("Password")
                .placeholder("Enter your password")
                .required()
                .attribute("autocomplete", "current-password")
                .weight(1),
        )
        .element(
            "remember_me",
            FormElement::checkbox()
                .title("Remember me")
                .description(
                    "Keeps you signed in on this device for 24 hours after your last visit, \
                     using a cookie, even if you close the browser.",
                )
                .weight(2),
        )
        .element(
            "forgot",
            FormElement::markup(format!(
                r#"<a href="{}/user/password-reset" class="login-form__forgot">{}</a>"#,
                crate::i18n::request_language_prefix(),
                crate::i18n::html("Forgot password?", &[])
            ))
            .weight(3),
        )
        .element("op", FormElement::submit("Sign in").weight(100));
    if let Some(destination) = destination.filter(|d| is_safe_destination(d)) {
        form = form.element(
            "destination",
            FormElement::hidden().default_value(destination),
        );
    }
    form
}

/// Form-based login handler.
///
/// POST /user/login (form data)
///
/// The form goes through the forms pipeline first (CSRF, the saved form
/// state, `tap_form_validate`); a refused submission is never tried as a
/// sign in, so it neither signs anyone in nor counts toward a lockout.
async fn login_form_submit(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: axum::http::HeaderMap,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = crate::content::submission::PostedForm(pairs);
    // The `login` bucket is counted once, per client IP, by the rate-limit
    // middleware (`categorize_path` puts this path in it). It used to be counted
    // here as well, which spent each attempt twice. The address is still the
    // lockout's key.
    let client_id = client_ip.0;
    let destination = posted
        .get("destination")
        .filter(|d| is_safe_destination(d))
        .map(str::to_string);

    let viewer = super::helpers::get_user_context(&session, &state).await;
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_login",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => {
            return render_login_page(&state, &session, &errors, None, destination.as_deref())
                .await;
        }
    };

    // Convert to internal request format
    let request = LoginRequest {
        username: posted.get("username").unwrap_or_default().to_string(),
        password: posted.get("password").unwrap_or_default().to_string(),
        remember_me: posted.get("remember_me").is_some(),
        // The form has no such field: the code is asked on its own page.
        code: None,
        extra: serde_json::Map::new(),
    };

    // Perform login
    let client = Client {
        ip: &client_id,
        user_agent: user_agent(&headers),
    };
    match do_login(&state, &session, &request, destination.clone(), client).await {
        Ok(PasswordLogin::SignedIn(signed_in)) => {
            state
                .forms()
                .submitted(
                    &form_state,
                    &posted,
                    None,
                    &super::item_form::tap_state(&state, &viewer),
                )
                .await;
            Redirect::to(&signed_in.destination).into_response()
        }
        Ok(PasswordLogin::CodeNeeded(waiting)) => match sign_in::wait(&session, &waiting).await {
            Ok(()) => Redirect::to(&sign_in::verify_url()).into_response(),
            Err(e) => login_refused(&state, &session, destination.as_deref(), &e).await,
        },
        Err(e) => login_refused(&state, &session, destination.as_deref(), &e).await,
    }
}

/// The login form again, saying why the sign in was refused.
pub(super) async fn login_refused(
    state: &AppState,
    session: &Session,
    destination: Option<&str>,
    error: &LoginError,
) -> Response {
    let errors = [crate::form::ValidationError::form(error.message())];
    let mut page = render_login_page(state, session, &errors, None, destination).await;
    // A server failure (an unreadable policy, a flag that could not
    // be stored) is answered as one, not as a refused password.
    if matches!(error, LoginError::Internal(_)) {
        *page.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    }
    page
}

/// Render the login form, with its errors or a notice, keeping `destination`
/// (when it is a safe one) for the next attempt.
async fn render_login_page(
    state: &AppState,
    session: &Session,
    errors: &[crate::form::ValidationError],
    notice: Option<&str>,
    destination: Option<&str>,
) -> Response {
    let viewer = super::helpers::get_user_context(session, state).await;
    let mut form = build_login_form(destination);
    // The login page is about this one field; the access-denied page, which
    // offers the same form, is not.
    if let Some(username) = form.elements.remove("username") {
        form = form.element("username", username.attribute("autofocus", "autofocus"));
    }
    let form = match super::admin_form::render_as(state, session, &viewer, form, errors).await {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };

    let mut context = tera::Context::new();
    context.insert(
        "external_providers",
        &super::external_login::buttons(state)
            .await
            .unwrap_or_default(),
    );
    context.insert(
        "external_destination",
        &destination.filter(|s| is_safe_destination(s)),
    );
    context.insert("login_form", &form);
    if let Some(notice) = notice {
        context.insert("success", notice);
    }
    context.insert("webauthn_available", &state.webauthn().is_some());
    // The sign up link is offered only where `/user/register` will not refuse.
    context.insert(
        "registration_open",
        &registration_mode(state).await.is_open(),
    );
    super::helpers::inject_site_context_for(state, session, &viewer, &mut context, "/user/login")
        .await;

    match state.theme().tera().render("user/login.html", &context) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render login form");
            super::helpers::render_server_error("The login form could not be displayed.")
        }
    }
}

/// Sign in with a username and a password: check them, ask `sign_in::decide`
/// what the account still owes, and make the session when that is nothing.
///
/// The attempt is recorded in the site log (`log_type = "user"`): the username
/// and the outcome, never the password. It is also a security event,
/// `auth.login_succeeded` or `auth.login_failed`, whose `details.method` is
/// `password`, with what proved the second factor when there is one.
///
/// `code` is the second factor when the caller sent it along.
async fn do_login(
    state: &AppState,
    session: &Session,
    request: &LoginRequest,
    destination: Option<String>,
    client: Client<'_>,
) -> Result<PasswordLogin, LoginError> {
    // Whatever this one comes to, one that waited for its code is over.
    sign_in::forget(session).await;
    let (user, password_expired) = match check_password(state, request, client.ip).await {
        Ok(proved) => proved,
        Err(e) => {
            audit_refused_password(state, request, client, &e).await;
            log_refusal(&request.username, &e);
            return Err(e);
        }
    };
    let asked = Asked {
        by: By::Password,
        typed: request.username.clone(),
        remember_me: request.remember_me,
        password_expired,
        destination,
    };
    let cleared = match sign_in::decide(state, user, asked, client).await {
        Ok(Decision::Cleared(cleared)) => *cleared,
        Ok(Decision::CodeNeeded(waiting)) => {
            let code = request.code.as_deref().map(str::trim).unwrap_or_default();
            if code.is_empty() {
                return Ok(PasswordLogin::CodeNeeded(waiting));
            }
            sign_in::check_code(state, &waiting, code, client)
                .await
                .inspect_err(|e| log_refusal(&request.username, e))?
        }
        Err(e) => {
            log_refusal(&request.username, &e);
            return Err(e);
        }
    };
    let signed_in = sign_in::sign_in(state, session, cleared, client).await?;
    info!(
        log_type = "user",
        username = %request.username,
        "user logged in"
    );
    Ok(PasswordLogin::SignedIn(signed_in))
}

/// What a right password came to.
enum PasswordLogin {
    SignedIn(SignedIn),
    /// The account has a second factor and no code came with the password.
    CodeNeeded(sign_in::Waiting),
}

/// The site log's line for a refused sign in. A wrong code has its own, where
/// it is checked.
fn log_refusal(username: &str, error: &LoginError) {
    let why = match error {
        LoginError::InvalidCredentials => "login failed: wrong username or password",
        LoginError::Locked(_) => "login refused: sign in is locked",
        LoginError::Blocked(_) => "login refused: an access rule blocks it",
        LoginError::PasskeyOnly(_) => "login refused: the account signs in with its passkey",
        LoginError::Unavailable => {
            "login refused: this server cannot check the account's second factor"
        }
        LoginError::WrongCode
        | LoginError::Limited(_)
        | LoginError::Ended
        | LoginError::Used
        | LoginError::Internal(_) => return,
    };
    info!(log_type = "user", username = %username, "{why}");
}

/// The request's `User-Agent`, or empty.
pub(super) fn user_agent(headers: &axum::http::HeaderMap) -> &str {
    headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// The security event for a sign in refused at the password or before it.
async fn audit_refused_password(
    state: &AppState,
    request: &LoginRequest,
    client: Client<'_>,
    error: &LoginError,
) {
    use crate::audit::{SecurityEvent, SecurityEventKind};

    let reason = match error {
        LoginError::Locked(_) => "locked",
        LoginError::Blocked(_) => "access_rule",
        LoginError::Internal(_) => "internal_error",
        _ => "invalid_credentials",
    };
    // The account the attempt named, when there is one. The username
    // itself is not recorded: an unknown one is often a password typed
    // into the wrong field.
    let user_id = find_login_account(state, &request.username)
        .await
        .ok()
        .flatten()
        .map(|u| u.id);
    let mut event = SecurityEvent::failure(SecurityEventKind::LoginFailed)
        .maybe_user(user_id)
        .detail("reason", reason)
        .ip(client.ip)
        .detail("method", "password");
    if !client.user_agent.is_empty() {
        event = event.user_agent(client.user_agent);
    }
    state.security_audit().emit(event).await;
}

/// The account a sign in names: the one with this name, else, when the
/// identifier looks like an e-mail address, the one with this address. An
/// account found by address is still held to the username access rules, as
/// if its name had been typed; one they deny is not found.
async fn find_login_account(state: &AppState, identifier: &str) -> anyhow::Result<Option<User>> {
    if let Some(user) = state.users().find_by_name(identifier).await? {
        return Ok(Some(user));
    }
    if !identifier.contains('@') {
        return Ok(None);
    }
    let Some(user) = state.users().find_by_mail(identifier.trim()).await? else {
        return Ok(None);
    };
    use crate::services::access_rule::{self, RuleType};
    if access_rule::is_blocked(state.db(), RuleType::Username, &user.name).await {
        return Ok(None);
    }
    Ok(Some(user))
}

/// The refusal while sign in as `username` is locked for this address, or for
/// the account everywhere.
///
/// # Errors
///
/// When the lockout cannot be read.
pub(super) async fn refused_by_lock(
    state: &AppState,
    username: &str,
    client_ip: &str,
) -> anyhow::Result<Option<LoginError>> {
    if !state.lockout().is_locked(username, client_ip).await? {
        return Ok(None);
    }
    let remaining = state
        .lockout()
        .get_lockout_remaining(username, client_ip)
        .await
        .unwrap_or(None);
    Ok(Some(LoginError::Locked(match remaining {
        Some(secs) => format!(
            "Account temporarily locked. Try again in {} minutes.",
            (secs / 60) + 1
        ),
        None => "Account temporarily locked. Try again later.".to_string(),
    })))
}

/// The refusal for the failure that reached the lockout's limit.
pub(super) fn locked_by_failures() -> LoginError {
    LoginError::Locked("Account temporarily locked due to too many failed attempts.".to_string())
}

/// Refuse a sign in as `username` from `client_ip` that an access rule (B108)
/// denies.
///
/// # Errors
///
/// [`LoginError::Blocked`] when one does.
pub(super) async fn refused_by_rule(
    state: &AppState,
    username: &str,
    client_ip: &str,
) -> Result<(), LoginError> {
    use crate::services::access_rule::{self, RuleType};
    if access_rule::is_blocked(state.db(), RuleType::Username, username).await {
        return Err(LoginError::Blocked(
            "Sign in with this username is not allowed on this site.".to_string(),
        ));
    }
    if access_rule::is_blocked(state.db(), RuleType::Host, client_ip).await {
        return Err(LoginError::Blocked(
            "Sign in from your address is not allowed on this site.".to_string(),
        ));
    }
    Ok(())
}

/// The account whose username (or mail address) and password `request` holds,
/// and whether that password is past the site's maximum age. Makes no session
/// and clears no failed attempt: a right password may not be all the account
/// asks for.
async fn check_password(
    state: &AppState,
    request: &LoginRequest,
    client_ip: &str,
) -> Result<(User, bool), LoginError> {
    // Check if sign-in is locked, for this address or for the account
    match refused_by_lock(state, &request.username, client_ip).await {
        Ok(Some(locked)) => return Err(locked),
        Ok(None) => {}
        Err(e) => {
            tracing::error!(error = %e, "failed to check lockout status");
        }
    }

    // A denied username or client address does not reach the password check
    // at all. Checked after the lockout, so a blocked client still spends its
    // attempts.
    refused_by_rule(state, &request.username, client_ip).await?;

    // Find the account by its name, or by its e-mail address when what was
    // typed is one (B156: LoginToboggan's "log in with your e-mail address",
    // a function Drupal sites had). Both lookups fail the same way, through
    // the branch below, so the answer still never says which part was wrong.
    let user = match find_login_account(state, &request.username).await {
        Ok(Some(user)) => user,
        Ok(None) => {
            // The same Argon2 work a real verification costs, so an unknown
            // username is not told apart by how long the answer takes.
            crate::models::User::verify_password_or_dummy(None, &request.password);
            if let Err(e) = state
                .lockout()
                .record_failed_attempt(&request.username, client_ip)
                .await
            {
                tracing::warn!(error = %e, "failed to record failed login attempt");
            }
            return Err(LoginError::InvalidCredentials);
        }
        Err(e) => {
            tracing::error!(error = %e, "database error during login");
            return Err(LoginError::Internal("Internal server error".to_string()));
        }
    };

    // Check if user is active
    if !user.is_active() {
        // As for an unknown username: one Argon2 verification, result unused.
        crate::models::User::verify_password_or_dummy(None, &request.password);
        if let Err(e) = state
            .lockout()
            .record_failed_attempt(&request.username, client_ip)
            .await
        {
            tracing::warn!(error = %e, user_id = %user.id, "failed to record failed login attempt");
        }
        return Err(LoginError::InvalidCredentials);
    }

    // Verify password (one Argon2 verification, as on the two paths above;
    // an account with no password verifies against the dummy hash)
    if !crate::models::User::verify_password_or_dummy(Some(&user), &request.password) {
        match state
            .lockout()
            .record_failed_attempt(&request.username, client_ip)
            .await
        {
            Ok((locked, _)) => {
                if locked {
                    return Err(locked_by_failures());
                }
            }
            Err(e) => {
                tracing::error!(error = %e, user_id = %user.id, "failed to record failed attempt");
            }
        }
        return Err(LoginError::InvalidCredentials);
    }

    // An account an import brought over with its Drupal hash: the password is
    // proven, so store its Argon2id hash in the hash's place (in this same
    // request). A failure keeps the legacy hash, which still verifies, and
    // the next sign in tries again.
    let mut user = user;
    if user.has_legacy_password() {
        if let Err(e) = state
            .users()
            .upgrade_legacy_password(&user, &request.password)
            .await
        {
            tracing::warn!(error = %e, user_id = %user.id, "failed to upgrade a legacy password hash");
        }
        // The row as it is now: a sign in that waits for its code ends when
        // the stored hash changes.
        user = match User::find_by_id(state.db(), user.id).await {
            Ok(Some(user)) if user.is_active() => user,
            Ok(_) => return Err(LoginError::InvalidCredentials),
            Err(e) => {
                tracing::error!(error = %e, "database error during login");
                return Err(LoginError::Internal("Internal server error".to_string()));
            }
        };
    }

    // Whether the password just used has outlived the site's maximum age.
    // Asked here, on a password login only: the one path that proves the
    // account used the password the policy times (passkey and recovery
    // logins reach `sign_in` through their own routes and ask nothing
    // of it). A policy that cannot be read refuses the sign in rather than
    // letting it through unchecked.
    let expired = match crate::models::PasswordPolicy::load(state.db()).await {
        Ok(policy) => policy.expired(user.pass_changed, chrono::Utc::now()),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to load the password policy");
            return Err(LoginError::Internal("Internal server error".to_string()));
        }
    };

    Ok((user, expired))
}

/// JSON login handler.
///
/// POST /user/login/json
/// - Delegates to `do_login` for all auth logic
/// - An account with a second factor sends its `code` too; without one the
///   answer is 401 `second_factor_required`
/// - Maps typed `LoginError` variants to appropriate HTTP status codes
async fn login(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: axum::http::HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginSuccess>, AppError> {
    // The `login` bucket is counted once, per client IP, by the rate-limit
    // middleware (`categorize_path` puts this path in it). It used to be counted
    // here as well, which spent each attempt twice. The address is still the
    // lockout's key.
    let client_id = client_ip.0;
    // A JSON sign in stands for `user_login`: when an operator marks it, the
    // token comes in the body.
    json_human_check(&state, &session, "user_login", &request.extra, &client_id).await?;

    let client = Client {
        ip: &client_id,
        user_agent: user_agent(&headers),
    };
    match do_login(&state, &session, &request, None, client).await {
        Ok(PasswordLogin::SignedIn(signed_in)) => Ok(Json(LoginSuccess {
            success: true,
            message: "Login successful",
            required_action: signed_in
                .held
                .then_some(crate::middleware::SECOND_FACTOR_SETUP_REQUIRED),
            location: signed_in.held.then_some(signed_in.destination),
        })),
        // Nothing is kept: the caller sends the password again, with a code.
        Ok(PasswordLogin::CodeNeeded(_)) => Err(AppError::second_factor(
            "second_factor_required",
            "This account has two-factor authentication. Send the code from the app, or a \
             recovery code, as `code`.",
        )),
        Err(e) => Err(match e {
            LoginError::Locked(_) => AppError::RateLimited {
                retry_after_secs: 60,
                category: "login".into(),
            },
            LoginError::Limited(retry_after_secs) => AppError::RateLimited {
                retry_after_secs,
                category: "login".into(),
            },
            LoginError::InvalidCredentials => {
                AppError::unauthorized("Invalid username or password")
            }
            LoginError::WrongCode => {
                AppError::second_factor("second_factor_invalid", LoginError::WrongCode.message())
            }
            LoginError::Ended | LoginError::Used => AppError::unauthorized(e.message()),
            LoginError::Unavailable => AppError::forbidden(e.message()),
            LoginError::PasskeyOnly(_) => {
                AppError::action_required("passkey_required", e.message())
            }
            LoginError::Blocked(msg) => AppError::forbidden(msg),
            LoginError::Internal(msg) => AppError::internal_ctx(anyhow::anyhow!(msg), "login"),
        }),
    }
}

/// What the JSON sign in answers with once there is a session.
#[derive(serde::Serialize)]
struct LoginSuccess {
    success: bool,
    message: &'static str,
    /// What the account has to do before the session reaches anything else:
    /// the code every other request is refused with until then.
    #[serde(skip_serializing_if = "Option::is_none")]
    required_action: Option<&'static str>,
    /// The page where it does that.
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
}

/// Logout handler.
///
/// GET /user/logout — redirect to login page.
///
/// Logout must be POST (CSRF-protected). A GET here means someone typed
/// the URL directly or followed a stale link. Redirect rather than error.
async fn logout_redirect() -> Response {
    Redirect::to("/user/login").into_response()
}

/// POST /user/logout
/// - Validates CSRF token
/// - Records logout via UserService (dispatches tap_user_logout)
/// - Deletes session from Redis
/// - Clears session cookie
async fn logout(
    State(state): State<AppState>,
    session: Session,
    Form(form): Form<CsrfOnlyForm>,
) -> Response {
    // Verify CSRF token
    if let Err(resp) = require_csrf(&session, &form.token).await {
        return resp;
    }

    // Identity alone is correct (B419c): logout ends the browser session whose
    // user this is, and a token request is refused under `/user` before here.
    // Extract user_id and the device id before `flush` clears them: the device
    // id is what the session index is keyed by.
    let user_id: Option<uuid::Uuid> = session.get(SESSION_USER_ID).await.ok().flatten();
    let device_id: Option<uuid::Uuid> = session
        .get(crate::services::session_registry::SESSION_DEVICE_ID)
        .await
        .ok()
        .flatten();
    // And the session's id, for `session.ended`: `flush` clears it too.
    let session_id = session.id().map(|id| id.to_string());

    // Record logout (dispatches tap_user_logout)
    if let Some(uid) = user_id {
        let _ = state.users().record_logout(uid).await;
    }

    // `flush`, not `delete`: `delete` removes the record from Redis and leaves
    // the in-memory session as it was: holding data, keeping its id, and
    // marked modified by the CSRF check above, which spent its token. The
    // session layer then saves it after this handler with `SET .. XX`, Redis
    // answers nil because the key is gone, the store reads that reply as a
    // bool and fails, and the layer answers 500. `flush` clears the data and
    // the id as well, so the layer has nothing to save and removes the cookie.
    if let Err(e) = session.flush().await {
        tracing::error!(error = %e, "failed to delete session");
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error",
        )
        .into_response();
    }

    // `flush` removed the session record but not the device's entry in the
    // user's session index, which would otherwise stay on `/user/sessions`
    // until the index expired. Dropping it also writes `session.ended`, now
    // that the sign-out has actually happened.
    if let Some(uid) = user_id {
        crate::services::session_registry::session_ended(
            &state,
            uid,
            device_id,
            session_id.as_deref(),
            "logout",
        )
        .await;
    }

    Redirect::to("/user/login").into_response()
}

/// The human check of a JSON request standing for the form `form_id`, which
/// does not pass through the forms pipeline: the token is the body's field
/// the provider names, among `values` (the fields the request does not read
/// itself). Nothing is asked when the form is not marked or the slot has no
/// plugin, and a caller the session signs in is never challenged.
///
/// # Errors
///
/// `400` with the refusal's words.
pub(super) async fn json_human_check(
    state: &AppState,
    session: &Session,
    form_id: &str,
    values: &serde_json::Map<String, serde_json::Value>,
    client_address: &str,
) -> Result<(), AppError> {
    if !state.forms().human_check().marks(form_id) {
        return Ok(());
    }
    let viewer = super::helpers::get_user_context(session, state).await;
    let asking = crate::tap::RequestState::new(viewer, state.tap_services().clone());
    state
        .forms()
        .human_check_values(form_id, values, &asking, client_address)
        .await
        .map_err(AppError::bad_request)
}

// ─── Registration ────────────────────────────────────────────────────────────

/// JSON registration request body.
#[derive(Deserialize)]
struct RegisterJsonRequest {
    username: String,
    mail: String,
    password: String,
    #[serde(default)]
    confirm_password: Option<String>,
    /// Every other field, where a client sends the human check token.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// The public registration mode, read once per request: whether the routes are
/// open, and whether a new account waits for approval.
///
/// Reads [`RegistrationMode`](crate::models::RegistrationMode), which is the
/// setting the admin form controls. This
/// used to read the unrelated boolean `allow_user_registration`, so the form's
/// three-mode selector changed nothing and config import of the boolean was the
/// only way to open registration.
pub(super) async fn registration_mode(state: &AppState) -> crate::models::RegistrationMode {
    crate::models::RegistrationMode::load(state.db()).await
}

/// The refusal of the public registration routes while only administrators
/// create accounts: `403`, as for any page this visitor may not use. It was
/// `404`, which told an old "Create new account" link or a crawler that the
/// page had never existed. A browser is shown the access-denied page, with the
/// login form for a visitor who already has an account.
fn registration_closed() -> AppError {
    AppError::forbidden("Only administrators may create new accounts on this site.")
}

/// Registration form handler.
///
/// GET /user/register
/// - Renders registration form with CSRF token
/// - Refuses with [`registration_closed`] while registration is closed
async fn register_form(State(state): State<AppState>, session: Session) -> Response {
    // Check if already logged in
    if super::helpers::session_user(&state, &session)
        .await
        .is_some()
    {
        return Redirect::to("/").into_response();
    }

    let mode = registration_mode(&state).await;
    if !mode.is_open() {
        return registration_closed().into_response();
    }

    let values = super::external_login::prefill(&session).await;
    render_register_form(&state, &session, &[], None, values.as_ref()).await
}

/// The registration form, `user_register`, showing `values` (username,
/// mail) when it is shown again.
fn build_register_form(values: Option<&serde_json::Value>, min_length: &str) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let text = |key: &str| {
        values
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Form::new("user_register")
        .action("/user/register")
        .element(
            "username",
            FormElement::textfield()
                .title("Username")
                .required()
                .default_value(text("username"))
                .attribute("autofocus", "autofocus")
                .attribute("autocomplete", "username")
                .weight(0),
        )
        .element(
            "mail",
            FormElement::input("email")
                .title("Email address")
                .required()
                .default_value(text("mail"))
                .attribute("autocomplete", "email")
                .weight(1),
        )
        .element(
            "password",
            FormElement::password()
                .title("Password")
                .required()
                .attribute("minlength", min_length)
                .attribute("autocomplete", "new-password")
                .weight(2),
        )
        .element(
            "confirm_password",
            FormElement::password()
                .title("Confirm password")
                .required()
                .attribute("minlength", min_length)
                .attribute("autocomplete", "new-password")
                .weight(3),
        )
        .element("op", FormElement::submit("Create new account").weight(100))
}

/// Render the registration page: the form with its errors and the values
/// submitted, or, once an account is created, the `success` message alone.
async fn render_register_form(
    state: &AppState,
    session: &Session,
    errors: &[crate::form::ValidationError],
    success: Option<&str>,
    values: Option<&serde_json::Value>,
) -> Response {
    let mut context = tera::Context::new();
    let viewer = super::helpers::get_user_context(session, state).await;
    if let Some(success) = success {
        context.insert("success", success);
    } else {
        context.insert(
            "external_providers",
            &super::external_login::buttons(state)
                .await
                .unwrap_or_default(),
        );
        let mut form =
            build_register_form(values, &super::helpers::password_minlength(state).await);
        if super::external_login::prefill(session).await.is_some() {
            form.elements.remove("password");
            form.elements.remove("confirm_password");
            form = form.element(
                "external_registration",
                crate::form::FormElement::hidden().default_value("1"),
            );
        }
        match super::admin_form::render_as(state, session, &viewer, form, errors).await {
            Ok(html) => context.insert("register_form", &html),
            Err(refusal) => return refusal,
        }
    }
    super::helpers::add_site_mail_notice(state, &mut context);
    super::helpers::inject_site_context_for(
        state,
        session,
        &viewer,
        &mut context,
        "/user/register",
    )
    .await;

    match state.theme().tera().render("user/register.html", &context) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render register form");
            super::helpers::render_server_error("The registration form could not be displayed.")
        }
    }
}

/// Registration form submit handler.
///
/// POST /user/register
/// - Checks the form through the forms pipeline (CSRF, saved state,
///   `tap_form_validate`), with the input, uniqueness and access rule checks
/// - Creates inactive user, sends verification email
async fn register_form_submit(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = crate::content::submission::PostedForm(pairs);
    let mode = registration_mode(&state).await;
    if !mode.is_open() {
        return registration_closed().into_response();
    }

    // The `register` bucket is counted once, per client IP, by the rate-limit
    // middleware (`categorize_path` puts this path in it). It used to be counted
    // here as well, which spent each attempt twice.

    let viewer = super::helpers::get_user_context(&session, &state).await;
    let password = posted.get("password").unwrap_or_default().to_string();
    let username = posted
        .get("username")
        .unwrap_or_default()
        .trim()
        .to_string();
    let mail = posted.get("mail").unwrap_or_default().trim().to_string();

    let values = serde_json::json!({
        "username": username,
        "mail": mail,
    });

    // Verify CSRF token and the form state first, so nothing is looked up
    // for a forged request.
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_register",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => Ok(form_state),
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => Err(errors),
    };

    let external = if posted.get("external_registration") == Some("1") {
        match super::external_login::registration(&state, &session).await {
            Ok(pending) => Some(pending),
            Err(_) => {
                return super::helpers::render_error(
                    "External registration expired. Start again with your provider.",
                );
            }
        }
    } else {
        None
    };
    // Validate input
    let mut messages = Vec::new();
    validate_registration_input(
        &state,
        &username,
        &mail,
        external.is_none().then_some(password.as_str()),
        &client_ip.0,
        &mut messages,
    )
    .await;

    if external.is_none() && password != posted.get("confirm_password").unwrap_or_default() {
        messages.push("Passwords do not match.".to_string());
    }

    let mut errors = match &form_state {
        Ok(_) => Vec::new(),
        Err(errors) => errors.clone(),
    };
    errors.extend(messages.into_iter().map(crate::form::ValidationError::form));
    let form_state = match form_state {
        Ok(form_state) if errors.is_empty() => form_state,
        _ => {
            return render_register_form(&state, &session, &errors, None, Some(&values)).await;
        }
    };

    // Create inactive user
    match do_register(
        &state,
        &username,
        &mail,
        &password,
        mode.needs_approval(),
        external.as_ref(),
    )
    .await
    {
        Ok(result) => {
            state
                .forms()
                .submitted(
                    &form_state,
                    &posted,
                    None,
                    &super::item_form::tap_state(&state, &viewer),
                )
                .await;
            if external.is_some() {
                super::external_login::clear_pending(&session).await;
            }
            let message = registration_message(&result);
            render_register_form(&state, &session, &[], Some(&message), None).await
        }
        Err(e) => {
            tracing::error!(error = %e, "registration failed");
            // Check for DB unique constraint violation (TOCTOU race)
            let msg = if is_unique_violation(&e) {
                "Username or email is already in use."
            } else {
                "An unexpected error occurred. Please try again later."
            };
            let errors = [crate::form::ValidationError::form(msg)];
            render_register_form(&state, &session, &errors, None, Some(&values)).await
        }
    }
}

/// Validate registration input fields.
async fn validate_registration_input(
    state: &AppState,
    username: &str,
    mail: &str,
    password: Option<&str>,
    client_ip: &str,
    errors: &mut Vec<String>,
) {
    let username = username.trim();
    let mail = mail.trim();

    // Access rules (B108). One message per blocked type; the uniqueness check
    // below still runs, so a blocked value is not told apart from a taken one
    // by what else the form says.
    for rule_type in crate::services::access_rule::blocked_types(
        state.db(),
        Some(username).filter(|u| !u.is_empty()),
        Some(mail).filter(|m| !m.is_empty()),
        Some(client_ip),
    )
    .await
    {
        errors.push(crate::services::access_rule::refusal_message(rule_type).to_string());
    }

    if let Err(msg) = validate_username(username) {
        errors.push(msg.to_string());
    }

    if mail.is_empty() {
        errors.push("Email address is required.".to_string());
    } else if !is_valid_email(mail) || mail.parse::<lettre::Address>().is_err() {
        // The second check is the mail library's own: an address it cannot
        // parse could never receive the verification mail queued with the
        // account, and that queue is in the account's transaction (BG18).
        errors.push("Please enter a valid email address.".to_string());
    }

    if let Some(password) = password
        && let Err(msg) = validate_password(state, password).await
    {
        errors.push(msg);
    }

    // Uniqueness. A taken name is said to be taken, by name: names are public
    // (every post shows its author's), so saying so tells nobody anything, and
    // a visitor who cannot tell which field to change cannot register (B156,
    // Drupal's "The name … is already taken."). A taken e-mail address is
    // still told apart from nothing in particular: only when the name is free
    // does the form say the name or address is in use, exactly as it did, so
    // no address is confirmed that was not before.
    if !username.is_empty()
        && let Ok(Some(_)) = state.users().find_by_name(username).await
    {
        errors.push(name_taken_message(username));
        return;
    }

    if !mail.is_empty()
        && is_valid_email(mail)
        && let Ok(Some(_)) = state.users().find_by_mail(mail).await
    {
        errors.push("Username or email is already in use.".to_string());
    }
}

/// What the registration form says when the name asked for belongs to an
/// account already.
fn name_taken_message(name: &str) -> String {
    format!("The name {name} is already taken.")
}

/// Result of a successful registration.
struct RegistrationResult {
    /// Whether a verification email was queued (mail is configured).
    email_sent: bool,
    /// Whether the account waits for an administrator (approval mode).
    pending_approval: bool,
}

/// The key in a user's `data` that marks an account registered under
/// [`RegistrationMode::Approval`](crate::models::RegistrationMode): confirming
/// its address does not activate it; an administrator does.
pub const PENDING_APPROVAL_KEY: &str = "pending_approval";

/// What the visitor is told once their registration is saved: what happened,
/// and what happens next.
fn registration_message(result: &RegistrationResult) -> String {
    match (result.pending_approval, result.email_sent) {
        (true, true) => "Thank you for applying for an account. Your account is currently \
                         pending approval by the site administrator. In the meantime, check \
                         your email for a link to confirm your address."
            .to_string(),
        (true, false) => "Thank you for applying for an account. Your account is currently \
                          pending approval by the site administrator."
            .to_string(),
        (false, true) => "Registration successful! Check your email for a verification link \
                          to activate your account."
            .to_string(),
        (false, false) => "Registration successful! However, we were unable to send the \
                           verification email. Please contact the site administrator to \
                           activate your account."
            .to_string(),
    }
}

/// Core registration logic shared by form and JSON handlers.
///
/// The account and its mail (the verification link, and the administrator's
/// notice when `notify_admin_on_register` is on) are written in one
/// transaction (BG18): a registration that fails sends nothing, and one that
/// succeeds always sends, whatever the mail server is doing at the time. The
/// verification token is minted by the mail worker when it sends, so it is
/// never stored in the clear.
async fn do_register(
    state: &AppState,
    username: &str,
    mail: &str,
    password: &str,
    needs_approval: bool,
    external: Option<&super::external_login::Pending>,
) -> anyhow::Result<RegistrationResult> {
    let input = CreateUser {
        name: username.trim().to_string(),
        password: password.to_string(),
        mail: mail.trim().to_string(),
        display_name: String::new(),
    };

    // Create user with status=0 (inactive, pending email verification)
    // Registration is an anonymous action — no authenticated user context.
    let user_ctx = crate::tap::UserContext::anonymous();

    let email = state.account_mail();
    let mail_settings = if email.is_some() {
        let site_name = SiteConfig::site_name_here(state.db())
            .await
            .unwrap_or_default();
        let notify_admin = SiteConfig::get(state.db(), "notify_admin_on_register")
            .await
            .ok()
            .flatten()
            .is_some_and(|v| v.as_bool().unwrap_or(false));
        let admin_mail = if notify_admin {
            SiteConfig::site_mail(state.db()).await.unwrap_or_default()
        } else {
            String::new()
        };
        Some((site_name, admin_mail, state.mail_base_url()))
    } else {
        None
    };
    let pass = if external.is_some() {
        String::new()
    } else {
        crate::models::user::stored_password(password)?
    };
    let mut tx = state.db().begin().await?;
    let user = state
        .users()
        .create_in(&mut tx, input, &pass, 0, &user_ctx, "registration")
        .await?;
    if let Some(external) = external {
        external.attach_registration(&mut tx, user.id).await?;
    }
    if let (Some(email_service), Some((site_name, admin_mail, site_url))) = (email, mail_settings) {
        let user_name = username.trim().to_owned();
        let user_mail = mail.trim().to_owned();
        let tera = state.theme().tera();
        let verify_url = format!(
            "{site_url}/user/verify/{}",
            crate::services::email::SECRET_MARKER
        );
        let body = format!(
            "Welcome to {site_name}!\n\n\
                 To activate your account, visit the following link:\n\
                 {verify_url}\n\n\
                 If you did not register for an account, you can safely ignore this email.\n\n\
                 This link will expire in 24 hours."
        );
        let mut messages = vec![
            NewMail::account(
                "registration_verify",
                &user_mail,
                &format!("Verify your account at {site_name}"),
                &body,
            )
            .secret(MailSecret::Verification {
                user_id: user.id,
                purpose: PURPOSE_REGISTRATION.to_string(),
            })
            .dedupe(format!("register:{}", user.id)),
        ];
        if !admin_mail.is_empty() {
            let action_url = format!("{site_url}/admin/users");
            let subject = format!("New user registration at {site_name}: {user_name}");
            let mut ctx = tera::Context::new();
            ctx.insert("site_name", &site_name);
            ctx.insert("username", &user_name);
            ctx.insert("user_email", &user_mail);
            ctx.insert("action_url", &action_url);
            ctx.insert("subject", &subject);
            match crate::services::email_templates::render(tera, "admin_new_user", &ctx) {
                Ok((html, text)) => {
                    let notice =
                        NewMail::notification("admin_new_user", &admin_mail, &subject, &text)
                            .html(html)
                            .dedupe(format!("admin-new-user:{}", user.id));
                    // A notice to the site's own address that cannot be sent
                    // must not refuse the registration.
                    match notice.validate() {
                        Ok(()) => messages.push(notice),
                        Err(e) => tracing::warn!(
                            error = %e,
                            "admin registration notification cannot be sent"
                        ),
                    }
                }
                Err(e) => tracing::warn!(
                    error = %e,
                    "admin registration notification: template render failed"
                ),
            }
        }
        for message in messages {
            email_service.queue(&mut *tx, message).await?;
        }
    }
    let approval = if needs_approval {
        state
            .users()
            .update_in(
                &mut tx,
                user.id,
                crate::models::UpdateUser {
                    data: Some(serde_json::json!({ PENDING_APPROVAL_KEY: true })),
                    ..Default::default()
                },
                &user_ctx,
            )
            .await?
    } else {
        None
    };
    tx.commit().await?;
    if let Some(email_service) = email {
        email_service.wake();
    } else if state.email().is_none() {
        tracing::warn!(user_id=%user.id,"SMTP not configured; verification email not sent");
    }
    let committed_user = approval.as_ref().map_or(&user, |update| &update.user);
    state
        .users()
        .created_with_status(committed_user, 0, &user_ctx)
        .await;
    if let Some(update) = approval.as_ref() {
        state.users().updated(update, &user_ctx).await;
    }
    info!(user_id = %user.id, "user registered (pending verification)");
    Ok(RegistrationResult {
        email_sent: email.is_some(),
        pending_approval: needs_approval,
    })
}

/// JSON registration handler.
///
/// POST /user/register/json — JSON registration endpoint for API clients.
///
/// Creates an inactive user and sends a verification email.
///
/// # CSRF
///
/// This endpoint does **not** require a CSRF token because it accepts
/// `application/json` bodies, which cannot be submitted by cross-origin
/// HTML forms (the browser's same-origin policy blocks `Content-Type:
/// application/json` from `<form>` elements). The `register` rate limit
/// (applied by the middleware) provides additional abuse protection.
async fn register_json(
    State(state): State<AppState>,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    session: Session,
    Json(request): Json<RegisterJsonRequest>,
) -> Result<Json<JsonSuccess>, AppError> {
    // The `register` bucket is counted once, per client IP, by the rate-limit
    // middleware (`categorize_path` puts this path in it). It used to be counted
    // here as well, which spent each attempt twice.

    let mode = registration_mode(&state).await;
    if !mode.is_open() {
        return Err(registration_closed());
    }

    // It stands for `user_register`: the human check token comes in the body.
    json_human_check(
        &state,
        &session,
        "user_register",
        &request.extra,
        &client_ip.0,
    )
    .await?;

    // Validate
    let mut errors = Vec::new();
    validate_registration_input(
        &state,
        &request.username,
        &request.mail,
        Some(&request.password),
        &client_ip.0,
        &mut errors,
    )
    .await;

    // Validate password confirmation if provided
    if let Some(ref confirm) = request.confirm_password
        && confirm != &request.password
    {
        errors.push("Passwords do not match.".to_string());
    }

    if !errors.is_empty() {
        return Err(AppError::bad_request(errors.join(" ")));
    }

    match do_register(
        &state,
        &request.username,
        &request.mail,
        &request.password,
        mode.needs_approval(),
        None,
    )
    .await
    {
        Ok(result) => {
            let message = if result.pending_approval {
                registration_message(&result)
            } else if result.email_sent {
                "Registration successful. Check your email for a verification link.".to_string()
            } else {
                "Registration successful. However, the verification email could not be sent. \
                 Please contact the site administrator."
                    .to_string()
            };
            Ok(Json(JsonSuccess {
                success: true,
                message,
            }))
        }
        Err(e) => {
            if is_unique_violation(&e) {
                Err(AppError::conflict("Username or email is already in use."))
            } else {
                Err(AppError::internal_ctx(e, "registration"))
            }
        }
    }
}

/// Email verification handler.
///
/// GET /user/verify/{token}
/// - Validates the token, activates the user, redirects to login
async fn verify_email(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Path(token): Path<String>,
) -> Response {
    // Rate limit verification attempts to prevent token brute-force
    let client_id = client_ip.0;
    if let Err(retry_after) = state.rate_limiter().check("verify_email", &client_id).await {
        return crate::middleware::rate_limit_response(retry_after);
    }

    let verification =
        match EmailVerificationToken::find_valid(state.db(), &token, PURPOSE_REGISTRATION).await {
            Ok(Some(v)) => v,
            Ok(None) => {
                // Offer registering again only where the form will not refuse.
                let register_again = if registration_mode(&state).await.is_open() {
                    format!(
                        "<p><a href=\"{}/user/register\">Register again</a></p>",
                        crate::i18n::request_language_prefix()
                    )
                } else {
                    String::new()
                };
                return Html(format!(
                    "<h1>Verification Failed</h1>\
                     <p>Invalid or expired verification link.</p>{register_again}"
                ))
                .into_response();
            }
            Err(e) => {
                tracing::error!(error = %e, "database error during email verification");
                return crate::error::AppError::with_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error",
                )
                .into_response();
            }
        };

    // Mark token as used first to prevent replay if activation fails midway
    if let Err(e) = EmailVerificationToken::mark_used(state.db(), verification.id).await {
        tracing::warn!(error = %e, "failed to mark verification token as used");
    }

    // Invalidate any other verification tokens for this user
    if let Err(e) =
        EmailVerificationToken::invalidate_user_tokens(state.db(), verification.user_id).await
    {
        tracing::warn!(error = %e, "failed to invalidate remaining verification tokens");
    }

    // An account registered under approval stays blocked: confirming the
    // address is the visitor's half, activating it is an administrator's.
    let pending_approval = state
        .users()
        .find_by_id(verification.user_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|u| u.data.get(PENDING_APPROVAL_KEY) == Some(&serde_json::json!(true)));
    if pending_approval {
        info!(user_id = %verification.user_id, "email verified, account awaits approval");
        let _ = session
            .insert(
                SESSION_LOGIN_NOTICE,
                "Your e-mail address is confirmed. Your account is pending approval by the \
                 site administrator; you can sign in once it has been activated.",
            )
            .await;
        return Redirect::to("/user/login").into_response();
    }

    // Activate the user (status=1)
    // Email verification is a system action — use anonymous context since
    // the user doesn't have a session yet.
    let user_ctx = crate::tap::UserContext::anonymous();
    if let Err(e) = state
        .users()
        .update(
            verification.user_id,
            crate::models::UpdateUser {
                status: Some(1),
                ..Default::default()
            },
            &user_ctx,
        )
        .await
    {
        tracing::error!(error = %e, user_id = %verification.user_id, "failed to activate user");
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to activate account",
        )
        .into_response();
    }

    info!(user_id = %verification.user_id, "email verified, account activated");

    Redirect::to("/user/login").into_response()
}

/// Email change verification handler.
///
/// GET /user/verify-email/{token}
/// - Validates the token, updates the user's email to the pending address
async fn verify_email_change(
    State(state): State<AppState>,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Path(token): Path<String>,
) -> Response {
    // Rate limit verification attempts to prevent token brute-force
    let client_id = client_ip.0;
    if let Err(retry_after) = state.rate_limiter().check("verify_email", &client_id).await {
        return crate::middleware::rate_limit_response(retry_after);
    }

    let verification =
        match EmailVerificationToken::find_valid(state.db(), &token, PURPOSE_EMAIL_CHANGE).await {
            Ok(Some(v)) => v,
            Ok(None) => {
                return Html(
                    "<h1>Verification Failed</h1>\
                 <p>Invalid or expired verification link.</p>\
                 <p><a href=\"/user/profile\">Return to profile</a></p>"
                        .to_string(),
                )
                .into_response();
            }
            Err(e) => {
                tracing::error!(error = %e, "database error during email change verification");
                return crate::error::AppError::with_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error",
                )
                .into_response();
            }
        };

    // Get the user and check for pending_email in data
    let Some(user) = state
        .users()
        .find_by_id(verification.user_id)
        .await
        .ok()
        .flatten()
    else {
        return crate::error::AppError::with_status(StatusCode::NOT_FOUND, "User not found")
            .into_response();
    };

    let pending_email = user
        .data
        .get("pending_email")
        .and_then(|v| v.as_str())
        .map(String::from);

    let Some(new_email) = pending_email else {
        return Html(
            "<h1>No Pending Change</h1>\
             <p>There is no pending email change for this account.</p>\
             <p><a href=\"/user/profile\">Return to profile</a></p>"
                .to_string(),
        )
        .into_response();
    };

    // Re-validate the pending email address (defensive — the value was validated
    // when the change was requested, but user.data is mutable by other code paths)
    if !is_valid_email(&new_email) {
        // Clear stale data first — if this fails, the token is still valid for retry.
        clear_pending_email(&state, &user).await;
        let _ = EmailVerificationToken::mark_used(state.db(), verification.id).await;
        return Html(
            "<h1>Email Change Failed</h1>\
             <p>The pending email address is invalid. \
             Please update your profile with a valid email address.</p>\
             <p><a href=\"/user/profile\">Return to profile</a></p>"
                .to_string(),
        )
        .into_response();
    }

    // Re-check email uniqueness at verification time to prevent race condition
    // (another user may have registered with this email since the change was requested)
    if let Ok(Some(_)) = state.users().find_by_mail(&new_email).await {
        // Clear stale data first — if this fails, the token is still valid for retry.
        clear_pending_email(&state, &user).await;
        let _ = EmailVerificationToken::mark_used(state.db(), verification.id).await;
        return Html(
            "<h1>Email Change Failed</h1>\
             <p>This email address is now in use by another account. \
             Please update your profile with a different email address.</p>\
             <p><a href=\"/user/profile\">Return to profile</a></p>"
                .to_string(),
        )
        .into_response();
    }

    // Mark token as used first to prevent replay if email update fails midway
    if let Err(e) = EmailVerificationToken::mark_used(state.db(), verification.id).await {
        tracing::warn!(error = %e, "failed to mark email change token as used");
    }

    // Invalidate remaining tokens
    if let Err(e) =
        EmailVerificationToken::invalidate_user_tokens(state.db(), verification.user_id).await
    {
        tracing::warn!(error = %e, "failed to invalidate remaining verification tokens");
    }

    // Update the user's email and clear pending_email from data
    let mut data = user.data.clone();
    if let Some(obj) = data.as_object_mut() {
        obj.remove("pending_email");
    }

    let update = crate::models::UpdateUser {
        mail: Some(new_email),
        data: Some(data),
        ..Default::default()
    };

    // Email change verification is a self-service action: the acting principal
    // is the owning user, carrying their real permissions (see
    // `user_context_for`). It is not an authorization gate — the token above is
    // — but it is the principal every `tap_user_update` listener sees, so it has
    // to be the truth about who acted.
    let user_ctx = super::helpers::user_context_for(&state, &user).await;
    if let Err(e) = state.users().update(user.id, update, &user_ctx).await {
        tracing::error!(error = %e, user_id = %user.id, "failed to update email");
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update email",
        )
        .into_response();
    }

    info!(user_id = %user.id, "email address updated via verification");

    Redirect::to("/user/profile").into_response()
}

/// Remove stale `pending_email` from a user's JSONB data after a failed
/// email-change verification (invalid address or uniqueness conflict).
///
/// No-ops (without a DB round-trip) if `pending_email` is not present.
async fn clear_pending_email(state: &AppState, user: &User) {
    let has_key = user
        .data
        .as_object()
        .is_some_and(|obj| obj.contains_key("pending_email"));
    if !has_key {
        return;
    }

    let mut data = user.data.clone();
    if let Some(obj) = data.as_object_mut() {
        obj.remove("pending_email");
    }
    let update = crate::models::UpdateUser {
        data: Some(data),
        ..Default::default()
    };
    let user_ctx = super::helpers::user_context_for(state, user).await;
    if let Err(e) = state.users().update(user.id, update, &user_ctx).await {
        tracing::warn!(error = %e, user_id = %user.id, "failed to clear pending_email");
    }
}

// ─── Profile & Password Management ──────────────────────────────────────────

/// Profile edit form request.
struct ProfileFormRequest {
    name: String,
    mail: String,
    display_name: String,
    timezone: String,
    data_retention_days: String,
    current_password: String,
}

impl ProfileFormRequest {
    /// The profile fields out of a posted form.
    fn from_posted(posted: &crate::content::submission::PostedForm) -> Self {
        let get = |name: &str| posted.get(name).unwrap_or_default().to_string();
        Self {
            name: get("name"),
            mail: get("mail"),
            display_name: get("display_name"),
            timezone: get("timezone"),
            data_retention_days: get("data_retention_days"),
            current_password: get("current_password"),
        }
    }
}

/// Get the current active user from session, or redirect to login.
///
/// Returns the user only if they exist AND have an active account (status=1).
/// Blocked or deactivated users are redirected to login.
async fn get_current_user(state: &AppState, session: &Session) -> Result<User, Response> {
    super::helpers::require_login(state, session).await
}

/// The profile form, `user_profile_form`, showing `values` (name, mail,
/// timezone). It goes through `FormService::build` like every other form, so
/// `tap_form_alter` reaches it. The email address is required only of an
/// account that has one (`mail_required`): an account created without one
/// can still save its name and timezone.
fn build_profile_form(values: &serde_json::Value, mail_required: bool) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let text = |key: &str| {
        values
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let mut mail = FormElement::input("email")
        .title("Email address")
        .default_value(text("mail"))
        .weight(1);
    if mail_required {
        mail = mail.required();
    }
    Form::new("user_profile_form")
        .action("/user/profile")
        .element(
            "name",
            FormElement::textfield()
                .title("Username")
                .required()
                .default_value(text("name"))
                .weight(0),
        )
        .element("mail", mail)
        .element(
            "display_name",
            FormElement::textfield()
                .title("Display name")
                .description(
                    "Shown to readers in place of your username (item bylines, comments, \
                     feeds). Leave blank to show your username.",
                )
                .default_value(text("display_name"))
                .attribute("maxlength", "255")
                .weight(2),
        )
        .element(
            "timezone",
            FormElement::textfield()
                .title("Timezone")
                .placeholder("e.g., America/New_York")
                .default_value(text("timezone"))
                .weight(3),
        )
        .element(
            "data_retention_days",
            FormElement::input("number")
                .title("Delete what I post after (days)")
                .description(
                    "Optional. New items you create are deleted this many days after you \
                     create them. Leave empty to keep them. Changing it does not change \
                     items you have already posted.",
                )
                .attribute("min", "1")
                .attribute("max", crate::content::MAX_RETENTION_DAYS.to_string())
                .attribute("step", "1")
                .default_value(text("data_retention_days"))
                .weight(3),
        )
        .element(
            "current_password",
            FormElement::password()
                .title("Current password")
                .placeholder("Required to change username or email")
                .description("Required when changing your username or email address.")
                .weight(4),
        )
        // After the fields of the profile, however many there are.
        .element(
            "op",
            FormElement::submit("Save profile").weight(crate::content::SUBMIT_WEIGHT),
        )
}

/// The password change form on the profile page, `user_password_change`.
/// Its inputs are all passwords, so a plugin is handed no values.
/// `min_length` is the site's minimum, as the new password fields' `minlength`.
fn build_password_form(min_length: &str) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let password = |title: &str, weight: i32, autocomplete: &str| {
        FormElement::password()
            .title(title)
            .required()
            .attribute("autocomplete", autocomplete)
            .weight(weight)
    };
    Form::new("user_password_change")
        .action("/user/password")
        .element(
            "current_password",
            password("Current password", 0, "current-password"),
        )
        .element(
            "new_password",
            password("New password", 1, "new-password").attribute("minlength", min_length),
        )
        .element(
            "confirm_password",
            password("Confirm new password", 2, "new-password").attribute("minlength", min_length),
        )
        .element("op", FormElement::submit("Change password").weight(100))
}

/// One "Resubscribe" form on the profile page, `user_mail_resubscribe`, for
/// the plugin `plugin`.
fn build_resubscribe_form(plugin: &str) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new("user_mail_resubscribe")
        .action("/user/mail/resubscribe")
        .attribute("class", "mail-preferences__form")
        .element("plugin", FormElement::hidden().default_value(plugin))
        .element("op", FormElement::submit("Resubscribe").weight(100))
}

/// What the profile page shows besides the stored values: each form's errors,
/// the values a refused profile submission carried, and a success message.
#[derive(Default)]
pub(crate) struct ProfilePage<'a> {
    /// Errors on the profile form.
    pub profile_errors: Vec<crate::form::ValidationError>,
    /// Errors on the password change form.
    pub password_errors: Vec<crate::form::ValidationError>,
    /// Errors on a resubscribe form, shown on every one.
    pub mail_errors: Vec<crate::form::ValidationError>,
    /// What was saved.
    pub success: Option<&'a str>,
    /// The submitted account values, shown in place of the stored ones.
    pub values: Option<serde_json::Value>,
    /// The submission the profile's fields are shown again from, with it.
    pub posted: Option<&'a crate::content::submission::PostedForm>,
    /// The fields of the profile that submission has a value of, and what they showed.
    pub typed_in: super::user_profile_form::TypedIn,
}

/// Render the profile page for `user`.
///
/// Every form on it (profile, password change, one resubscribe form per
/// plugin the member opted out of) is built through the forms pipeline and
/// shows its own errors.
pub(crate) async fn render_profile(
    state: &AppState,
    session: &Session,
    user: &User,
    page: ProfilePage<'_>,
) -> Response {
    let stored = serde_json::json!({
        "name": user.name,
        "mail": user.mail,
        "display_name": user.display_name,
        "timezone": user.timezone,
        "data_retention_days": user.data_retention_days.map(|d| d.to_string()),
    });
    let user_ctx = super::helpers::user_context_for(state, user).await;
    let render =
        |form, errors| super::admin_form::render_as(state, session, &user_ctx, form, errors);
    let form = build_profile_form(
        page.values.as_ref().unwrap_or(&stored),
        user.mail_address().is_some(),
    );
    let form = super::user_profile_form::build(
        state,
        session,
        &user_ctx,
        form,
        page.posted,
        &page.typed_in,
    )
    .await
    .and_then(|form| {
        state
            .theme()
            .render_form_with_errors(&form, &page.profile_errors)
    });
    let form = match form {
        Ok(html) => html,
        Err(e) => {
            tracing::error!(error = %e, "failed to build the profile form");
            return super::helpers::render_server_error("The form could not be displayed.");
        }
    };
    let min_length = super::helpers::password_minlength(state).await;
    let password_form = match render(build_password_form(&min_length), &page.password_errors).await
    {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };

    let mut context = tera::Context::new();
    context.insert(
        "external_login_enabled",
        &state.is_plugin_enabled(crate::plugin::names::OIDC_LOGIN),
    );
    context.insert("oauth_enabled", &state.oauth().is_some());
    // No link to a page that could only say it is not available here: without
    // a key, only somebody whose factor is on has something to read there.
    let two_factor = state.secret_box().is_some()
        || crate::services::second_factor::is_on(state.db(), user.id)
            .await
            .unwrap_or(true);
    context.insert("two_factor_available", &two_factor);
    context.insert("profile_form", &form);
    context.insert("password_form", &password_form);
    if let Some(success) = page.success {
        context.insert("success", success);
    }
    // The plugins this member opted out of mailing them, each with a
    // Resubscribe button. Nothing is shown when there are none.
    match crate::models::user_mail_preference::opted_out_plugins(state.db(), user.id).await {
        Ok(plugins) if !plugins.is_empty() => {
            let mut opt_outs = Vec::new();
            for plugin in &plugins {
                let form = match render(build_resubscribe_form(plugin), &page.mail_errors).await {
                    Ok(html) => html,
                    Err(refusal) => return refusal,
                };
                opt_outs.push(serde_json::json!({
                    "plugin": plugin,
                    "label": super::mail_preference::plugin_label(state, plugin),
                    "form": form,
                }));
            }
            context.insert("mail_opt_outs", &opt_outs);
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "failed to list mail opt outs"),
    }
    super::helpers::inject_site_context(state, session, &mut context, "/user/profile").await;

    match state.theme().tera().render("user/profile.html", &context) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render profile form");
            super::helpers::render_server_error("The profile page could not be displayed.")
        }
    }
}

/// Profile view/edit form handler.
///
/// GET /user/profile
async fn profile_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match get_current_user(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    render_profile(&state, &session, &user, ProfilePage::default()).await
}

/// Profile update handler.
///
/// POST /user/profile
async fn profile_update(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = crate::content::submission::PostedForm(pairs);
    let user = match get_current_user(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    // Rate limit profile updates per user
    if let Err(retry_after) = state
        .rate_limiter()
        .check("profile", &user.id.to_string())
        .await
    {
        return crate::middleware::rate_limit_response(retry_after);
    }

    // CSRF, the form state, and `tap_form_validate`, through the pipeline.
    let user_ctx = super::helpers::user_context_for(&state, &user).await;
    let tap_state = super::item_form::tap_state(&state, &user_ctx);
    let super::user_profile_form::Checked {
        form_state,
        profile,
        errors: field_errors,
        typed_in,
        mut withheld,
    } = match super::user_profile_form::check(
        &state,
        &session,
        &user_ctx,
        &posted,
        "user_profile_form",
    )
    .await
    {
        Ok(checked) => checked,
        Err(refusal) => return refusal,
    };
    let mut errors: Vec<String> = Vec::new();
    let form = ProfileFormRequest::from_posted(&posted);

    let name = form.name.trim();
    let mail = form.mail.trim();
    let display_name = form.display_name.trim();
    let timezone = form.timezone.trim();
    let email_changing = !mail.eq_ignore_ascii_case(&user.mail);
    let name_changing = !name.eq_ignore_ascii_case(&user.name);

    // Build form values for re-rendering on validation errors
    let form_values = serde_json::json!({
        "name": name,
        "mail": mail,
        "display_name": display_name,
        "timezone": timezone,
        "data_retention_days": form.data_retention_days.trim(),
    });
    let retention = super::item_form::parse_retention_days(&form.data_retention_days);
    if let Err(msg) = &retention {
        errors.push(msg.clone());
    }

    if let Err(msg) = validate_username(name) {
        errors.push(msg.to_string());
    }

    if let Err(msg) = super::helpers::validate_display_name(display_name) {
        errors.push(msg.to_string());
    }

    if mail.is_empty() {
        // An account created without an address may keep having none; one
        // that has an address cannot clear it here.
        if user.mail_address().is_some() {
            errors.push("Email address is required.".to_string());
        }
    } else if !is_valid_email(mail) || mail.parse::<lettre::Address>().is_err() {
        // The mail library's own parse too: the confirmation is queued to this
        // address, and one it cannot parse would never be sent (BG18).
        errors.push("Please enter a valid email address.".to_string());
    }

    if !timezone.is_empty() && !is_valid_timezone(timezone) {
        errors.push("Please enter a valid timezone (e.g., America/New_York).".to_string());
    }

    // Require current password when changing username or email (login credentials)
    if email_changing || name_changing {
        if form.current_password.is_empty()
            && !matches!(
                state.lockout().is_locked(&user.name, &client_ip.0).await,
                Ok(true)
            )
        {
            errors
                .push("Current password is required to change your username or email.".to_string());
        } else {
            errors.extend(
                refused_current_password(&state, &user, &form.current_password, &client_ip.0).await,
            );
        }
    }

    // Check uniqueness — use generic message to prevent enumeration.
    // Exclude the user's own record to allow case-only changes (e.g. alice → Alice).
    let mut uniqueness_conflict = false;

    if name_changing
        && !name.is_empty()
        && let Ok(Some(existing)) = state.users().find_by_name(name).await
        && existing.id != user.id
    {
        uniqueness_conflict = true;
    }

    if email_changing
        && !mail.is_empty()
        && let Ok(Some(existing)) = state.users().find_by_mail(mail).await
        && existing.id != user.id
    {
        uniqueness_conflict = true;
    }

    if uniqueness_conflict {
        errors.push("Username or email is already in use.".to_string());
    }

    if !errors.is_empty() || form_state.is_none() {
        let mut profile_errors = field_errors;
        // What the save would refuse of the profile, said now with the rest.
        if let Some((id, fields)) = profile {
            let fields = serde_json::Value::Object(fields);
            match Box::pin(state.items().profile_problems(id, fields, &user_ctx)).await {
                Ok(refused) => {
                    let refused = refused.map(anyhow::Error::from);
                    let beside = refused
                        .as_ref()
                        .and_then(super::admin_content::write_refusal);
                    profile_errors.extend(beside.unwrap_or_default());
                }
                Err(e) => tracing::error!(error = %e, "failed to check a profile"),
            }
        }
        profile_errors.extend(errors.into_iter().map(crate::form::ValidationError::form));
        return render_profile(
            &state,
            &session,
            &user,
            ProfilePage {
                profile_errors,
                values: Some(form_values),
                posted: Some(&posted),
                typed_in,
                ..Default::default()
            },
        )
        .await;
    }

    // Build update — do NOT change email directly; require verification.
    // Always persist name changes including case-only changes (e.g. alice → Alice).
    let update = crate::models::UpdateUser {
        name: if name != user.name {
            Some(name.to_string())
        } else {
            None
        },
        timezone: if timezone != user.timezone.as_deref().unwrap_or("") {
            Some(timezone.to_string())
        } else {
            None
        },
        display_name: if display_name != user.display_name {
            Some(display_name.to_string())
        } else {
            None
        },
        // Only the member's own default, not what they already posted.
        data_retention_days: retention
            .ok()
            .filter(|days| *days != user.data_retention_days),
        ..Default::default()
    };

    // If email is changing, store pending_email and send verification
    let pending_email_data = if email_changing {
        let mut data = user.data.clone();
        if let Some(obj) = data.as_object_mut() {
            obj.insert(
                "pending_email".to_string(),
                serde_json::Value::String(mail.to_string()),
            );
        }
        Some(data)
    } else {
        None
    };

    // Merge data update into the main update if needed
    let update = if let Some(data) = pending_email_data {
        crate::models::UpdateUser {
            data: Some(data),
            ..update
        }
    } else {
        update
    };

    // Profile update is a self-service action; the acting principal is the
    // owner, with their real permissions.
    let saved = match profile {
        Some((id, fields)) => {
            let input = crate::models::UpdateItem {
                fields: Some(serde_json::Value::Object(fields)),
                ..Default::default()
            };
            let account = crate::content::profile_kind::AccountWrite::new(
                state.users(),
                user.id,
                update.clone(),
                &user_ctx,
            );
            // Boxed: an item's save is a large future.
            let done = Box::pin(state.items().update_with_account(id, input, &account)).await;
            // A plugin that guards fields stopped answering since the form was checked: the
            // account is saved as it is when that is known before.
            withheld = done.as_ref().is_err_and(|e| {
                use crate::content::WriteDenied;
                matches!(e.downcast_ref(), Some(WriteDenied::Fields(_)))
                    && state.items().hides_every_field(&user_ctx)
            });
            match withheld {
                true => state.users().update(user.id, update, &user_ctx).await,
                false => done,
            }
        }
        None => state.users().update(user.id, update, &user_ctx).await,
    };
    match saved {
        Ok(Some(updated_user)) => {
            if let Some(form_state) = &form_state {
                let saved = match withheld {
                    true => &super::user_profile_form::without(&state, &posted, &typed_in),
                    false => &posted,
                };
                state
                    .forms()
                    .submitted(form_state, saved, None, &tap_state)
                    .await;
            }

            // Cycle session ID after credential changes to prevent fixation
            if name_changing && let Err(e) = session.cycle_id().await {
                tracing::warn!(error = %e, user_id = %user.id, "failed to cycle session ID after username change");
            }

            // Send verification email if email is changing
            if email_changing {
                // Invalidate any outstanding tokens before creating a new one
                if let Err(e) =
                    EmailVerificationToken::invalidate_user_tokens(state.db(), user.id).await
                {
                    tracing::warn!(error = %e, "failed to invalidate old verification tokens");
                }

                // Queue the confirmation; the worker mints the token when it
                // sends, so it is never stored in the clear (BG18).
                if let Some(email_service) = state.account_mail() {
                    let site_name = SiteConfig::site_name_here(state.db())
                        .await
                        .unwrap_or_default();
                    let verify_url = format!(
                        "{}/user/verify-email/{}",
                        state.mail_base_url(),
                        crate::services::email::SECRET_MARKER
                    );
                    let body = format!(
                        "You requested to change your email address at {site_name}.\n\n\
                         To confirm this change, visit the following link:\n\
                         {verify_url}\n\n\
                         If you did not request this change, you can safely ignore this email.\n\n\
                         This link will expire in 24 hours."
                    );
                    let message = NewMail::account(
                        "email_change_verify",
                        mail,
                        &format!("Confirm email change at {site_name}"),
                        &body,
                    )
                    .secret(MailSecret::Verification {
                        user_id: user.id,
                        purpose: PURPOSE_EMAIL_CHANGE.to_string(),
                    });
                    // No dedupe key: each request invalidates the links sent
                    // before it, so each must send a fresh one.
                    if let Err(e) = email_service.queue_now(message).await {
                        tracing::error!(error = %e, "failed to queue email change verification");
                    }
                }
            }

            let success_msg = if email_changing && state.visible_site_problems().is_some() {
                "Profile updated, but the verification email could not be sent, so your email address is unchanged. \
                 Please let the site's owner know."
            } else if email_changing {
                "Profile updated. A verification email has been sent to your new address. \
                 Your email will be updated after you confirm the change."
            } else {
                "Profile updated successfully."
            };
            let mut page = ProfilePage {
                success: Some(success_msg),
                ..Default::default()
            };
            if withheld {
                let said = super::user_profile_form::WITHHELD;
                page.profile_errors = vec![crate::form::ValidationError::form(said)];
                page.success = email_changing.then_some(success_msg);
                page.posted = Some(&posted);
                page.typed_in = typed_in;
            }
            render_profile(&state, &session, &updated_user, page).await
        }
        Ok(None) => {
            render_profile(
                &state,
                &session,
                &user,
                ProfilePage {
                    profile_errors: vec![crate::form::ValidationError::form("User not found.")],
                    ..Default::default()
                },
            )
            .await
        }
        // Nothing was written, and what was typed is shown again.
        Err(e) => {
            let refused = super::admin_content::write_refusal(&e).unwrap_or_else(|| {
                tracing::error!(error = %e, "failed to update profile");
                vec![crate::form::ValidationError::form(
                    "An error occurred while saving your profile.",
                )]
            });
            render_profile(
                &state,
                &session,
                &user,
                ProfilePage {
                    profile_errors: refused,
                    values: Some(form_values),
                    posted: Some(&posted),
                    typed_in,
                    ..Default::default()
                },
            )
            .await
        }
    }
}

/// Why `typed` does not prove the current password of `user`, who is signed
/// in, or `None` when it does. A wrong one counts toward the account's
/// lockout. The caller counts the attempt in the `password` rate limit first.
pub(super) async fn refused_current_password(
    state: &AppState,
    user: &User,
    typed: &str,
    client_ip: &str,
) -> Option<String> {
    // Check lockout before attempting password verification
    if let Ok(true) = state.lockout().is_locked(&user.name, client_ip).await {
        return Some("Account temporarily locked due to too many failed attempts.".to_string());
    }
    if typed.is_empty() {
        return Some("Current password is required.".to_string());
    }
    if user.verify_password(typed) {
        return None;
    }
    // Record failed attempt for lockout tracking
    if let Err(e) = state
        .lockout()
        .record_failed_attempt(&user.name, client_ip)
        .await
    {
        tracing::warn!(error = %e, "failed to record failed password attempt");
    }
    Some("Current password is incorrect.".to_string())
}

/// Password change handler.
///
/// POST /user/password
async fn password_change(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = crate::content::submission::PostedForm(pairs);
    let user = match get_current_user(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    // Rate limit password changes per user
    if let Err(retry_after) = state
        .rate_limiter()
        .check("password", &user.id.to_string())
        .await
    {
        return crate::middleware::rate_limit_response(retry_after);
    }

    // CSRF, the form state, and `tap_form_validate`, through the pipeline.
    let user_ctx = super::helpers::user_context_for(&state, &user).await;
    let (form_state, plugin_errors) = match super::admin_form::check_as(
        &state,
        &session,
        &user_ctx,
        &posted,
        "user_password_change",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => (Some(form_state), Vec::new()),
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => (None, errors),
    };
    let current_password = posted.get("current_password").unwrap_or_default();
    let new_password = posted.get("new_password").unwrap_or_default();
    let confirm_password = posted.get("confirm_password").unwrap_or_default();

    let mut errors = Vec::new();

    errors.extend(refused_current_password(&state, &user, current_password, &client_ip.0).await);
    // Only a caller who proved the current password is told whether the new
    // one matches it; anyone else would have a guess oracle that no lockout
    // counts.
    let current_proved = errors.is_empty();

    if let Err(msg) = validate_password(&state, new_password).await {
        errors.push(msg);
    } else if current_proved && new_password == current_password {
        // `current_password` was just verified against the stored hash, so
        // equal to it is equal to the stored credential, with no second
        // Argon2 run: the same credential would stay valid while its age,
        // and any forced change it owes, started over.
        errors.push("The new password must be different from the current one.".to_string());
    }

    if new_password != confirm_password {
        errors.push("New passwords do not match.".to_string());
    }

    let form_state = match form_state {
        Some(form_state) if errors.is_empty() => form_state,
        _ => {
            let mut password_errors = plugin_errors;
            password_errors.extend(errors.into_iter().map(crate::form::ValidationError::form));
            return render_profile(
                &state,
                &session,
                &user,
                ProfilePage {
                    password_errors,
                    ..Default::default()
                },
            )
            .await;
        }
    };

    // Password change is a self-service action; the acting principal is the
    // owner, with their real permissions.
    match state
        .users()
        .update_password(user.id, new_password, &user_ctx, "self_service")
        .await
    {
        Ok(true) => {
            state
                .forms()
                .submitted(
                    &form_state,
                    &posted,
                    None,
                    &super::item_form::tap_state(&state, &user_ctx),
                )
                .await;

            // The change this session owed, if any, is made: the gate stops
            // asking (`middleware::required_action`).
            let _ = session
                .remove::<bool>(crate::middleware::SESSION_PASSWORD_CHANGE_REQUIRED)
                .await;

            // A changed password ends the account's sessions everywhere else:
            // whoever else held one held it under the old password. The
            // caller's own device is kept, so the change does not sign them
            // out of the page they made it from.
            let own_device = session
                .get::<uuid::Uuid>(crate::services::session_registry::SESSION_DEVICE_ID)
                .await
                .ok()
                .flatten();
            crate::services::session_registry::end_user_sessions(
                &state,
                user.id,
                own_device,
                None,
                "password_changed",
            )
            .await;

            // Rotate session ID so a stolen pre-change session is invalid
            if let Err(e) = session.cycle_id().await {
                tracing::warn!(error = %e, "failed to cycle session after password change");
            }

            info!(user_id = %user.id, "password changed via self-service");

            // The `password.set` / `password.changed` security event is
            // `UserService::update_password`'s, as it is for every other path
            // that sets a password.

            render_profile(
                &state,
                &session,
                &user,
                ProfilePage {
                    success: Some("Password changed successfully."),
                    ..Default::default()
                },
            )
            .await
        }
        _ => {
            render_profile(
                &state,
                &session,
                &user,
                ProfilePage {
                    password_errors: vec![crate::form::ValidationError::form(
                        "An error occurred while changing your password.",
                    )],
                    ..Default::default()
                },
            )
            .await
        }
    }
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user/login",
        param: super::account::Param::Any,
        methods: || get(login_form).post(login_form_submit.erased()),
    },
    super::account::AccountRoute {
        path: "/user/login/json",
        param: super::account::Param::Any,
        methods: || post(login),
    },
    super::account::AccountRoute {
        path: "/user/logout",
        param: super::account::Param::Any,
        methods: || get(logout_redirect).post(logout.erased()),
    },
    super::account::AccountRoute {
        path: "/user/register",
        param: super::account::Param::Any,
        methods: || get(register_form).post(register_form_submit.erased()),
    },
    super::account::AccountRoute {
        path: "/user/register/json",
        param: super::account::Param::Any,
        methods: || post(register_json),
    },
    super::account::AccountRoute {
        path: "/user/verify/{token}",
        param: super::account::Param::Any,
        methods: || get(verify_email),
    },
    super::account::AccountRoute {
        path: "/user/verify-email/{token}",
        param: super::account::Param::Any,
        methods: || get(verify_email_change),
    },
    super::account::AccountRoute {
        path: "/user/profile",
        param: super::account::Param::Any,
        methods: || get(profile_form).post(profile_update.erased()),
    },
    super::account::AccountRoute {
        path: "/user/password",
        param: super::account::Param::Any,
        methods: || post(password_change),
    },
    super::account::AccountRoute {
        path: "/user/data-export",
        param: super::account::Param::Any,
        methods: || {
            get(super::user_data_export::page).post(super::user_data_export::request.erased())
        },
    },
    super::account::AccountRoute {
        path: "/user/data-export.json",
        param: super::account::Param::Any,
        methods: || get(super::user_data_export::export_my_data),
    },
    super::account::AccountRoute {
        path: "/user/data-export/{id}/part/{n}",
        param: super::account::Param::Any,
        methods: || get(super::user_data_export::part),
    },
];

/// Create the auth router.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
        .merge(sign_in::router())
        .merge(super::user_profile::router())
        .merge(super::mail_preference::router())
}
