//! Self-service account deletion.
//!
//! An administrator could delete a user; the user could not delete themselves. For
//! a site operated from the EU with open registration that is GDPR article 17, and
//! the ordinary reading is the same: Drupal 6 had cancel-own-account in core, and an
//! account you cannot close is not really yours.
//!
//! # The flow, and why it has three steps
//!
//! 1. `GET /user/delete` — re-authenticate. A session cookie is not enough
//!    authority to destroy an account: a borrowed laptop is the whole threat.
//! 2. `GET /user/delete/confirm` — say exactly what will happen, in full, before
//!    anything happens.
//! 3. `POST /user/delete/confirm` — do it.
//!
//! Step 2 exists separately from step 1 because "prove it is you" and "here is what
//! you are about to lose" are different questions, and answering them on one screen
//! means whoever is rushing reads neither.
//!
//! # Re-authentication
//!
//! There was no re-authentication machinery anywhere in the kernel to reuse: no
//! admin flow has one, and the WebAuthn routes authenticate *from scratch* into a
//! session rather than stepping an existing one up. So this adds a step-up scoped
//! to deletion:
//!
//! - **Password accounts** post their password to `POST /user/delete/reauth`.
//! - **Passwordless accounts** run a fresh WebAuthn assertion through
//!   `POST /user/delete/passkey/{start,finish}`.
//!
//! Both write [`SESSION_DELETE_REAUTH_AT`], and the confirm screens accept it for
//! [`REAUTH_WINDOW_SECS`]. The passkey ceremony is stored under its **own** session
//! key, never the login one: a login ceremony in flight must not be completable as
//! a deletion step-up, and vice versa.
//!
//! The passkey path needs JavaScript, because a WebAuthn ceremony does. The password
//! path is a plain form and does not.
//!
//! # What deletion means
//!
//! Stated here because it is policy and not implementation detail, and stated on the
//! confirmation screen in the same terms:
//!
//! - The account row is **deleted**.
//! - Authored items, their revisions and all their comments are deleted.
//!   Revisions on surviving items lose their author. On surviving threads,
//!   comments with replies become anonymous placeholders and leaf comments go.
//! - Owned files and their references are removed. A durable queue retries
//!   deletion of the stored bytes after commit.
//! - Sessions are **revoked everywhere**, through the Redis session registry.
//! - WebAuthn credentials and API tokens are **deleted** (both cascade).
//! - A security-audit event is emitted with the hashed account id, per the audit
//!   module's hashing rule.
//! - A confirmation email goes to the address on file, before the row goes, because
//!   afterwards there is no address to send to.
//! - `tap_user_delete` fires before the row is removed, so a plugin can clean up its
//!   own user-keyed rows while the user still exists.
//!
//! # The last administrator cannot leave
//!
//! A site with no active administrator cannot be administered back into having one.
//! The refusal is explicit, and audited.

use crate::routes::routing::{Erase as _, get, post};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json, Router};
use serde::Deserialize;
use tower_sessions::Session;
use tracing::{info, warn};

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::content::submission::PostedForm;
use crate::form::ValidationError;
use crate::services::webauthn::{PendingAuthentication, ceremony_expiry, ceremony_is_live};
use crate::state::AppState;

use super::helpers::{
    render_login_required, render_server_error, require_csrf_header, require_login,
};

/// Session key holding when the deletion step-up completed.
pub const SESSION_DELETE_REAUTH_AT: &str = "delete_reauth_at";

/// Session key holding the deletion-scoped WebAuthn ceremony.
///
/// Deliberately not `SESSION_WEBAUTHN_AUTH`: a login ceremony must not be
/// completable as a deletion step-up, nor the reverse.
pub const SESSION_DELETE_CEREMONY: &str = "delete_webauthn_auth";

/// How long a step-up stays good. Long enough to read the confirmation screen,
/// short enough that a walk-away does not leave the account deletable.
pub const REAUTH_WINDOW_SECS: i64 = 300;

