//! TOTP enrolment pages (B350): `GET/POST /user/two-factor`.
//!
//! Unlike the WebAuthn ceremony (`routes::webauthn`), nothing here runs
//! cryptography in the browser — entering a 6-digit code needs no JavaScript
//! API — so these are plain POST forms through the one kernel forms pipeline
//! (`routes::admin_form::render_as`/`check_as`, the shape `build_password_form`
//! and `password_change` use), not a JSON ceremony. CSRF, the saved form
//! state and `tap_form_validate` all come from that pipeline.
//!
//! Enrolment here does not change how signing in works (no verify step, no
//! role requirement): that is a later story. Nothing here ever logs, audits,
//! exports or otherwise surfaces a secret, a TOTP code, or a recovery code —
//! only whether a check passed, and counts.

use axum::Router;
use axum::extract::State;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use tower_sessions::Session;

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::models::{SiteConfig, User, UserRecoveryCode, UserTotp};
use crate::services::totp;
use crate::state::AppState;

use super::helpers::{render_server_error, require_login};

/// The one-button form that starts (or restarts) enrolment.
fn setup_form() -> Form {
    Form::new("two_factor_setup")
        .action("/user/two-factor/setup")
        .element("op", FormElement::submit("Start setup").weight(100))
}

/// The confirmation form shown once setup has produced a secret.
fn confirm_form() -> Form {
    Form::new("two_factor_confirm")
        .action("/user/two-factor/confirm")
        .element(
            "code",
            FormElement::textfield()
                .title("Code from your authenticator app")
                .required()
                .attribute("autocomplete", "one-time-code")
                .attribute("inputmode", "numeric")
                .attribute("maxlength", "6")
                .weight(0),
        )
        .element("op", FormElement::submit("Confirm").weight(100))
}

/// The removal form: a confirmed factor can only be removed by proving the
/// requester still holds it.
fn remove_form() -> Form {
    Form::new("two_factor_remove")
        .action("/user/two-factor/remove")
        .element(
            "code",
            FormElement::textfield()
                .title("Current code from your authenticator app")
                .required()
                .attribute("autocomplete", "one-time-code")
                .attribute("inputmode", "numeric")
                .attribute("maxlength", "6")
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Remove two-factor authentication").weight(100),
        )
}

/// What a POST handler carries back into [`render_page`] after a refused
/// submission, so the right form shows its own errors rather than a generic
/// page reload.
#[derive(Default)]
struct PageExtra {
    confirm_errors: Vec<ValidationError>,
    remove_errors: Vec<ValidationError>,
    /// Recovery codes just issued by a confirm that just succeeded — shown
    /// this one response only, never persisted in the clear and never shown
    /// again.
    just_enrolled: Option<Vec<String>>,
}

