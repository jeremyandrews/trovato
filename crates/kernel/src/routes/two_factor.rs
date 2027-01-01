//! The two factor pages (B350d): `/user/two-factor` and the posts under it.
//!
//! Somebody signed in sees whether their account has a second factor, sets one
//! up with an authenticator app, and removes it. Signing in asks for its code
//! (`routes::sign_in`), so starting a setup asks for the proof the account
//! gives (`services::account_proof`, B674): its password, one of its passkeys,
//! or a recent sign in. Somebody at an open session could otherwise enrol an
//! app of their own and lock the owner out, or use its code to add a passkey.
//!
//! What a page shows once stays shown once. The key and its QR code are in the
//! answer to the post that made them and the recovery codes in the answer to
//! the post that confirmed, never on a later `GET`: whoever else holds the
//! session could otherwise read the key of a setup its owner then confirms.
//! Reloading such an answer sends a spent form token, which is refused. Every
//! answer here is `no-store`.
//!
//! The forms are plain posts through the one form pipeline. The one script,
//! `static/js/account-proof.js`, asks for a passkey before a setup is sent
//! when that is the proof the account gives.
//! Their ids start with `user_`, so a plugin's alteration of one is discarded,
//! and the typed code is a `one-time-code` input, which `Form::rendered_inputs`
//! keeps from every form tap.
//!
//! Every code that is checked counts in the account's `password` rate limit,
//! one budget for both pages and the password form, keyed by the account and
//! not by the address, and so does the password a setup asks for. A code typed
//! to confirm or remove does not touch the sign in lockout; a wrong password
//! for a setup does, as it does on the password form.

use crate::routes::routing::{get, post};
use axum::Router;
use axum::extract::{Form as Posted, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use tower_sessions::Session;

use super::helpers::{self, render_server_error, require_login};
use super::sign_in::{self, Hold};
use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, FormState, ValidationError};
use crate::middleware::ClientIp;
use crate::models::{SiteConfig, User, UserRecoveryCode, UserTotp};
use crate::services::account_proof::{self, ProofKind, Purpose};
use crate::services::second_factor::{self, Checked, Confirmed, Removal, Setup};
use crate::state::AppState;

const PATH: &str = "/user/two-factor";
const SETUP_FORM: &str = "user_two_factor_setup";
const CONFIRM_FORM: &str = "user_two_factor_confirm";
const REMOVE_FORM: &str = "user_two_factor_remove";

pub(super) const WRONG_CODE: &str = "That code is not correct, or it was already used. \
     Wait for the next code in your app and try again.";

/// The page's address, in the language of the request.
pub(super) fn url() -> String {
    format!("{}{PATH}", crate::i18n::request_language_prefix())
}

/// Where a form under the page posts, in the language of the page it is on:
/// the answer shows things once, so it cannot be read again in another.
fn action(step: &str) -> String {
    format!("{}{PATH}/{step}", crate::i18n::request_language_prefix())
}

/// The proof the account gives is asked for ([`account_proof::form_fields`]):
/// an open session could otherwise enrol an app of its own (B674).
fn setup_form(label: &str, proofs: &[ProofKind], recent: bool) -> Form {
    let form = Form::new(SETUP_FORM).action(action("setup"));
    account_proof::form_fields(form, proofs, Purpose::SetUpApp, recent)
        .element("start", FormElement::submit(label).weight(100))
}

fn confirm_form() -> Form {
    Form::new(CONFIRM_FORM)
        .action(action("confirm"))
        .element(
            "code",
            FormElement::input("text")
                .title("Code from your authenticator app")
                .description("The six digits the app shows for this site.")
                .required()
                .attribute("autocomplete", "one-time-code")
                .attribute("inputmode", "numeric")
                .weight(0),
        )
        .element("op", FormElement::submit("Turn on").weight(100))
}