/// Whether a deletion must be refused to keep the site administrable.
///
/// A site with no active administrator cannot be administered back into having one,
/// so the last one cannot leave. Pulled out as a pure function because the condition
/// is the whole guard, and it is not otherwise testable without controlling a
/// database's entire administrator population.
pub fn blocks_last_admin(is_admin: bool, active_admins: i64) -> bool {
    is_admin && active_admins <= 1
}

/// Whether a step-up recorded at `at` is still good at `now`.
///
/// A timestamp in the future is refused rather than trusted: a clock that moved
/// backwards should not hand out an indefinite window.
pub fn reauth_is_fresh(at: i64, now: i64) -> bool {
    at <= now && now - at <= REAUTH_WINDOW_SECS
}

/// The password step-up form, `user_delete_confirm`.
fn build_reauth_form() -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new("user_delete_confirm")
        .action("/user/delete/reauth")
        .element(
            "password",
            FormElement::password()
                .title("Your password")
                .required()
                .attribute("autocomplete", "current-password")
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Continue")
                .suffix(format!(
                    r#"<a href="{}/user/profile" class="form-actions__cancel">{}</a>"#,
                    crate::i18n::request_language_prefix(),
                    crate::i18n::html("Cancel", &[])
                ))
                .weight(100),
        )
}

/// The final confirmation form, `user_delete_final`.
fn build_final_form() -> crate::form::Form {
    use crate::form::{Form, FormElement};
    Form::new("user_delete_final")
        .action("/user/delete/confirm")
        .element(
            "release_anonymous",
            FormElement::checkbox()
                .title("Keep my posts and comments on the site, without my name")
                .description(
                    "Leave this unticked to delete them with your account. Content whose type \
                     does not allow release is deleted either way.",
                )
                .default_value(false)
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Delete my account permanently")
                .attribute(
                    "data-confirm",
                    "Delete your account? This cannot be undone.",
                )
                .attribute(
                    "style",
                    "background: #c00; color: #fff; border: none; border-radius: 4px;",
                )
                .suffix(format!(
                    r#"<a href="{}/user/profile" class="form-actions__cancel">{}</a>"#,
                    crate::i18n::request_language_prefix(),
                    crate::i18n::html("Cancel", &[])
                ))
                .weight(100),
        )
}

#[derive(Debug, Deserialize)]
struct PasskeyFinishRequest {
    credential: Box<webauthn_rs::prelude::PublicKeyCredential>,
}

/// Read the step-up marker from the session, if it is fresh.
async fn step_up_is_fresh(session: &Session) -> bool {
    let at: Option<i64> = session.get(SESSION_DELETE_REAUTH_AT).await.ok().flatten();
    at.is_some_and(|at| reauth_is_fresh(at, chrono::Utc::now().timestamp()))
}

async fn mark_step_up(session: &Session) {
    let _ = session
        .insert(SESSION_DELETE_REAUTH_AT, chrono::Utc::now().timestamp())
        .await;
}

/// `GET /user/delete` — the re-authentication screen.
async fn delete_start(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };

    // A step-up already in hand skips straight to the consequences.
    if step_up_is_fresh(&session).await {
        return Redirect::to("/user/delete/confirm").into_response();
    }

    render_step_up(&state, &session, &user, &[]).await
}

/// Render the step-up screen, offering whichever methods the account actually has.
///
/// Both, when it has both. An account with a password and a passkey should not be
/// made to type a password it may not remember when the authenticator is right
/// there, and the reverse when the authenticator is at home.
async fn render_step_up(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    errors: &[ValidationError],
) -> Response {
    let has_passkey = crate::models::WebauthnCredential::list_for_user(state.db(), user.id)
        .await
        .map(|credentials| !credentials.is_empty())
        .unwrap_or(false);

    let mut context = tera::Context::new();
    let has_password = !user.pass.is_empty();
    if has_password {
        let viewer = super::helpers::user_context_for(state, user).await;
        match super::admin_form::render_as(state, session, &viewer, build_reauth_form(), errors)
            .await
        {
            Ok(html) => context.insert("reauth_form", &html),
            Err(refusal) => return refusal,
        }
    } else if let Some(error) = errors.first() {
        // No password form to show it on: the passkey page says it.
        context.insert("error", &error.message);
    }
    context.insert("has_password", &has_password);
    context.insert("has_passkey", &has_passkey);
    render_user_template(state, session, "user/delete.html", context).await
}