/// Render `/user/two-factor` for `user`.
async fn render_page(
    state: &AppState,
    session: &Session,
    user: &User,
    extra: PageExtra,
) -> Response {
    let mut context = tera::Context::new();

    let Some(secret_box) = state.secret_box() else {
        context.insert("available", &false);
        super::helpers::inject_site_context(state, session, &mut context, "/user/two-factor").await;
        return match state
            .theme()
            .tera()
            .render("user/two_factor.html", &context)
        {
            Ok(html) => Html(html).into_response(),
            Err(e) => {
                tracing::error!(error = %e, "failed to render the two-factor page");
                render_server_error("Could not render the two-factor authentication page.")
            }
        };
    };
    context.insert("available", &true);

    // Every key the template may branch on, inserted up front (Tera treats a
    // JSON `null` as falsy in `{% if %}`, but not a key that was never set at
    // all), then overwritten by whichever branch below applies.
    context.insert("recovery_codes", &Option::<Vec<String>>::None);
    context.insert("recovery_codes_left", &Option::<i64>::None);
    context.insert("remove_form", &Option::<String>::None);
    context.insert("confirm_form", &Option::<String>::None);
    context.insert("setup_form", &Option::<String>::None);
    context.insert("manual_secret", &Option::<String>::None);
    context.insert("qr_svg", &Option::<String>::None);

    if let Some(codes) = &extra.just_enrolled {
        context.insert(
            "recovery_codes",
            &codes
                .iter()
                .map(|c| totp::format_recovery_code(c))
                .collect::<Vec<_>>(),
        );
    }

    let row = UserTotp::find(state.db(), user.id).await.unwrap_or(None);
    let confirmed = row.as_ref().is_some_and(|r| r.confirmed_at.is_some());
    context.insert("confirmed", &confirmed);

    if confirmed {
        let left = UserRecoveryCode::count_unused(state.db(), user.id)
            .await
            .unwrap_or(0);
        context.insert("recovery_codes_left", &left);
        match render_form(state, session, user, remove_form(), &extra.remove_errors).await {
            Ok(html) => context.insert("remove_form", &html),
            Err(refusal) => return refusal,
        }
    } else if let Some(row) = &row {
        // Setup started but not yet confirmed: show the QR and manual
        // secret again (unsealing the secret just stored) and the confirm
        // form.
        if let Ok(secret_bytes) = totp::unseal_secret(secret_box, user.id, &row.secret) {
            let site_name = site_name(state).await;
            if let Ok(t) = totp::build_totp(Some(secret_bytes), &site_name, &user.name) {
                context.insert("manual_secret", &totp::manual_secret(&t));
                context.insert("qr_svg", &totp::qr_svg(&t).unwrap_or_default());
            }
        }
        match render_form(state, session, user, confirm_form(), &extra.confirm_errors).await {
            Ok(html) => context.insert("confirm_form", &html),
            Err(refusal) => return refusal,
        }
    } else {
        match render_form(state, session, user, setup_form(), &[]).await {
            Ok(html) => context.insert("setup_form", &html),
            Err(refusal) => return refusal,
        }
    }

    super::helpers::inject_site_context(state, session, &mut context, "/user/two-factor").await;
    match state
        .theme()
        .tera()
        .render("user/two_factor.html", &context)
    {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the two-factor page");
            render_server_error("Could not render the two-factor authentication page.")
        }
    }
}

/// Build `form` for `user` and render it with `errors`, the way every other
/// non-item form on the profile page does.
async fn render_form(
    state: &AppState,
    session: &Session,
    user: &User,
    form: Form,
    errors: &[ValidationError],
) -> Result<String, Response> {
    let user_ctx = super::helpers::user_context_for(state, user).await;
    super::admin_form::render_as(state, session, &user_ctx, form, errors).await
}

/// The site name shown as the QR code's issuer.
async fn site_name(state: &AppState) -> String {
    SiteConfig::site_name(state.db())
        .await
        .unwrap_or_else(|_| "Trovato".to_string())
}

/// `GET /user/two-factor` — status, and whichever form the current state
/// calls for.
async fn two_factor_page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    render_page(&state, &session, &user, PageExtra::default()).await
}

/// `POST /user/two-factor/setup` — generate a fresh secret and start (or
/// restart) enrolment.
async fn start_setup(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Form(pairs): axum::extract::Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let Some(secret_box) = state.secret_box() else {
        return crate::error::AppError::with_status(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "Two-factor authentication is not available on this site.",
        )
        .into_response();
    };

    let user_ctx = super::helpers::user_context_for(&state, &user).await;
    let (form_state, _plugin_errors) = match super::admin_form::check_as(
        &state,
        &session,
        &user_ctx,
        &posted,
        "two_factor_setup",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => (Some(form_state), Vec::new()),
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => (None, errors),
    };
    let Some(form_state) = form_state else {
        return render_page(&state, &session, &user, PageExtra::default()).await;
    };

    let site_name = site_name(&state).await;
    let fresh = match totp::build_totp(None, &site_name, &user.name) {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(error = %e, "failed to build a fresh TOTP factor");
            return render_server_error("Could not start two-factor setup.");
        }
    };
    let sealed = totp::seal_secret(secret_box, user.id, &fresh);
    if let Err(e) = UserTotp::start_setup(state.db(), user.id, &sealed).await {
        tracing::error!(error = %e, user_id = %user.id, "failed to start TOTP setup");
        return render_server_error("Could not start two-factor setup.");
    }

    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    render_page(&state, &session, &user, PageExtra::default()).await
}

