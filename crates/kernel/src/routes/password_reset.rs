//! Password reset by email.
//!
//! Two steps, each a page a browser completes and, for a client that sends
//! JSON, the same step answered in JSON:
//!
//! 1. `GET /user/password-reset` renders a form asking for an email address;
//!    `POST` mails a reset link if the address has an account, and answers
//!    every request the same way whether it does or not.
//! 2. The link, `GET /user/password-reset/{token}`, renders a set-password
//!    form; `POST` spends the token, sets the password, ends every session of
//!    the account and redirects to the login page.
//!
//! A `POST` whose `Content-Type` is `application/json`, and a `GET` of the link
//! that `Accept`s `application/json`, keep the JSON answers they always had.
//! Everything else is a browser and gets pages; their forms,
//! `user_password_reset_request` and `user_password_reset`, are built and
//! checked through the forms pipeline.

use crate::routes::routing::{Erase as _, get};
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::{Form, Json, Router};
use serde::Deserialize;
use tower_sessions::Session;
use tracing::info;

use crate::content::submission::PostedForm;
use crate::error::AppError;
use crate::form::ValidationError;
use crate::models::password_reset::PasswordResetToken;
use crate::routes::auth::SESSION_LOGIN_NOTICE;
use crate::routes::helpers::{JsonSuccess, render_server_error, validate_password};
use crate::state::AppState;
use crate::tap::UserContext;

/// The answer every reset request gets.
///
/// Known address, unknown address, over a limit or not: the same status and
/// the same words, so nothing about the answer says whether an account exists
/// or whether a limit was reached. Its last sentence is there for the visitor
/// who did reach one, and is why it is said to everyone.
const GENERIC_ANSWER: &str = "If an account with that email exists, a reset link has been sent. Only a few resets an hour are sent to one address.";

/// What a request gets when the site cannot send the mail (`crate::site_problems`).
/// Still the same for every address, so it reveals nothing about accounts.
const MAIL_UNAVAILABLE_ANSWER: &str = "This site cannot send email right now, so no reset link was sent. Please let the site's owner know.";

/// The answer to a reset request, and whether to go on and mail a link.
fn answer_for(state: &AppState) -> (String, bool) {
    if state.account_mail_unavailable() {
        (crate::i18n::text(MAIL_UNAVAILABLE_ANSWER, &[]), false)
    } else {
        (GENERIC_ANSWER.to_string(), true)
    }
}

/// What the `reset_mail` bucket counts a reset by: the site it was asked on
/// and the lower-cased address.
///
/// The site is part of it because an address may have an account on each site
/// of a network, and a request on one must not spend another's resets.
pub fn reset_mail_key(site: uuid::Uuid, email: &str) -> String {
    format!("{site}:{}", email.trim().to_lowercase())
}

/// What the login page says after a reset.
const RESET_DONE_NOTICE: &str = "Your password has been reset. Sign in with your new password.";

/// Password reset request (step 1: request reset), as JSON.
#[derive(Debug, Deserialize)]
pub struct RequestResetInput {
    pub email: String,
    /// Every other field, where a client sends the human check token.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The reset request form (step 1), `user_password_reset_request`.
fn build_request_form() -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new("user_password_reset_request")
        .action("/user/password-reset")
        .attribute("class", "login-form")
        .element(
            "email",
            FormElement::input("email")
                .title("Email")
                .required()
                .attribute("autofocus", "autofocus")
                .attribute("autocomplete", "email")
                .weight(0),
        )
        .element("op", FormElement::submit("Send reset link").weight(100))
}

/// The set-password form (step 2), `user_password_reset`, posting to the
/// link's own address. `min_length` is the site's minimum, as the fields'
/// `minlength`.
fn build_set_form(token: &str, min_length: &str) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let password = |title: &str, weight: i32| {
        FormElement::password()
            .title(title)
            .required()
            .attribute("minlength", min_length)
            .attribute("autocomplete", "new-password")
            .weight(weight)
    };
    Form::new("user_password_reset")
        .action(format!("/user/password-reset/{token}"))
        .attribute("class", "login-form")
        .element(
            "password",
            password("New password", 0).attribute("autofocus", "autofocus"),
        )
        .element("confirm_password", password("Confirm new password", 1))
        .element("op", FormElement::submit("Set password").weight(100))
}

/// New password input (step 2: set new password), as JSON.
#[derive(Debug, Deserialize)]
pub struct SetPasswordInput {
    pub password: String,
    /// Every other field, where a client sends the human check token.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Whether the request body is JSON.
fn sends_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"))
}

/// Whether the client asked for a JSON answer.
fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("application/json"))
}