/// `POST /user/delete/reauth` — verify a password.
async fn delete_reauth(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_delete_confirm",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => return render_step_up(&state, &session, &user, &errors).await,
    };

    // Same bucket as a password change: this is a password guess against a known
    // account, and the limiter should not care which form it arrived through.
    let ip = client_ip.0;
    if let Err(retry_after) = state.rate_limiter().check("password", &ip).await {
        return too_many(retry_after);
    }

    if user.pass.is_empty() {
        // A passwordless account has no password to check, and saying "wrong
        // password" would be a lie.
        return reauth_failed(
            &state,
            &session,
            &user,
            "This account has no password. Use your passkey.",
        )
        .await;
    }

    if !user.verify_password(posted.get("password").unwrap_or_default()) {
        warn!(user_id = %user.id, "account deletion step-up failed");
        state
            .security_audit()
            .emit(
                SecurityEvent::failure(SecurityEventKind::LoginFailed)
                    .user(user.id)
                    .ip(ip)
                    .detail("method", "password")
                    .detail("purpose", "account_deletion_step_up"),
            )
            .await;
        return reauth_failed(&state, &session, &user, "That password is not right.").await;
    }

    mark_step_up(&session).await;
    state
        .forms()
        .submitted(
            &form_state,
            &posted,
            None,
            &super::item_form::tap_state(&state, &viewer),
        )
        .await;
    Redirect::to("/user/delete/confirm").into_response()
}

/// Re-render the step-up screen with a message.
async fn reauth_failed(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    message: &str,
) -> Response {
    render_step_up(state, session, user, &[ValidationError::form(message)]).await
}

/// `POST /user/delete/passkey/start` — begin a deletion-scoped assertion.
async fn passkey_start(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
) -> Response {
    let user = match super::helpers::require_login_json(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    if require_csrf_header(&session, &headers).await.is_err() {
        return crate::error::AppError::with_status(
            StatusCode::FORBIDDEN,
            "Invalid or missing CSRF token.",
        )
        .into_response();
    }
    let Some(webauthn) = state.webauthn() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not available on this site.",
        )
        .into_response();
    };

    let credentials =
        match crate::models::WebauthnCredential::list_for_user(state.db(), user.id).await {
            Ok(credentials) => credentials,
            Err(e) => {
                tracing::error!(error = %e, "failed to load credentials for a deletion step-up");
                return crate::error::AppError::with_status(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not start passkey verification.",
                )
                .into_response();
            }
        };
    let passkeys: Vec<_> = credentials
        .iter()
        .filter_map(|c| c.passkey().ok())
        .collect();
    if passkeys.is_empty() {
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "This account has no passkey.",
        )
        .into_response();
    }

    let (challenge, auth_state) = match webauthn.start_passkey_authentication(&passkeys) {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "failed to start a deletion step-up");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not start passkey verification.",
            )
            .into_response();
        }
    };

    let pending = PendingAuthentication {
        state: auth_state,
        expires_at: ceremony_expiry(chrono::Utc::now().timestamp()),
        user_id: user.id,
    };
    if session
        .insert(SESSION_DELETE_CEREMONY, pending)
        .await
        .is_err()
    {
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not start passkey verification.",
        )
        .into_response();
    }

    Json(challenge).into_response()
}