fn remove_form() -> Form {
    Form::new(REMOVE_FORM)
        .action(action("remove"))
        .element(
            "code",
            FormElement::input("text")
                .title("Code from your app, or a recovery code")
                .required()
                .attribute("autocomplete", "one-time-code")
                .attribute("autocapitalize", "none")
                .attribute("spellcheck", "false")
                .weight(0),
        )
        .element(
            "op",
            FormElement::submit("Turn off two-factor authentication").weight(100),
        )
}

/// What a post adds to the page it answers with.
#[derive(Default)]
enum Outcome {
    #[default]
    None,
    /// A setup just started.
    Started(Setup),
    /// The factor just went on, with these recovery codes, and whether that
    /// signed the account out elsewhere, and where a session this ended the
    /// hold of goes on to: the page it asked for at sign in (B676).
    Enrolled(Vec<String>, bool, Option<String>),
    /// The factor was just removed.
    Removed,
    /// Refused, for this reason.
    Refused(StatusCode, Vec<ValidationError>),
    /// Starting a setup was refused: said at the password it asks for.
    SetupRefused(ValidationError),
}

impl Outcome {
    fn refused(status: StatusCode, message: &str) -> Self {
        Self::Refused(status, vec![ValidationError::form(message)])
    }

    /// The account changed under the form: the page shows how it is now.
    fn conflict(message: &str) -> Self {
        Self::refused(StatusCode::CONFLICT, message)
    }
}

/// Keep `response` out of every cache, the browser's own included.
pub(super) fn never_stored(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, private"),
    );
    response
}

/// The page for `user` as things are now, with `outcome` on it.
async fn render(state: &AppState, session: &Session, user: &User, outcome: Outcome) -> Response {
    match build(state, session, user, outcome).await {
        Ok(response) | Err(response) => never_stored(response),
    }
}

/// What a held session is told when its account got a factor that this
/// session did not prove.
pub(super) const SIGN_IN_AGAIN: &str = "Your account has a second factor now, and this browser \
     did not use it. Sign out, and sign in with it.";