/// Render a reset page. `no_referrer` is set on every page whose URL carries
/// a token, so no referrer can carry the token off-site.
async fn render_page(
    state: &AppState,
    session: &Session,
    template: &str,
    status: StatusCode,
    mut context: tera::Context,
    no_referrer: bool,
) -> Response {
    super::helpers::inject_site_context(state, session, &mut context, "/user/password-reset").await;
    match state.theme().tera().render(template, &context) {
        Ok(html) if no_referrer => (
            status,
            [(header::REFERRER_POLICY, "no-referrer")],
            Html(html),
        )
            .into_response(),
        Ok(html) => (status, Html(html)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, template, "failed to render a password reset page");
            render_server_error("Failed to render the password reset page.")
        }
    }
}

/// GET /user/password-reset: the form asking for an email address.
async fn request_form(State(state): State<AppState>, session: Session) -> Response {
    render_request_page(&state, &session, &[]).await
}

/// The reset request page with its form, showing `errors`.
async fn render_request_page(
    state: &AppState,
    session: &Session,
    errors: &[ValidationError],
) -> Response {
    let viewer = super::helpers::get_user_context(session, state).await;
    let form =
        match super::admin_form::render_as(state, session, &viewer, build_request_form(), errors)
            .await
        {
            Ok(html) => html,
            Err(refusal) => return refusal,
        };
    let mut context = tera::Context::new();
    context.insert("stage", "form");
    context.insert("reset_form", &form);
    super::helpers::add_site_mail_notice(state, &mut context);
    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    render_page(
        state,
        session,
        "user/password_reset_request.html",
        status,
        context,
        false,
    )
    .await
}

/// Request a password reset.
///
/// POST /user/password-reset
///
/// Answers [`GENERIC_ANSWER`] whatever the address, as JSON or as a page with
/// no form token on it, so the page is the same for every address.
async fn request_reset(
    State(state): State<AppState>,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    session: Session,
    request: Request,
) -> Response {
    if sends_json(request.headers()) {
        let Json(input) = match Json::<RequestResetInput>::from_request(request, &state).await {
            Ok(input) => input,
            Err(rejection) => return rejection.into_response(),
        };
        // It stands for `user_password_reset_request`: the human check token
        // comes in the body.
        if let Err(refused) = super::auth::json_human_check(
            &state,
            &session,
            "user_password_reset_request",
            &input.extra,
            &client_ip.0,
        )
        .await
        {
            return refused.into_response();
        }
        let (answer, send) = answer_for(&state);
        if send {
            queue_reset_mail(&state, client_ip.0, input.email).await;
        }
        return Json(JsonSuccess {
            success: true,
            message: answer,
        })
        .into_response();
    }

    let Form(pairs) = match Form::<Vec<(String, String)>>::from_request(request, &state).await {
        Ok(form) => form,
        Err(rejection) => return rejection.into_response(),
    };
    let posted = PostedForm(pairs);
    let viewer = super::helpers::get_user_context(&session, &state).await;
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_password_reset_request",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => return render_request_page(&state, &session, &errors).await,
    };
    let email = posted.get("email").unwrap_or_default().to_string();
    let (answer, send) = answer_for(&state);
    if send {
        queue_reset_mail(&state, client_ip.0, email).await;
    }
    state
        .forms()
        .submitted(
            &form_state,
            &posted,
            None,
            &super::item_form::tap_state(&state, &viewer),
        )
        .await;

    let mut context = tera::Context::new();
    context.insert("stage", "sent");
    context.insert("message", &answer);
    context.insert("link_sent", &send);
    render_page(
        &state,
        &session,
        "user/password_reset_request.html",
        StatusCode::OK,
        context,
        false,
    )
    .await
}

/// Check the two limits and, under both, mail a reset link in the background.
///
/// Two limits, both answered with the same generic answer and no mail rather
/// than a 429, so a limit cannot be used to learn anything either:
///
/// - per client address, on the `recovery` bucket (5 per 15 minutes), so one
///   source cannot send many mails;
/// - per site and destination address, on the `reset_mail` bucket (3 an hour,
///   [`reset_mail_key`]), so many sources cannot flood one inbox, and requests
///   on one site of a network leave another site's resets alone.
///
/// Looking the address up, creating a token and sending the mail all happen in
/// a spawned task. The request itself does the same work for every address
/// (the two limit checks) and answers, so the response time does not depend on
/// whether the address has an account.
async fn queue_reset_mail(state: &AppState, client_id: String, email: String) {
    let address_key = reset_mail_key(crate::tenant_scope::write_tenant(), &email);

    if state
        .rate_limiter()
        .check("recovery", &format!("password-reset:{client_id}"))
        .await
        .is_err()
    {
        info!(client = %state.runtime().client_ip_storage.kept_or_empty(&client_id), "password reset request over the per-client limit; no mail sent");
        return;
    }
    if state
        .rate_limiter()
        .check("reset_mail", &address_key)
        .await
        .is_err()
    {
        info!(client = %state.runtime().client_ip_storage.kept_or_empty(&client_id), "password reset request over the per-address limit; no mail sent");
        return;
    }

    // The mail renders in the request's site's theme, and is sent for its
    // site: a spawned task inherits neither the render nor the site scope.
    tokio::spawn(crate::tenant_scope::within(
        crate::tenant_scope::current(),
        crate::theme::in_render_scope(
            crate::theme::current_site_scope(),
            send_reset_mail(state.clone(), email, client_id),
        ),
    ));
}