/// `POST /user/delete/passkey/finish` — verify the assertion.
async fn passkey_finish(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<PasskeyFinishRequest>,
) -> Response {
    let user = match super::helpers::require_login_json(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    if require_csrf_header(&session, &headers).await.is_err() {
        return crate::error::AppError::with_status(
            StatusCode::FORBIDDEN,
            "Invalid or missing CSRF token.",
        )
        .into_response();
    }

    // Single use: taken before verifying, so a replay has nothing to verify.
    let pending: Option<PendingAuthentication> =
        session.remove(SESSION_DELETE_CEREMONY).await.ok().flatten();
    let Some(pending) = pending else {
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "No verification in progress.",
        )
        .into_response();
    };

    // The ceremony belongs to the session's account, always. Without this a
    // ceremony started as one account could be finished as another.
    if pending.user_id != user.id {
        warn!(
            user_id = %user.id,
            ceremony_user = %pending.user_id,
            "deletion step-up ceremony belongs to a different account"
        );
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "No verification in progress.",
        )
        .into_response();
    }

    if !ceremony_is_live(pending.expires_at, chrono::Utc::now().timestamp()) {
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "Verification expired. Try again.",
        )
        .into_response();
    }

    let Some(webauthn) = state.webauthn() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not available on this site.",
        )
        .into_response();
    };

    match webauthn.finish_passkey_authentication(&body.credential, &pending.state) {
        Ok(_) => {
            mark_step_up(&session).await;
            Json(serde_json::json!({ "verified": true })).into_response()
        }
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "deletion step-up assertion failed");
            state
                .security_audit()
                .emit(
                    SecurityEvent::failure(SecurityEventKind::LoginFailed)
                        .user(user.id)
                        .detail("method", "passkey")
                        .detail("purpose", "account_deletion_step_up"),
                )
                .await;
            crate::error::AppError::with_status(
                StatusCode::UNAUTHORIZED,
                "That passkey was not accepted.",
            )
            .into_response()
        }
    }
}

/// `GET /user/delete/confirm` — exactly what will happen.
async fn delete_confirm_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if !step_up_is_fresh(&session).await {
        return Redirect::to("/user/delete").into_response();
    }
    render_confirm(&state, &session, &user, StatusCode::OK, &[]).await
}

/// Render the confirmation screen for `user`, its form showing `errors`.
async fn render_confirm(
    state: &AppState,
    session: &Session,
    user: &crate::models::User,
    status: StatusCode,
    errors: &[ValidationError],
) -> Response {
    let counts = match crate::services::user_erasure::preview(state.db(), user.id).await {
        Ok(counts) => counts,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to count the content affected by deletion");
            return render_server_error("Could not count the content affected by deletion.");
        }
    };
    let is_admin = state.permissions().is_administrator(user).await;
    let last_admin = state
        .users()
        .active_admin_count()
        .await
        .map(|count| blocks_last_admin(is_admin, count))
        .unwrap_or(false);

    let mut context = tera::Context::new();
    if !last_admin {
        let viewer = super::helpers::user_context_for(state, user).await;
        match super::admin_form::render_as(state, session, &viewer, build_final_form(), errors)
            .await
        {
            Ok(html) => context.insert("confirm_form", &html),
            Err(refusal) => return refusal,
        }
    }
    context.insert("username", &user.name);
    context.insert("email", &user.mail);
    // An account deleted since `require_login` loaded it is answered as
    // `require_login` answers a session whose account is gone.
    let release = match state.users().release_preview(user.id).await {
        Ok(Some(release)) => release,
        Ok(None) => return render_login_required(),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to count the content that could be released");
            return render_server_error("Could not count the content that could be released.");
        }
    };
    context.insert("release", &release);
    context.insert("impact", &counts);
    context.insert("last_admin", &last_admin);
    let mut page = render_user_template(state, session, "user/delete-confirm.html", context).await;
    if page.status().is_success() {
        *page.status_mut() = status;
    }
    page
}