async fn build(
    state: &AppState,
    session: &Session,
    user: &User,
    outcome: Outcome,
) -> Result<Response, Response> {
    let failed = |e: anyhow::Error| {
        tracing::error!(error = %e, user_id = %user.id, "failed to show the two factor page");
        render_server_error("Could not show the two-factor authentication page.")
    };
    let factor = UserTotp::find(state.db(), user.id).await.map_err(failed)?;
    let on = factor.as_ref().is_some_and(|f| f.confirmed_at.is_some());
    // Whether this server can seal a new key, and open the one it stored.
    let secret_box = state.secret_box();
    let opens = match (&factor, secret_box) {
        (Some(factor), Some(secret_box)) => second_factor::opens(secret_box, factor),
        (_, secret_box) => secret_box.is_some(),
    };
    if on && secret_box.is_none() {
        tracing::error!(
            user_id = %user.id,
            "an account has a second factor and this server has no ENCRYPTION_KEY to check it with"
        );
    }

    let mut context = tera::Context::new();
    let held = sign_in::hold(state, session, user.id)
        .await
        .map_err(failed)?;
    if held == Hold::SignInAgain {
        // Nothing about the factor is this session's to see or to change.
        return again(state, session, user).await;
    }
    let here = state.factors_here();
    context_hold(&mut context, held, here.rp_id.is_some());

    let mut status = StatusCode::OK;
    let mut errors = Vec::new();
    let mut setup_errors = Vec::new();
    let mut started = false;
    match outcome {
        Outcome::None => {}
        Outcome::Started(setup) => {
            started = true;
            context.insert("key", &setup.key);
            context.insert("qr_svg", &setup.qr_svg);
        }
        Outcome::Enrolled(codes, others_ended, next) => {
            context.insert("recovery_codes", &codes);
            context.insert("others_ended", &others_ended);
            if let Some(next) = next {
                context.insert("continue_to", &next);
            }
        }
        Outcome::Removed => context.insert("removed", &true),
        Outcome::Refused(refused, problems) => {
            status = refused;
            errors = problems;
        }
        Outcome::SetupRefused(problem) => {
            status = StatusCode::UNPROCESSABLE_ENTITY;
            setup_errors.push(problem);
        }
    }
    context.insert("on", &on);
    context.insert("available", &secret_box.is_some());
    context.insert("checkable", &opens);

    let viewer = helpers::user_context_for(state, user).await;
    let draw = |form, errors| super::admin_form::render_as(state, session, &viewer, form, errors);
    // The errors go on the form that is shown first; a page with no form shows
    // them itself.
    let mut errors = Some(errors.as_slice());
    let mut next_errors = || errors.take().unwrap_or_default();
    if on {
        let left = UserRecoveryCode::count_unused(state.db(), user.id)
            .await
            .map_err(failed)?;
        context.insert("codes_left", &left);
        // The last one stays while a role requires one: say so where the
        // form would be, rather than after a code was typed.
        let mut conn = state.db().acquire().await.map_err(|e| failed(e.into()))?;
        let required =
            second_factor::last_required(&mut conn, user.id, here, second_factor::Factor::App)
                .await
                .map_err(failed)?;
        drop(conn);
        context.insert("required", &required);
        if opens && !required {
            let form = draw(remove_form(), next_errors()).await?;
            context.insert("remove_form", &form);
        }
    } else if secret_box.is_some() {
        // A setup this server's key does not open can only be started again.
        let pending = factor.is_some() && opens;
        if pending {
            let form = draw(confirm_form(), next_errors()).await?;
            context.insert("confirm_form", &form);
        }
        if !started {
            let label = if pending { "Start again" } else { "Set up" };
            let shown = if setup_errors.is_empty() {
                next_errors()
            } else {
                &setup_errors
            };
            let proofs = account_proof::accepted_for(state, user.id)
                .await
                .map_err(failed)?
                .unwrap_or_default();
            let recent = account_proof::signed_in_recently(session).await;
            let form = draw(setup_form(label, &proofs, recent), shown).await?;
            context.insert("setup_form", &form);
        }
    }
    let mut unplaced: Vec<&str> = next_errors().iter().map(|e| e.message.as_str()).collect();
    if !context.contains_key("setup_form") {
        unplaced.extend(setup_errors.iter().map(|e| e.message.as_str()));
    }
    context.insert("problems", &unplaced);

    helpers::inject_site_context_for(state, session, &viewer, &mut context, PATH).await;
    match state
        .theme()
        .tera()
        .render("user/two-factor.html", &context)
    {
        Ok(html) => Ok((status, Html(html)).into_response()),
        Err(e) => Err(failed(e.into())),
    }
}

/// What the template is told of a held session: that it is, and whether a
/// passkey can be set up where the request is.
fn context_hold(context: &mut tera::Context, held: Hold, passkeys: bool) {
    context.insert("held", &(held == Hold::Setup));
    context.insert("passkeys_here", &passkeys);
}

/// The page for a held session whose account got a factor elsewhere: how to go
/// on, and nothing else.
async fn again(state: &AppState, session: &Session, user: &User) -> Result<Response, Response> {
    let mut context = tera::Context::new();
    context_hold(&mut context, Hold::Setup, false);
    context.insert("sign_in_again", SIGN_IN_AGAIN);
    let viewer = helpers::user_context_for(state, user).await;
    helpers::inject_site_context_for(state, session, &viewer, &mut context, PATH).await;
    match state
        .theme()
        .tera()
        .render("user/two-factor.html", &context)
    {
        Ok(html) => Ok((StatusCode::CONFLICT, Html(html)).into_response()),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to show the two factor page");
            Err(render_server_error(
                "Could not show the two-factor authentication page.",
            ))
        }
    }
}