/// `POST /user/two-factor/confirm` — verify the first code and, on success,
/// issue recovery codes and turn the factor on.
async fn confirm_setup(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Form(pairs): axum::extract::Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let Some(secret_box) = state.secret_box() else {
        return crate::error::AppError::with_status(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "Two-factor authentication is not available on this site.",
        )
        .into_response();
    };

    // Same bucket `password_change` checks: confirming a factor is exactly as
    // guessable-by-brute-force as a password, and must be slowed the same way.
    if let Err(retry_after) = state
        .rate_limiter()
        .check("password", &user.id.to_string())
        .await
    {
        return crate::middleware::rate_limit_response(retry_after);
    }

    let user_ctx = super::helpers::user_context_for(&state, &user).await;
    let (form_state, plugin_errors) = match super::admin_form::check_as(
        &state,
        &session,
        &user_ctx,
        &posted,
        "two_factor_confirm",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => (Some(form_state), Vec::new()),
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => (None, errors),
    };

    let code = posted.get("code").unwrap_or_default().trim();

    let mut errors: Vec<String> = Vec::new();
    let mut accepted_step: Option<i64> = None;

    let Some(row) = UserTotp::find(state.db(), user.id).await.unwrap_or(None) else {
        errors.push("Start setup before confirming a code.".to_string());
        let mut confirm_errors = plugin_errors;
        confirm_errors.extend(errors.into_iter().map(ValidationError::form));
        return render_page(
            &state,
            &session,
            &user,
            PageExtra {
                confirm_errors,
                ..Default::default()
            },
        )
        .await;
    };

    if row.confirmed_at.is_some() {
        errors.push("Two-factor authentication is already enabled.".to_string());
    } else if code.is_empty() {
        errors.push("Enter the 6-digit code from your authenticator app.".to_string());
    } else {
        match totp::unseal_secret(secret_box, user.id, &row.secret) {
            Ok(secret_bytes) => {
                let site_name = site_name(&state).await;
                match totp::build_totp(Some(secret_bytes), &site_name, &user.name) {
                    Ok(t) => match totp::checked_step(&t, code, row.last_used_step) {
                        Some(step) => accepted_step = Some(step),
                        None => errors.push("That code is not correct.".to_string()),
                    },
                    Err(e) => {
                        tracing::error!(error = %e, "failed to rebuild the TOTP factor to check it");
                        errors.push("Could not check that code.".to_string());
                    }
                }
            }
            Err(e) => {
                tracing::error!(error = %e, user_id = %user.id, "failed to unseal the stored TOTP secret");
                errors.push("Could not check that code.".to_string());
            }
        }
    }

    let (form_state, step) = match (form_state, accepted_step) {
        (Some(form_state), Some(step)) if errors.is_empty() => (form_state, step),
        _ => {
            let mut confirm_errors = plugin_errors;
            confirm_errors.extend(errors.into_iter().map(ValidationError::form));
            return render_page(
                &state,
                &session,
                &user,
                PageExtra {
                    confirm_errors,
                    ..Default::default()
                },
            )
            .await;
        }
    };

    let recovery_codes = totp::generate_recovery_codes(secret_box, user.id);
    let plain_codes: Vec<String> = recovery_codes.iter().map(|(c, _)| c.clone()).collect();
    let hashes: Vec<Vec<u8>> = recovery_codes.into_iter().map(|(_, h)| h).collect();

    // The confirmation, the recovery codes, the advanced replay step, and
    // `totp.enrolled` all commit together, or none of it does.
    let commit = async {
        let mut tx = state.db().begin().await?;
        if !UserTotp::confirm(&mut *tx, user.id).await? {
            anyhow::bail!("the row to confirm disappeared");
        }
        UserRecoveryCode::replace_all(&mut tx, user.id, &hashes).await?;
        state
            .security_audit()
            .record_in(
                &mut tx,
                SecurityEvent::new(SecurityEventKind::TotpEnrolled)
                    .user(user.id)
                    .detail("recovery_codes_issued", hashes.len() as i64),
            )
            .await?;
        tx.commit().await?;
        anyhow::Ok(())
    };
    if let Err(e) = commit.await {
        tracing::error!(error = %e, user_id = %user.id, "failed to confirm TOTP enrolment");
        return render_server_error("Could not confirm two-factor authentication.");
    }
    // Replay protection for the confirming code itself: a confirmed factor
    // whose first code could still be replayed against `/confirm` again (it
    // cannot — the row is now confirmed and `/confirm` only acts on an
    // unconfirmed one — but belt-and-braces matches every other check path).
    if let Err(e) = UserTotp::advance_step(state.db(), user.id, step).await {
        tracing::warn!(error = %e, user_id = %user.id, "failed to record the confirming code's step");
    }

    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(user_id = %user.id, "TOTP enrolment confirmed");

    render_page(
        &state,
        &session,
        &user,
        PageExtra {
            just_enrolled: Some(plain_codes),
            ..Default::default()
        },
    )
    .await
}