/// Look `email` up and, if it belongs to an account, queue the reset mail with
/// the `password_reset` email template. Runs after the request has been
/// answered.
///
/// The token is minted by the mail worker immediately before the send (BG18),
/// so it is never stored in the clear and a message delayed by a mail outage
/// carries a fresh link. One message per account per ten minutes: the dedupe
/// key makes a double submitted or retried request send once.
async fn send_reset_mail(state: AppState, email: String, client_id: String) {
    match state.users().find_by_mail(&email).await {
        Ok(Some(user)) => {
            if let Err(e) = mail_reset_link(&state, &user).await {
                tracing::error!(error = %e, user_id = %user.id, "failed to queue the password reset email");
            }
        }
        Ok(None) => {
            // User not found - log but don't reveal to client
            info!(client = %state.runtime().client_ip_storage.kept_or_empty(&client_id), "password reset requested for non-existent email");
        }
        Err(e) => {
            tracing::error!(error = %e, "database error during password reset request");
        }
    }
}

/// Queue `user` the mail with the link that sets a new password. Returns
/// whether this queued one: `false` when one was queued in the last ten
/// minutes. Without a mail transport the link is only logged at debug level.
///
/// # Errors
///
/// When the mail cannot be rendered or queued, or the link not made.
pub(crate) async fn mail_reset_link(
    state: &AppState,
    user: &crate::models::User,
) -> anyhow::Result<bool> {
    let Some(email_service) = state.email() else {
        // SMTP not configured: log the token for development.
        let (_, plain_token) = PasswordResetToken::create(state.db(), user.id).await?;
        tracing::debug!(
            user_id = %user.id,
            token = %plain_token,
            "Password reset requested (SMTP not configured, token logged)"
        );
        tracing::debug!(
            reset_url = format!("/user/password-reset/{}", plain_token),
            "Reset URL for testing"
        );
        return Ok(true);
    };
    let site_name = crate::models::SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());
    let reset_url = format!(
        "{}/user/password-reset/{}",
        state.mail_base_url(),
        crate::services::email::SECRET_MARKER
    );
    let subject = format!("Password reset for {site_name}");
    let mut context = tera::Context::new();
    context.insert("site_name", &site_name);
    context.insert("action_url", &reset_url);
    context.insert("subject", &subject);
    let (html, text) =
        crate::services::email_templates::render(state.theme().tera(), "password_reset", &context)?;
    let window = chrono::Utc::now().timestamp() / 600;
    let message =
        crate::services::email::NewMail::account("password_reset", &user.mail, &subject, &text)
            .html(html)
            .secret(crate::services::email::MailSecret::PasswordReset { user_id: user.id })
            .dedupe(format!("password-reset:{}:{window}", user.id));
    let queued = email_service.queue_now(message).await?.is_some();
    if queued {
        info!(user_id = %user.id, "password reset email queued");
    } else {
        info!(
            user_id = %user.id,
            "password reset email already queued in this window; not queued again"
        );
    }
    Ok(queued)
}

/// Render the set-password page: the form (with its `errors`), or the page
/// saying the link is invalid or has expired.
async fn render_set_page(
    state: &AppState,
    session: &Session,
    token: &str,
    valid: bool,
    errors: &[ValidationError],
) -> Response {
    let mut context = tera::Context::new();
    let status = if valid {
        let viewer = super::helpers::get_user_context(session, state).await;
        let min_length = super::helpers::password_minlength(state).await;
        context.insert("password_min_length", &min_length);
        match super::admin_form::render_as(
            state,
            session,
            &viewer,
            build_set_form(token, &min_length),
            errors,
        )
        .await
        {
            Ok(html) => context.insert("reset_form", &html),
            Err(refusal) => return refusal,
        }
        context.insert("stage", "form");
        StatusCode::OK
    } else {
        context.insert("stage", "invalid");
        StatusCode::BAD_REQUEST
    };
    render_page(
        state,
        session,
        "user/password_reset_set.html",
        status,
        context,
        true,
    )
    .await
}