/// `GET /user/two-factor`: the account's status, and the forms it allows. A
/// session held for a factor no role requires any more goes on from here.
async fn page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    match sign_in::hold(&state, &session, user.id).await {
        Ok(Hold::Over) => never_stored(axum::response::Redirect::to("/").into_response()),
        Ok(_) => render(&state, &session, &user, Outcome::None).await,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read a held session");
            never_stored(render_server_error(
                "Could not show the two-factor authentication page.",
            ))
        }
    }
}

/// Take the typed code out of a submission, before anything else reads it. The
/// inputs a plugin hears of are those of the saved form the submission names,
/// which need not be one of this page's.
pub(super) fn take_code(posted: &mut PostedForm) -> String {
    take_out(posted, "code").trim().to_string()
}

/// Take every value of `field` out of a submission. Returns the first that is
/// not empty.
fn take_out(posted: &mut PostedForm, field: &str) -> String {
    let mut typed = String::new();
    posted.0.retain_mut(|(name, value)| {
        let taken = name.split('[').next() == Some(field);
        if taken && typed.is_empty() {
            typed = std::mem::take(value);
        }
        !taken
    });
    typed
}

/// A submission of `form_id` checked by the form pipeline, or the answer to
/// send instead.
async fn checked(
    state: &AppState,
    session: &Session,
    user: &User,
    posted: &PostedForm,
    form_id: &str,
) -> Result<FormState, Response> {
    match super::admin_form::check(state, session, user, posted, form_id, Vec::new()).await {
        Ok(form) => Ok(form),
        // A second click, a reload or a page left open too long: show how the
        // account is now, since the first click may have changed it.
        Err(Err(refusal)) if refusal.status() == StatusCode::BAD_REQUEST => {
            let refused = Outcome::refused(
                StatusCode::BAD_REQUEST,
                "This form was already sent, or it has expired. This page shows how your account is now.",
            );
            Err(render(state, session, user, refused).await)
        }
        Err(Err(refusal)) => Err(never_stored(refusal)),
        Err(Ok(errors)) => {
            let refused = Outcome::Refused(StatusCode::UNPROCESSABLE_ENTITY, errors);
            Err(render(state, session, user, refused).await)
        }
    }
}

/// Count one code or password about to be checked against the account's password limit.
/// Refuses when the counter cannot be read: it is the one bound on guessing.
async fn count_attempt(state: &AppState, user: &User) -> Result<(), Response> {
    state
        .rate_limiter()
        .check_closed("password", &user.id.to_string())
        .await
        .map_err(|retry| never_stored(crate::middleware::rate_limit_response(retry)))
}

/// `POST /user/two-factor/setup`: a new key, in place of an unconfirmed one,
/// for whoever gives the proof the account gives (`services::account_proof`).
async fn setup(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(ip): axum::Extension<ClientIp>,
    Posted(pairs): Posted<Vec<(String, String)>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let mut posted = PostedForm(pairs);
    let given = account_proof::take_given(&mut posted);
    let form = match checked(&state, &session, &user, &posted, SETUP_FORM).await {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };
    let Some(secret_box) = state.secret_box() else {
        return unavailable(&state, &session, &user).await;
    };
    let on = match second_factor::is_on(state.db(), user.id).await {
        Ok(on) => on,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read a second factor");
            return never_stored(render_server_error(
                "Could not start setting up two-factor authentication.",
            ));
        }
    };
    // With a factor on, nothing starts a setup. Answered here, and never by
    // `start`: a factor removed after `is_on` read it would let `start` store
    // a new secret for a request that gave no proof.
    if on {
        return render(&state, &session, &user, already_on()).await;
    }
    let asking = account_proof::Asking {
        session: &session,
        purpose: Purpose::SetUpApp,
        ip: &ip.0,
    };
    if let Err(refused) = account_proof::check(&state, &user, asking, given).await {
        return setup_refused(&state, &session, &user, refused).await;
    }
    let started = async {
        let site = SiteConfig::site_name_here(state.db()).await?;
        second_factor::start(state.db(), secret_box, user.id, &site, &user.name).await
    };
    let outcome = match started.await {
        Ok(Some(setup)) => {
            super::admin_form::submitted(&state, &user, &form, &posted).await;
            Outcome::Started(setup)
        }
        Ok(None) => already_on(),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to start a two factor setup");
            return never_stored(render_server_error(
                "Could not start setting up two-factor authentication.",
            ));
        }
    };
    render(&state, &session, &user, outcome).await
}