/// `POST /user/delete/confirm` — delete the account.
async fn delete_confirm_submit(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(redirect) => return redirect,
    };
    if !step_up_is_fresh(&session).await {
        return Redirect::to("/user/delete").into_response();
    }
    let viewer = super::helpers::user_context_for(&state, &user).await;
    let checked = super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        "user_delete_final",
        Vec::new(),
    )
    .await;
    let form_state = match checked {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => {
            return render_confirm(
                &state,
                &session,
                &user,
                StatusCode::UNPROCESSABLE_ENTITY,
                &errors,
            )
            .await;
        }
    };
    // A service account cannot be signed in as, but the guard is cheap and the
    // consequence of being wrong is a site with no `deleted user`.
    if user.is_service() {
        return render_server_error("That account cannot be deleted.");
    }

    let ip = client_ip.0;

    // The last administrator cannot leave: a site with no active administrator
    // cannot be administered back into having one.
    let is_admin = state.permissions().is_administrator(&user).await;
    if is_admin {
        match state.users().active_admin_count().await {
            Ok(count) if blocks_last_admin(is_admin, count) => {
                state
                    .security_audit()
                    .emit(
                        SecurityEvent::failure(SecurityEventKind::AccountDeletionBlocked)
                            .user(user.id)
                            .ip(ip)
                            .detail("reason", "last_active_administrator"),
                    )
                    .await;
                return last_admin_refused_response();
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!(error = %e, "failed to count administrators");
                return render_server_error("Could not verify the administrator count.");
            }
        }
    }

    // `account.deleted` is emitted by `UserService::delete` itself — the
    // shared layer self-service and administrator deletion both go through —
    // so it is not repeated here.
    let acting = crate::tap::UserContext::authenticated(user.id, Vec::new());
    // Every session, everywhere, including this one, ends inside `delete`.
    let release = posted.get("release_anonymous").is_some();
    let deleted = if release {
        state
            .users()
            .delete_releasing(user.id, &acting, state.session_registry())
            .await
    } else {
        state
            .users()
            .delete(user.id, &acting, state.session_registry())
            .await
    };
    match deleted {
        Ok(true) => {
            // After the guarded deletion committed, so a refused one sends
            // nothing. The address is on the loaded account, which outlives the
            // row. A failure here does not undo the deletion.
            send_farewell(&state, &user).await;
        }
        // Gone already (deleted from another session meanwhile): not a
        // failure, answered as `require_login` answers an account that is gone.
        Ok(false) => return render_login_required(),
        Err(e) => {
            if e.downcast_ref::<crate::models::role::LastAdministrator>()
                .is_some()
            {
                return last_admin_refused_response();
            }
            if let Some(refusal) = super::helpers::last_administrator_refusal(&e) {
                return refusal;
            }
            tracing::error!(error = %e, user_id = %user.id, "self-service account deletion failed");
            return render_server_error("Could not delete the account.");
        }
    }

    info!(user_id = %user.id, "account deleted by its holder");
    state
        .forms()
        .submitted(
            &form_state,
            &posted,
            None,
            &super::item_form::tap_state(&state, &viewer),
        )
        .await;

    // And this session, which the registry may not have indexed.
    let _ = session.flush().await;

    Redirect::to("/?account_deleted=1").into_response()
}

/// Tell the address on file that the account is gone, when there is one.
async fn send_farewell(state: &AppState, user: &crate::models::User) {
    let Some(email) = state.email() else {
        return;
    };
    let Some(address) = user.mail_address() else {
        return;
    };
    let site_name = crate::models::SiteConfig::site_name_here(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string());

    let mut context = tera::Context::new();
    context.insert("site_name", &site_name);
    context.insert("username", &user.name);

    let tera = state.theme().tera();
    let text = tera
        .render("email/account_deleted.txt", &context)
        .unwrap_or_else(|_| format!("Your account on {site_name} has been deleted, as you asked."));
    let html = tera.render("email/account_deleted.html", &context).ok();

    let message = crate::services::email::NewMail::account(
        "account_deleted",
        address,
        &format!("Your {site_name} account has been deleted"),
        &text,
    )
    .html(html)
    .dedupe(format!("account-deleted:{}", user.id));
    if let Err(e) = email.queue_now(message).await {
        // Logged and swallowed on purpose: see the call site.
        warn!(error = %e, "failed to queue an account deletion confirmation");
    }
}