/// `POST /user/two-factor/remove` — drop the factor and its recovery codes,
/// given a current code.
async fn remove_factor(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Form(pairs): axum::extract::Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let Some(secret_box) = state.secret_box() else {
        return crate::error::AppError::with_status(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "Two-factor authentication is not available on this site.",
        )
        .into_response();
    };

    if let Err(retry_after) = state
        .rate_limiter()
        .check("password", &user.id.to_string())
        .await
    {
        return crate::middleware::rate_limit_response(retry_after);
    }

    let user_ctx = super::helpers::user_context_for(&state, &user).await;
    let (form_state, plugin_errors) = match super::admin_form::check_as(
        &state,
        &session,
        &user_ctx,
        &posted,
        "two_factor_remove",
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => (Some(form_state), Vec::new()),
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => (None, errors),
    };

    let code = posted.get("code").unwrap_or_default().trim();
    let mut errors: Vec<String> = Vec::new();

    let Some(row) = UserTotp::find_confirmed(state.db(), user.id)
        .await
        .unwrap_or(None)
    else {
        errors.push("Two-factor authentication is not enabled.".to_string());
        let mut remove_errors = plugin_errors;
        remove_errors.extend(errors.into_iter().map(ValidationError::form));
        return render_page(
            &state,
            &session,
            &user,
            PageExtra {
                remove_errors,
                ..Default::default()
            },
        )
        .await;
    };

    let mut verified = false;
    if code.is_empty() {
        errors.push("Enter the current code from your authenticator app.".to_string());
    } else {
        match totp::unseal_secret(secret_box, user.id, &row.secret) {
            Ok(secret_bytes) => {
                let site_name = site_name(&state).await;
                match totp::build_totp(Some(secret_bytes), &site_name, &user.name) {
                    Ok(t) => match totp::checked_step(&t, code, row.last_used_step) {
                        Some(step) => {
                            if UserTotp::advance_step(state.db(), user.id, step)
                                .await
                                .unwrap_or(false)
                            {
                                verified = true;
                            } else {
                                errors.push("That code has already been used.".to_string());
                            }
                        }
                        None => errors.push("That code is not correct.".to_string()),
                    },
                    Err(e) => {
                        tracing::error!(error = %e, "failed to rebuild the TOTP factor to check it");
                        errors.push("Could not check that code.".to_string());
                    }
                }
            }
            Err(e) => {
                tracing::error!(error = %e, user_id = %user.id, "failed to unseal the stored TOTP secret");
                errors.push("Could not check that code.".to_string());
            }
        }
    }

    let form_state = match (form_state, verified) {
        (Some(form_state), true) if errors.is_empty() => form_state,
        _ => {
            let mut remove_errors = plugin_errors;
            remove_errors.extend(errors.into_iter().map(ValidationError::form));
            return render_page(
                &state,
                &session,
                &user,
                PageExtra {
                    remove_errors,
                    ..Default::default()
                },
            )
            .await;
        }
    };

    let remove = async {
        let mut tx = state.db().begin().await?;
        UserTotp::delete(&mut *tx, user.id).await?;
        sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = $1")
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
        state
            .security_audit()
            .record_in(
                &mut tx,
                SecurityEvent::new(SecurityEventKind::TotpRemoved).user(user.id),
            )
            .await?;
        tx.commit().await?;
        anyhow::Ok(())
    };
    if let Err(e) = remove.await {
        tracing::error!(error = %e, user_id = %user.id, "failed to remove TOTP enrolment");
        return render_server_error("Could not remove two-factor authentication.");
    }

    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    tracing::info!(user_id = %user.id, "TOTP enrolment removed");

    render_page(&state, &session, &user, PageExtra::default()).await
}

/// The two-factor enrolment router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/user/two-factor", get(two_factor_page))
        .route("/user/two-factor/setup", post(start_setup))
        .route("/user/two-factor/confirm", post(confirm_setup))
        .route("/user/two-factor/remove", post(remove_factor))
}