/// The answer to a setup on an account whose factor is on.
fn already_on() -> Outcome {
    Outcome::conflict(
        "Two-factor authentication is already on. Turn it off before you set it up again.",
    )
}

/// The page that answers a setup whose proof was refused: the reason at the
/// input it is about, or above the form.
async fn setup_refused(
    state: &AppState,
    session: &Session,
    user: &User,
    refused: account_proof::Refusal,
) -> Response {
    use account_proof::Why;
    match refused.why {
        Why::Limited(retry) => never_stored(crate::middleware::rate_limit_response(retry)),
        Why::Failed => never_stored(render_server_error(
            "Could not start setting up two-factor authentication.",
        )),
        _ => {
            let message = refused.message();
            let problem = match refused.field() {
                Some(field) => ValidationError::field(field, message),
                None => ValidationError::form(message),
            };
            render(state, session, user, Outcome::SetupRefused(problem)).await
        }
    }
}

/// `POST /user/two-factor/confirm`: turn the factor on with a right code, and
/// show the recovery codes.
async fn confirm(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(ip): axum::Extension<ClientIp>,
    Posted(pairs): Posted<Vec<(String, String)>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let mut posted = PostedForm(pairs);
    let code = take_code(&mut posted);
    let form = match checked(&state, &session, &user, &posted, CONFIRM_FORM).await {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };
    let Some(secret_box) = state.secret_box() else {
        return unavailable(&state, &session, &user).await;
    };
    if let Err(refusal) = count_attempt(&state, &user).await {
        return refusal;
    }
    let audit = state.security_audit();
    let held = crate::middleware::second_factor_required(&session).await;
    let confirmed = second_factor::confirm_held(
        state.db(),
        secret_box,
        audit,
        user.id,
        &code,
        &ip.0,
        held.then(|| state.factors_here()),
    )
    .await;
    let outcome = match confirmed {
        Ok(Confirmed::Now(codes)) => {
            // Whoever else holds a session got it without a code.
            // The hold goes first, so that a second click finds it gone.
            // Only a session this ends the hold of goes on to the page it
            // asked for at sign in.
            let next = if held {
                let next = sign_in::take_destination(&session).await;
                sign_in::release(&state, &session).await;
                next
            } else {
                None
            };
            let others_ended = sign_in::end_other_sessions(&state, &session, user.id).await;
            tracing::info!(user_id = %user.id, "two factor authentication turned on");
            super::admin_form::submitted(&state, &user, &form, &posted).await;
            Outcome::Enrolled(codes, others_ended > 0, next)
        }
        Ok(Confirmed::WrongCode) => {
            tracing::info!(user_id = %user.id, "refused a code for a two factor setup");
            Outcome::refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "That code is not correct. Check that your phone shows the right time and enter \
                 the newest code, or start again to get a new QR code.",
            )
        }
        Ok(Confirmed::AlreadyOn) => Outcome::conflict(
            "Two-factor authentication was already on, and this code changed nothing. If you did \
             not turn it on, contact the site's administrator.",
        ),
        Ok(Confirmed::HasPasskey) => Outcome::conflict(SIGN_IN_AGAIN),
        Ok(Confirmed::NoSetup) => {
            Outcome::conflict("There is no setup to confirm. Start setting it up first.")
        }
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to confirm a second factor");
            return never_stored(render_server_error(
                "Could not turn on two-factor authentication.",
            ));
        }
    };
    render(&state, &session, &user, outcome).await
}