/// Render a template with the site context, as the other user pages do.
async fn render_user_template(
    state: &AppState,
    session: &Session,
    template: &str,
    mut context: tera::Context,
) -> Response {
    super::helpers::inject_site_context(state, session, &mut context, "/user/delete").await;
    match state.theme().tera().render(template, &context) {
        Ok(html) => axum::response::Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, template = %template, "failed to render");
            render_server_error("Could not render the page.")
        }
    }
}

fn too_many(retry_after: u64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(axum::http::header::RETRY_AFTER, retry_after.to_string())],
        axum::response::Html(
            "<h1>Too many attempts</h1><p>Wait a moment and try again.</p>".to_string(),
        ),
    )
        .into_response()
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user/delete",
        param: super::account::Param::Any,
        methods: || get(delete_start),
    },
    super::account::AccountRoute {
        path: "/user/delete/reauth",
        param: super::account::Param::Any,
        methods: || post(delete_reauth),
    },
    super::account::AccountRoute {
        path: "/user/delete/passkey/start",
        param: super::account::Param::Any,
        methods: || post(passkey_start),
    },
    super::account::AccountRoute {
        path: "/user/delete/passkey/finish",
        param: super::account::Param::Any,
        methods: || post(passkey_finish),
    },
    super::account::AccountRoute {
        path: "/user/delete/confirm",
        param: super::account::Param::Any,
        methods: || get(delete_confirm_form).post(delete_confirm_submit.erased()),
    },
];

/// Account-deletion routes.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
}

/// The refusal for the last active administrator's own deletion.
fn last_admin_refused_response() -> Response {
    (
        StatusCode::CONFLICT,
        axum::response::Html(
            "<h1>Account not deleted</h1><p>You are the only active \
             administrator. Make somebody else an administrator first, or \
             the site would be left with nobody who can administer it.</p>\
             <p><a href=\"/user/profile\">Back to my account</a></p>"
                .to_string(),
        ),
    )
        .into_response()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_step_up_is_fresh_inside_the_window_and_not_outside_it() {
        let now = 1_000_000;
        assert!(reauth_is_fresh(now, now), "just completed");
        assert!(
            reauth_is_fresh(now - REAUTH_WINDOW_SECS, now),
            "at the edge"
        );
        assert!(
            !reauth_is_fresh(now - REAUTH_WINDOW_SECS - 1, now),
            "one second past the window"
        );
    }

    #[test]
    fn a_step_up_from_the_future_is_refused() {
        let now = 1_000_000;
        assert!(
            !reauth_is_fresh(now + 1, now),
            "a clock that moved backwards must not hand out an open-ended window"
        );
    }

    #[test]
    fn only_the_last_active_administrator_is_blocked() {
        assert!(
            blocks_last_admin(true, 1),
            "the only administrator cannot leave"
        );
        assert!(
            blocks_last_admin(true, 0),
            "a site that somehow has no active administrator must not lose another"
        );
        assert!(
            !blocks_last_admin(true, 2),
            "an administrator with a colleague may leave"
        );
        assert!(
            !blocks_last_admin(false, 1),
            "a non-administrator is never the last administrator, whatever the count"
        );
        assert!(!blocks_last_admin(false, 0));
    }

    #[test]
    fn the_ceremony_key_is_not_the_login_ceremony_key() {
        assert_ne!(
            SESSION_DELETE_CEREMONY,
            crate::services::webauthn::SESSION_WEBAUTHN_AUTH,
            "a login ceremony must not be completable as a deletion step-up"
        );
    }
}