/// GET /user/password-reset/{token}: the set-password form, or a page saying
/// the link is invalid or has expired. Changes nothing.
async fn validate_token(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let valid = match PasswordResetToken::find_valid(state.db(), &token).await {
        Ok(found) => found.is_some(),
        Err(e) => return AppError::internal_ctx(e, "validate reset token").into_response(),
    };

    if wants_json(&headers) {
        return if valid {
            Json(JsonSuccess {
                success: true,
                message: "Token is valid. You may set a new password.".to_string(),
            })
            .into_response()
        } else {
            AppError::bad_request("Invalid or expired reset token").into_response()
        };
    }

    render_set_page(&state, &session, &token, valid, &[]).await
}

/// Set new password using reset token.
///
/// POST /user/password-reset/{token}
async fn set_password(
    State(state): State<AppState>,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    session: Session,
    Path(token): Path<String>,
    request: Request,
) -> Response {
    if sends_json(request.headers()) {
        let Json(input) = match Json::<SetPasswordInput>::from_request(request, &state).await {
            Ok(input) => input,
            Err(rejection) => return rejection.into_response(),
        };
        // It stands for `user_password_reset`, which an operator may mark:
        // the human check token comes in the body, checked before the link
        // is spent.
        if let Err(refused) = super::auth::json_human_check(
            &state,
            &session,
            "user_password_reset",
            &input.extra,
            &client_ip.0,
        )
        .await
        {
            return refused.into_response();
        }
        if let Err(msg) = validate_password(&state, &input.password).await {
            return AppError::bad_request(msg).into_response();
        }
        return match reset_password(&state, &token, &input.password).await {
            Ok(true) => Json(JsonSuccess {
                success: true,
                message: "Password has been reset. You may now log in.".to_string(),
            })
            .into_response(),
            Ok(false) => AppError::bad_request("Invalid or expired reset token").into_response(),
            Err(e) => e.into_response(),
        };
    }

    let Form(pairs) = match Form::<Vec<(String, String)>>::from_request(request, &state).await {
        Ok(form) => form,
        Err(rejection) => return rejection.into_response(),
    };
    let posted = PostedForm(pairs);
    let password = posted.get("password").unwrap_or_default();
    // Checked before the token is spent, so a typo keeps the link usable.
    let mut errors = Vec::new();
    if password != posted.get("confirm_password").unwrap_or_default() {
        errors.push(ValidationError::form("Passwords do not match."));
    } else if let Err(msg) = validate_password(&state, password).await {
        errors.push(ValidationError::form(msg));
    }
    let viewer = super::helpers::get_user_context(&session, &state).await;
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_password_reset",
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => return render_set_page(&state, &session, &token, true, &errors).await,
    };

    match reset_password(&state, &token, password).await {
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
            if let Err(e) = session
                .insert(SESSION_LOGIN_NOTICE, RESET_DONE_NOTICE)
                .await
            {
                tracing::warn!(error = %e, "failed to store the password reset notice");
            }
            Redirect::to("/user/login").into_response()
        }
        Ok(false) => render_set_page(&state, &session, &token, false, &[]).await,
        Err(e) => e.into_response(),
    }
}

/// Spend `token` and set the password of the account it belongs to.
///
/// Returns `false`, changing nothing, when the token does not exist, has
/// expired or was already spent. The token is spent first, in one statement,
/// so two concurrent requests with one token change the password at most
/// once.
async fn reset_password(state: &AppState, token: &str, password: &str) -> Result<bool, AppError> {
    let Some(user_id) = PasswordResetToken::consume(state.db(), token)
        .await
        .map_err(|e| AppError::internal_ctx(e, "consume reset token"))?
    else {
        return Ok(false);
    };

    // Update the password (anonymous context — user is not logged in)
    let anon = UserContext::anonymous();
    state
        .users()
        .update_password(user_id, password, &anon, "password_reset")
        .await
        .map_err(|e| AppError::internal_ctx(e, "update password"))?;

    // Whoever holds a session for this account now holds it under a password
    // that has just been replaced, possibly by the very person the reset is
    // locking out. End all of them; the user signs in afresh.
    crate::services::session_registry::end_user_sessions(
        state,
        user_id,
        None,
        None,
        "password_reset",
    )
    .await;

    // Invalidate any other tokens for this user
    if let Err(e) = PasswordResetToken::invalidate_user_tokens(state.db(), user_id).await {
        tracing::warn!(error = %e, user_id = %user_id, "failed to invalidate password reset tokens");
    }

    info!(user_id = %user_id, "password reset completed");
    Ok(true)
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user/password-reset",
        param: super::account::Param::Any,
        methods: || get(request_form).post(request_reset.erased()),
    },
    super::account::AccountRoute {
        path: "/user/password-reset/{token}",
        param: super::account::Param::Any,
        methods: || get(validate_token).post(set_password.erased()),
    },
];

/// Create the password reset router.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
}