/// `POST /user/two-factor/remove`: delete the factor and its recovery codes,
/// given a current code or an unused recovery code.
async fn remove(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(ip): axum::Extension<ClientIp>,
    Posted(pairs): Posted<Vec<(String, String)>>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };
    let mut posted = PostedForm(pairs);
    let code = take_code(&mut posted);
    let form = match checked(&state, &session, &user, &posted, REMOVE_FORM).await {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };
    let Some(secret_box) = state.secret_box() else {
        return unavailable(&state, &session, &user).await;
    };
    if let Err(refusal) = count_attempt(&state, &user).await {
        return refusal;
    }
    let audit = state.security_audit();
    let here = state.factors_here();
    let removed =
        second_factor::remove(state.db(), secret_box, audit, user.id, &code, &ip.0, here).await;
    let checked = match removed {
        Ok(Removal::Required) => {
            audit
                .emit(
                    SecurityEvent::failure(SecurityEventKind::CredentialRemovalBlocked)
                        .user(user.id)
                        .ip(&ip.0)
                        .detail("removing", "totp")
                        .detail("reason", "second_factor_required"),
                )
                .await;
            let refused = Outcome::conflict(second_factor::LAST_REQUIRED);
            return render(&state, &session, &user, refused).await;
        }
        Ok(Removal::Checked(checked)) => Ok(checked),
        Err(e) => Err(e),
    };
    let outcome = match checked {
        Ok(Checked::Proved(_)) => {
            super::admin_form::submitted(&state, &user, &form, &posted).await;
            tracing::info!(user_id = %user.id, "two factor authentication turned off");
            Outcome::Removed
        }
        Ok(Checked::WrongCode) => {
            // On the account's record: a guess at this form is made with an open
            // session of the account.
            audit
                .emit(
                    SecurityEvent::failure(SecurityEventKind::CredentialRemovalBlocked)
                        .user(user.id)
                        .ip(&ip.0)
                        .detail("removing", "totp")
                        .detail("reason", "wrong_code"),
                )
                .await;
            Outcome::refused(StatusCode::UNPROCESSABLE_ENTITY, WRONG_CODE)
        }
        Ok(Checked::NoFactor) => {
            Outcome::conflict("Two-factor authentication was already turned off.")
        }
        Ok(Checked::KeyMismatch) => return unavailable(&state, &session, &user).await,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to remove a second factor");
            return never_stored(render_server_error(
                "Could not turn off two-factor authentication.",
            ));
        }
    };
    render(&state, &session, &user, outcome).await
}

/// The answer to a post this server has no key for. The page itself says so.
async fn unavailable(state: &AppState, session: &Session, user: &User) -> Response {
    let refused = Outcome::Refused(StatusCode::CONFLICT, Vec::new());
    render(state, session, user, refused).await
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user/two-factor",
        param: super::account::Param::Any,
        methods: || get(page),
    },
    super::account::AccountRoute {
        path: "/user/two-factor/setup",
        param: super::account::Param::Any,
        methods: || post(setup),
    },
    super::account::AccountRoute {
        path: "/user/two-factor/confirm",
        param: super::account::Param::Any,
        methods: || post(confirm),
    },
    super::account::AccountRoute {
        path: "/user/two-factor/remove",
        param: super::account::Param::Any,
        methods: || post(remove),
    },
];

/// The two factor pages' router.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_code_leaves_the_submission() {
        let mut posted = PostedForm(
            [
                ("_token", "t"),
                ("code", " 123 456 "),
                ("code[0]", "654321"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .to_vec(),
        );
        assert_eq!(take_code(&mut posted), "123 456");
        assert_eq!(posted.0, [("_token".to_string(), "t".to_string())]);
        assert_eq!(take_code(&mut posted), "");
    }
}
