//! WebAuthn/passkey ceremony endpoints (FR-7a, design §1).
//!
//! Both ceremonies are two round trips of **JSON** — `/start` emits the options
//! the browser hands to `navigator.credentials.create()` / `.get()`, `/finish`
//! verifies what comes back. Exposing them as JSON endpoints (rather than an SSR
//! variant plus an API variant) means one ceremony implementation with two entry
//! pages, matching the FR-30 "one retrieval path, two render tails" posture: the
//! SSR pages ship the glue JS and call exactly these endpoints, and a pure-API
//! client drives them directly.
//!
//! The in-flight ceremony state lives in the Redis-backed **session** (design
//! §1, D-34) under [`SESSION_WEBAUTHN_REG`] / [`SESSION_WEBAUTHN_AUTH`], which
//! binds each challenge to the browser that requested it and needs no new store.
//!
//! On successful authentication `/login/finish` establishes the session through
//! the existing `routes::sign_in::sign_in`, so `session.cycle_id()` fires
//! after the auth-state change with no new code on that seam (AC-2).

use crate::routes::routing::post;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde::Deserialize;
use tower_sessions::Session;
use tracing::{info, warn};
use uuid::Uuid;
use webauthn_rs::prelude::{PublicKeyCredential, RegisterPublicKeyCredential};

use super::sign_in::Hold;
use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::models::WebauthnCredential;
use crate::models::webauthn_credential::{counter_regressed, encode_credential_id};
use crate::routes::helpers::{require_csrf_header, require_login, require_login_json};
use crate::services::account_proof::{self, ProofKind, Purpose};
use crate::services::second_factor::{self, Factor, Owed};
use crate::services::webauthn::{
    PendingAuthentication, PendingProof, PendingRegistration, SESSION_WEBAUTHN_AUTH,
    SESSION_WEBAUTHN_PROOF, SESSION_WEBAUTHN_REG, ceremony_expiry, ceremony_is_live,
};
use crate::state::AppState;

/// The client IP and User-Agent for an audit event.
fn request_context(
    headers: &HeaderMap,
    client_ip: &crate::middleware::ClientIp,
) -> (String, String) {
    let ua = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    (client_ip.0.clone(), ua)
}

// ─── Registration (Story 4.1) ────────────────────────────────────────────────

/// Body of `POST /user/webauthn/register/finish`.
#[derive(Deserialize)]
pub struct RegisterFinishRequest {
    /// What `navigator.credentials.create()` returned, serialized.
    pub credential: RegisterPublicKeyCredential,
    /// Optional user-assigned label for the new passkey.
    #[serde(default)]
    pub device_name: Option<String>,
}

/// `POST /user/webauthn/register/start` — begin registering a passkey.
///
/// Requires an authenticated session: registering a passkey is an operation on
/// an existing account, never a way to create one. Already-registered
/// credentials are passed as `exclude_credentials` so an authenticator that is
/// already enrolled declines rather than silently creating a duplicate.
///
/// The session alone is not enough (B674): the body carries the proof that the
/// account is its owner's, which `services::account_proof` checks before a
/// challenge is made. Every start needs its own. A refusal answers 403 with a
/// stable `code` and the `proofs` the account may give.
///
/// A session held until its account has a second factor (B353) may register one
/// too, as long as the account has none.
async fn register_start(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let Some(webauthn) = state.webauthn() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not available on this site.",
        )
        .into_response();
    };
    let given = match account_proof::given_in_json(&body) {
        Ok(given) => given,
        Err(refusal) => return refusal.into_response(),
    };
    let asking = account_proof::Asking {
        session: &session,
        purpose: Purpose::AddPasskey,
        ip: &client_ip.0,
    };
    let proven = match account_proof::check(&state, &user, asking, given).await {
        Ok(proven) => proven,
        Err(refusal) => return refusal.into_json(),
    };

    let existing = match WebauthnCredential::list_for_user(state.db(), user.id).await {
        Ok(creds) => creds,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to load existing credentials");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not start registration.",
            )
            .into_response();
        }
    };

    let exclude: Vec<_> = existing
        .iter()
        .filter_map(|c| c.passkey().ok().map(|p| p.cred_id().clone()))
        .collect();

    let (challenge, reg_state) = match webauthn.start_passkey_registration(
        user.id,
        &user.name,
        &user.name,
        if exclude.is_empty() {
            None
        } else {
            Some(exclude)
        },
    ) {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "failed to start passkey registration");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not start registration.",
            )
            .into_response();
        }
    };

    let pending = PendingRegistration {
        state: reg_state,
        expires_at: ceremony_expiry(chrono::Utc::now().timestamp()),
        user_id: user.id,
        proof: Some(proven),
    };
    if let Err(e) = session.insert(SESSION_WEBAUTHN_REG, pending).await {
        tracing::error!(error = %e, "failed to store registration ceremony state");
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not start registration.",
        )
        .into_response();
    }

    // CSRF tokens are single-use (`form::csrf::verify_csrf_token` consumes the
    // one it matched), and this ceremony is two round trips. Rather than drop
    // CSRF from the second leg, `/start` mints the token `/finish` will need and
    // hands it back with the challenge. Both legs stay protected.
    let next_token = crate::form::csrf::generate_csrf_token(&session).await;

    Json(serde_json::json!({
        "options": challenge,
        "csrf_token": next_token,
    }))
    .into_response()
}

/// `POST /user/webauthn/register/finish` — verify and store the new passkey.
async fn register_finish(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
    Json(body): Json<RegisterFinishRequest>,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let Some(webauthn) = state.webauthn() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not available on this site.",
        )
        .into_response();
    };
    let (ip, ua) = request_context(&headers, &client_ip);

    let audit_failure = |reason: &'static str| {
        SecurityEvent::failure(SecurityEventKind::PasskeyRegistrationFailed)
            .user(user.id)
            .ip(ip.clone())
            .user_agent(ua.clone())
            .detail("reason", reason)
    };

    // The ceremony is single-use: take it out of the session before verifying,
    // so a failed or replayed `/finish` cannot be retried against the same
    // challenge.
    let pending: Option<PendingRegistration> =
        session.remove(SESSION_WEBAUTHN_REG).await.ok().flatten();
    let Some(pending) = pending else {
        state
            .security_audit()
            .emit(audit_failure("no_ceremony_in_progress"))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "No registration in progress.",
        )
        .into_response();
    };

    if !ceremony_is_live(pending.expires_at, chrono::Utc::now().timestamp()) {
        state
            .security_audit()
            .emit(audit_failure("ceremony_expired"))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "Registration expired. Try again.",
        )
        .into_response();
    }

    // A ceremony started as one account must never be completed as another —
    // the session could have been re-authenticated in between.
    if pending.user_id != user.id {
        warn!(
            started_for = %pending.user_id,
            finishing_as = %user.id,
            "passkey registration finished by a different account than it was started for"
        );
        state
            .security_audit()
            .emit(audit_failure("ceremony_account_mismatch"))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "No registration in progress.",
        )
        .into_response();
    }

    // A ceremony stored by a server from before B674 holds no proof.
    let Some(proof) = pending.proof else {
        state
            .security_audit()
            .emit(audit_failure("ceremony_without_proof"))
            .await;
        return no_longer_accepted();
    };

    let passkey = match webauthn.finish_passkey_registration(&body.credential, &pending.state) {
        Ok(pk) => pk,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "passkey registration verification failed");
            state
                .security_audit()
                .emit(audit_failure("verification_failed"))
                .await;
            return crate::error::AppError::with_status(
                StatusCode::BAD_REQUEST,
                "Registration could not be verified.",
            )
            .into_response();
        }
    };

    let device_name = body
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());

    // A held session proved the password alone: it adds no passkey to an
    // account that has got a factor since. And whatever proved the account at
    // `/start` must still be what it would be asked for now, of the same
    // password. Read under the account's lock, as every change to its
    // factors is made.
    let held = crate::middleware::second_factor_required(&session).await;
    let here = state.factors_here();
    let opened = async {
        let mut tx = state.db().begin().await?;
        second_factor::lock_account(&mut tx, user.id).await?;
        let has_factor = held
            && (crate::models::UserTotp::find_confirmed(&mut *tx, user.id)
                .await?
                .is_some()
                || second_factor::owed(&mut tx, user.id, here).await? == Owed::Passkey);
        let still = has_factor
            || account_proof::still_accepted(&mut tx, user.id, here, &session, &proof).await?;
        anyhow::Ok((tx, has_factor, still))
    };
    // The credential and `passkey.registered` commit together, or neither
    // happens.
    let mut tx = match opened.await {
        Ok((tx, false, true)) => tx,
        Ok((tx, has_factor, _)) => {
            // Over before the event is written: that one names the account
            // on another connection, and would wait for the lock held here.
            if let Err(e) = tx.rollback().await {
                warn!(error = %e, "failed to end a refused registration");
            }
            if !has_factor {
                state
                    .security_audit()
                    .emit(audit_failure("proof_no_longer_accepted"))
                    .await;
                return no_longer_accepted();
            }
            state
                .security_audit()
                .emit(audit_failure("account_has_a_factor"))
                .await;
            return crate::error::AppError::with_status(
                StatusCode::CONFLICT,
                super::two_factor::SIGN_IN_AGAIN,
            )
            .into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to start storing a passkey");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not store the passkey.",
            )
            .into_response();
        }
    };
    let credential = match WebauthnCredential::create(
        &mut *tx,
        user.id,
        &passkey,
        &state.webauthn_settings().rp_id,
        device_name,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            // The unique constraint on `credential_id` is load-bearing here: it
            // is how "this authenticator is already registered (possibly to
            // another account)" is detected rather than silently rebound.
            warn!(error = %e, user_id = %user.id, "failed to store registered passkey");
            // As above: no lock is held while the event is written.
            if let Err(e) = tx.rollback().await {
                warn!(error = %e, "failed to end a refused registration");
            }
            state
                .security_audit()
                .emit(audit_failure("credential_already_registered"))
                .await;
            return crate::error::AppError::with_status(
                StatusCode::CONFLICT,
                "That authenticator is already registered.",
            )
            .into_response();
        }
    };

    let recorded = state
        .security_audit()
        .record_in(
            &mut tx,
            SecurityEvent::new(SecurityEventKind::PasskeyRegistered)
                .user(user.id)
                .subject(&credential.credential_id)
                .ip(ip)
                .user_agent(ua)
                .detail("credential_row_id", credential.id.to_string())
                .detail("backup_eligible", credential.backup_eligible),
        )
        .await;
    if let Err(e) = match recorded {
        Ok(()) => tx.commit().await.map_err(anyhow::Error::from),
        Err(e) => Err(e),
    } {
        tracing::error!(error = %e, user_id = %user.id, "failed to store a registered passkey");
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not store the passkey.",
        )
        .into_response();
    }
    info!(user_id = %user.id, credential = %credential.id, "passkey registered");
    // What the session was held for, where a passkey works. Whoever else got
    // in without one goes, as when an app is turned on.
    if held && here.rp_id.is_some() {
        super::sign_in::release(&state, &session).await;
        super::sign_in::end_other_sessions(&state, &session, user.id).await;
    }

    Json(serde_json::json!({
        "success": true,
        "credential_id": credential.id,
        "device_name": credential.display_name(),
    }))
    .into_response()
}

/// Body of `POST /user/webauthn/proof/start`.
#[derive(Deserialize)]
pub struct ProofStartRequest {
    /// What the proof is for: `add_passkey`, `set_up_app`, `recovery_codes`
    /// or `link_provider`. The assertion proves nothing for another.
    pub purpose: Purpose,
}

/// `POST /user/webauthn/proof/start`: the challenge for one of the account's
/// passkeys, as the proof that the account is its owner's (B674).
///
/// Its own ceremony, under its own session key
/// ([`crate::services::webauthn::SESSION_WEBAUTHN_PROOF`]): single use, tied to
/// the account, to the purpose and to the relying party id, and with the same
/// expiry as every other. Only passkeys that work under the current relying
/// party id are offered. The answer to it goes, as `passkey`, in the body of
/// the request it is for, which checks it with the signature counter as a sign
/// in does. An account that may not give a passkey is answered 403
/// `proof_required`, with the proofs it may give.
async fn proof_start(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
    Json(body): Json<ProofStartRequest>,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let failed = || {
        crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            crate::i18n::text("Could not start passkey verification.", &[]),
        )
        .into_response()
    };
    let here = state.factors_here();
    let (Some(webauthn), Some(rp_id)) = (state.webauthn(), here.rp_id) else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            crate::i18n::text("Passkeys are not available on this site.", &[]),
        )
        .into_response();
    };
    let proofs = match account_proof::accepted_for(&state, user.id).await {
        Ok(Some(proofs)) => proofs,
        Ok(None) => return failed(),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read what proves an account");
            return failed();
        }
    };
    if !proofs.contains(&ProofKind::Passkey) {
        let refused = account_proof::Refusal {
            why: account_proof::Why::Required,
            proofs,
        };
        let asking = account_proof::Asking {
            session: &session,
            purpose: body.purpose,
            ip: &client_ip.0,
        };
        account_proof::record_refusal(&state, user.id, asking, Some(ProofKind::Passkey), &refused)
            .await;
        return refused.into_json();
    }
    let credentials = match WebauthnCredential::list_for_user(state.db(), user.id).await {
        Ok(credentials) => credentials,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to load passkeys for a proof");
            return failed();
        }
    };
    let passkeys: Vec<_> = credentials
        .iter()
        .filter(|c| c.works_under(rp_id))
        .filter_map(|c| c.passkey().ok())
        .collect();
    let (challenge, auth_state) = match webauthn.start_passkey_authentication(&passkeys) {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "failed to start a passkey proof");
            return failed();
        }
    };
    let pending = PendingProof {
        state: auth_state,
        expires_at: ceremony_expiry(chrono::Utc::now().timestamp()),
        user_id: user.id,
        purpose: body.purpose,
        rp_id: rp_id.to_string(),
        nonce: Uuid::new_v4().simple().to_string(),
    };
    if let Err(e) = session.insert(SESSION_WEBAUTHN_PROOF, pending).await {
        tracing::error!(error = %e, "failed to store a passkey proof ceremony");
        return failed();
    }
    let next_token = crate::form::csrf::generate_csrf_token(&session).await;
    Json(serde_json::json!({
        "options": challenge,
        "csrf_token": next_token,
    }))
    .into_response()
}

/// The answer to a `/register/finish` whose proof would not be accepted now:
/// the account changed since `/start` (an app was turned on, a role began to
/// require a factor, the password changed), or the ceremony holds no proof.
fn no_longer_accepted() -> Response {
    crate::error::AppError::action_required(
        "proof_no_longer_accepted",
        crate::i18n::text(
            "Your account changed while the passkey was being made. Start again.",
            &[],
        ),
    )
    .into_response()
}

// ─── Authentication (Story 4.2) ──────────────────────────────────────────────

/// Body of `POST /user/webauthn/login/start`.
#[derive(Deserialize)]
pub struct LoginStartRequest {
    /// The account attempting to authenticate.
    ///
    /// Passkey login is account-scoped here rather than discoverable-credential
    /// based: the allow-list is built from the named account's registered
    /// credentials. See the handler docs on why this is not an enumeration
    /// oracle.
    pub username: String,
}

/// Body of `POST /user/webauthn/login/finish`.
#[derive(Deserialize)]
pub struct LoginFinishRequest {
    /// What `navigator.credentials.get()` returned, serialized.
    pub credential: PublicKeyCredential,
}

/// `POST /user/webauthn/login/start` — begin authenticating with a passkey.
///
/// **Enumeration posture.** An unknown username, a known username with no
/// passkeys, and an inactive account all produce the same generic failure, and
/// all are rate-limited on the same `login` counter as a password attempt. What
/// this endpoint cannot hide is that a *successful* start implies a passkey
/// exists — that is inherent to WebAuthn's allow-list model, and the mitigation
/// is the rate limit, not a pretence.
async fn login_start(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Json(body): Json<LoginStartRequest>,
) -> Response {
    // Same counter as password login: a passkey ceremony must not be a way
    // around the login rate limit.
    if let Err(retry_after) = state.rate_limiter().check("login", &client_ip.0).await {
        return crate::middleware::rate_limit_response(retry_after);
    }
    // Another sign in starts: one that waited for its code is over.
    super::sign_in::forget(&session).await;
    let Some(webauthn) = state.webauthn() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not available on this site.",
        )
        .into_response();
    };

    let generic = || {
        crate::error::AppError::with_status(
            StatusCode::UNAUTHORIZED,
            "Could not start passkey authentication.",
        )
        .into_response()
    };

    let user = match state.users().find_by_name(&body.username).await {
        Ok(Some(u)) if u.is_active() => u,
        Ok(_) => return generic(),
        Err(e) => {
            tracing::error!(error = %e, "database error starting passkey authentication");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not start passkey authentication.",
            )
            .into_response();
        }
    };

    let credentials = match WebauthnCredential::list_for_user(state.db(), user.id).await {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "failed to load credentials for authentication");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not start passkey authentication.",
            )
            .into_response();
        }
    };

    // A passkey registered under another RP ID cannot work here; offering it
    // would only make the browser fail the ceremony.
    let active_rp_id = &state.webauthn_settings().rp_id;
    let passkeys: Vec<_> = credentials
        .iter()
        .filter(|c| c.works_under(active_rp_id))
        .filter_map(|c| c.passkey().ok())
        .collect();
    if passkeys.is_empty() {
        return generic();
    }

    let (challenge, auth_state) = match webauthn.start_passkey_authentication(&passkeys) {
        Ok(v) => v,
        Err(e) => {
            warn!(error = %e, user_id = %user.id, "failed to start passkey authentication");
            return generic();
        }
    };

    let pending = PendingAuthentication {
        state: auth_state,
        expires_at: ceremony_expiry(chrono::Utc::now().timestamp()),
        user_id: user.id,
    };
    if let Err(e) = session.insert(SESSION_WEBAUTHN_AUTH, pending).await {
        tracing::error!(error = %e, "failed to store authentication ceremony state");
        return generic();
    }

    Json(challenge).into_response()
}

/// `POST /user/webauthn/login/finish` — verify the assertion and log the user in.
///
/// On success this calls the *existing* `routes::sign_in::sign_in`, whose first act is
/// `session.cycle_id()`, so the fixation invariant holds for passkey login with
/// no new code on that seam (AC-2), and a passkey login writes the same
/// `SESSION_USER_ID` as a password login — one principal (FINDING-A4).
///
/// D-37 counter regression is handled here: a rejected assertion whose counter
/// did not advance flags the credential and audits, and never auto-revokes.
async fn login_finish(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    headers: HeaderMap,
    Json(body): Json<LoginFinishRequest>,
) -> Response {
    let (ip, ua) = request_context(&headers, &client_ip);

    // Single-use: remove the ceremony before verifying so a replayed `/finish`
    // has nothing to verify against.
    let pending: Option<PendingAuthentication> =
        session.remove(SESSION_WEBAUTHN_AUTH).await.ok().flatten();

    let audit_login_failure = |user_id: Option<Uuid>, reason: &'static str| {
        SecurityEvent::failure(SecurityEventKind::LoginFailed)
            .maybe_user(user_id)
            .ip(ip.clone())
            .user_agent(ua.clone())
            .detail("method", "passkey")
            .detail("reason", reason)
    };

    let Some(pending) = pending else {
        state
            .security_audit()
            .emit(audit_login_failure(None, "no_ceremony_in_progress"))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "No authentication in progress.",
        )
        .into_response();
    };

    if !ceremony_is_live(pending.expires_at, chrono::Utc::now().timestamp()) {
        state
            .security_audit()
            .emit(audit_login_failure(
                Some(pending.user_id),
                "ceremony_expired",
            ))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "Authentication expired. Try again.",
        )
        .into_response();
    }

    // Disabled mid-ceremony is the only way this is reached (`/login/start`
    // already refuses when passkeys are unavailable), but fail closed rather
    // than unwrap a relying party that no longer exists.
    let Some(webauthn) = state.webauthn() else {
        return crate::error::AppError::with_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Passkeys are not available on this site.",
        )
        .into_response();
    };

    // Which credential is being asserted, for the D-37 flag and the audit trail.
    let asserted_id = encode_credential_id(body.credential.raw_id.as_ref());
    let stored = WebauthnCredential::find_by_credential_id(state.db(), &asserted_id)
        .await
        .ok()
        .flatten()
        // Scope to the account the ceremony was started for. A credential that
        // belongs to someone else must not be usable to complete this flow.
        .filter(|c| c.user_id == pending.user_id);

    let auth_result = match webauthn.finish_passkey_authentication(&body.credential, &pending.state)
    {
        Ok(r) => r,
        Err(e) => {
            // D-37: distinguish a counter regression from an ordinary failure.
            // `webauthn-rs` enforces the same rule we state in
            // `counter_regressed` and surfaces it as this variant.
            let regressed = matches!(
                e,
                webauthn_rs::prelude::WebauthnError::CredentialPossibleCompromise
            );
            warn!(
                error = %e,
                user_id = %pending.user_id,
                counter_regression = regressed,
                "passkey authentication failed"
            );

            if regressed && let Some(cred) = stored.as_ref() {
                // Flag, never auto-revoke: a false positive on auto-revoke is a
                // self-inflicted lockout, and a regression has benign causes
                // (authenticator restore) as well as the cloned-key one.
                if let Err(e) = cred
                    .flag(
                        state.db(),
                        "signature counter regressed (possible cloned authenticator)",
                    )
                    .await
                {
                    tracing::error!(error = %e, "failed to flag credential after counter regression");
                }
                state
                    .security_audit()
                    .emit(
                        SecurityEvent::failure(SecurityEventKind::PasskeyCounterRegression)
                            .user(pending.user_id)
                            .subject(&asserted_id)
                            .ip(ip.clone())
                            .user_agent(ua.clone())
                            .detail("stored_sign_count", cred.sign_count)
                            .detail("disposition", "rejected_and_flagged_not_revoked"),
                    )
                    .await;
            }

            state
                .security_audit()
                .emit(audit_login_failure(
                    Some(pending.user_id),
                    if regressed {
                        "counter_regression"
                    } else {
                        "assertion_invalid"
                    },
                ))
                .await;
            return crate::error::AppError::with_status(
                StatusCode::UNAUTHORIZED,
                "Authentication failed.",
            )
            .into_response();
        }
    };

    let Some(credential) = stored else {
        // The library verified an assertion against a credential we cannot find
        // under this account. Fail closed rather than log anyone in.
        warn!(
            user_id = %pending.user_id,
            "verified assertion for a credential not owned by the ceremony's account"
        );
        state
            .security_audit()
            .emit(audit_login_failure(
                Some(pending.user_id),
                "credential_not_owned",
            ))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::UNAUTHORIZED,
            "Authentication failed.",
        )
        .into_response();
    };

    // Belt-and-braces on D-37: state the invariant in kernel terms too, so a
    // library-side change in the counter policy cannot silently relax it.
    if counter_regressed(credential.sign_count, i64::from(auth_result.counter())) {
        if let Err(e) = credential
            .flag(
                state.db(),
                "signature counter regressed (possible cloned authenticator)",
            )
            .await
        {
            tracing::error!(error = %e, "failed to flag credential after counter regression");
        }
        state
            .security_audit()
            .emit(
                SecurityEvent::failure(SecurityEventKind::PasskeyCounterRegression)
                    .user(pending.user_id)
                    .subject(&asserted_id)
                    .ip(ip.clone())
                    .user_agent(ua.clone())
                    .detail("stored_sign_count", credential.sign_count)
                    .detail("presented_sign_count", auth_result.counter())
                    .detail("disposition", "rejected_and_flagged_not_revoked"),
            )
            .await;
        state
            .security_audit()
            .emit(audit_login_failure(
                Some(pending.user_id),
                "counter_regression",
            ))
            .await;
        return crate::error::AppError::with_status(
            StatusCode::UNAUTHORIZED,
            "Authentication failed.",
        )
        .into_response();
    }

    let user = match crate::models::User::find_by_id(state.db(), pending.user_id).await {
        Ok(Some(u)) if u.is_active() => u,
        _ => {
            state
                .security_audit()
                .emit(audit_login_failure(
                    Some(pending.user_id),
                    "account_unavailable",
                ))
                .await;
            return crate::error::AppError::with_status(
                StatusCode::UNAUTHORIZED,
                "Authentication failed.",
            )
            .into_response();
        }
    };

    if let Err(e) = credential
        .record_authentication(state.db(), &auth_result)
        .await
    {
        // Losing the counter update is a security-relevant degradation (the next
        // regression check compares against a stale value), so it is loud — but
        // the authentication itself already succeeded.
        tracing::error!(error = %e, "failed to record passkey authentication");
    }

    // AC-2: the one and only way to a session (`routes::sign_in`), whose first
    // act is `cycle_id`, so the fixation invariant holds here for free. It
    // clears the failed attempts, records the login and sends the event once
    // the session exists. A passkey is a second factor: no code is asked.
    let client = super::sign_in::Client {
        ip: &ip,
        user_agent: &ua,
    };
    let cleared = super::sign_in::Cleared::by_passkey(user, asserted_id);
    match super::sign_in::sign_in(&state, &session, cleared, client).await {
        Ok(signed_in) => match signed_in.linked {
            Some(destination) => {
                Json(serde_json::json!({"success":true,"destination":destination})).into_response()
            }
            None => Json(serde_json::json!({ "success": true })).into_response(),
        },
        Err(_) => crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Authentication failed.",
        )
        .into_response(),
    }
}

// ─── Credential management (Story 4.3) ───────────────────────────────────────

/// One credential as the management page renders it.
#[derive(serde::Serialize)]
struct CredentialView {
    id: String,
    device_name: String,
    created_at: String,
    last_used_at: Option<String>,
    transports: Vec<String>,
    backup_state: bool,
    flagged: bool,
    flag_reason: Option<String>,
    /// The RP ID it was registered under when that is not this site's: it no
    /// longer works here.
    stale_rp_id: Option<String>,
}

impl CredentialView {
    fn new(c: &WebauthnCredential, active_rp_id: &str) -> Self {
        Self {
            stale_rp_id: (!c.works_under(active_rp_id)).then(|| c.rp_id.clone()),
            id: c.id.to_string(),
            device_name: c.display_name(),
            created_at: c.created_at.format("%Y-%m-%d %H:%M UTC").to_string(),
            last_used_at: c
                .last_used_at
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()),
            transports: c.transports.clone(),
            backup_state: c.backup_state,
            flagged: c.flagged_at.is_some(),
            flag_reason: c.flag_reason.clone(),
        }
    }
}

/// Build the account's current access snapshot for the ≥1-path invariant.
///
/// `non_password_recovery_paths` is whatever the recovery framework reports.
/// Story 4.3 enforces the invariant against whatever exists; Story 4.6 supplies
/// the real paths.
pub(crate) async fn account_access(
    state: &AppState,
    user: &crate::models::User,
) -> crate::services::account_access::AccountAccess {
    // Only passkeys that work under the active RP ID count: the others are
    // never offered at sign in, so they are no path into the account.
    let passkey_count = WebauthnCredential::count_working_for_user(
        state.db(),
        user.id,
        &state.webauthn_settings().rp_id,
    )
    .await
    .unwrap_or(0)
    .max(0) as usize;

    crate::services::account_access::AccountAccess {
        has_password: !user.pass.is_empty(),
        passkey_count,
        non_password_recovery_paths: crate::services::account_access::active_recovery_path_count(
            state, user,
        )
        .await,
    }
}

/// Body of the credential rename/revoke endpoints.
#[derive(Deserialize)]
pub struct CredentialActionRequest {
    /// New label, for rename only.
    #[serde(default)]
    pub device_name: Option<String>,
}

/// Maximum length of a user-assigned device label.
const MAX_DEVICE_NAME_LEN: usize = 64;

/// `POST /user/passkeys/{id}/rename` — relabel a credential (AC-1).
async fn rename_credential(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
    headers: HeaderMap,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
    Json(body): Json<CredentialActionRequest>,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }

    let name = body.device_name.unwrap_or_default();
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_DEVICE_NAME_LEN {
        return crate::error::AppError::with_status(
            StatusCode::BAD_REQUEST,
            "Give the device a name of 1 to 64 characters.",
        )
        .into_response();
    }

    // Scoped to the owner, so guessing another account's credential id achieves
    // nothing.
    //
    // The new name and `passkey.renamed` commit together, or neither happens.
    let renamed = async {
        let mut tx = state.db().begin().await?;
        let renamed = WebauthnCredential::rename(&mut *tx, id, user.id, name).await?;
        if renamed {
            state
                .security_audit()
                .record_in(
                    &mut tx,
                    SecurityEvent::new(SecurityEventKind::PasskeyRenamed)
                        .user(user.id)
                        .subject(&id.to_string())
                        .ip(client_ip.0),
                )
                .await?;
        }
        tx.commit().await?;
        anyhow::Ok(renamed)
    };
    match renamed.await {
        Ok(true) => {
            Json(serde_json::json!({ "success": true, "device_name": name })).into_response()
        }
        Ok(false) => crate::error::AppError::with_status(StatusCode::NOT_FOUND, "No such passkey.")
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to rename credential");
            crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not rename the passkey.",
            )
            .into_response()
        }
    }
}

/// `POST /user/passkeys/{id}/revoke` — remove a credential (AC-2, AC-3).
///
/// State-changing, so POST + `require_csrf`. The removal is gated by the
/// ≥1-active-recovery-path invariant (D-33): revoking the **last** way into the
/// account is refused, with the reason named, rather than silently permitted and
/// then papered over with a password fallback.
async fn revoke_credential(
    State(state): State<AppState>,
    session: Session,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
    headers: HeaderMap,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let ip = client_ip.0;
    let refused_ip = ip.clone();

    // Confirm ownership before doing anything else, so a bad id is a 404 rather
    // than an invariant question about someone else's account.
    let target_works = match WebauthnCredential::find_owned(state.db(), id, user.id).await {
        Ok(Some(c)) => c.works_under(&state.webauthn_settings().rp_id),
        Ok(None) => {
            return crate::error::AppError::with_status(StatusCode::NOT_FOUND, "No such passkey.")
                .into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to load credential for revocation");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not remove the passkey.",
            )
            .into_response();
        }
    };

    let access = account_access(&state, &user).await;
    // A passkey of another RP ID is no way in (it is never offered), so
    // removing it takes nothing away and is always allowed.
    if let Err(blocked) = access
        .can_remove_passkey()
        .or_else(|e| if target_works { Err(e) } else { Ok(()) })
    {
        state
            .security_audit()
            .emit(
                SecurityEvent::failure(SecurityEventKind::CredentialRemovalBlocked)
                    .user(user.id)
                    .subject(&id.to_string())
                    .ip(ip)
                    .detail("removing", "passkey")
                    .detail("reason", blocked.as_str())
                    .detail("passkey_count", access.passkey_count)
                    .detail("has_password", access.has_password)
                    .detail("recovery_paths", access.non_password_recovery_paths),
            )
            .await;
        return crate::error::AppError::with_status(StatusCode::CONFLICT, blocked.message())
            .into_response();
    }

    // The delete and `passkey.revoked` commit together, or neither happens.
    // Under the account's lock, so of two removals at once the second counts
    // what the first left.
    let here = state.factors_here();
    let revoked = async {
        let mut tx = state.db().begin().await?;
        second_factor::lock_account(&mut tx, user.id).await?;
        if second_factor::last_required(&mut tx, user.id, here, Factor::Passkey(id)).await? {
            return Ok(None);
        }
        let deleted = WebauthnCredential::delete_owned(&mut *tx, id, user.id).await?;
        if deleted {
            state
                .security_audit()
                .record_in(
                    &mut tx,
                    SecurityEvent::new(SecurityEventKind::PasskeyRevoked)
                        .user(user.id)
                        .subject(&id.to_string())
                        .ip(ip)
                        .detail("remaining_passkeys", access.passkey_count.saturating_sub(1)),
                )
                .await?;
        }
        tx.commit().await?;
        anyhow::Ok(Some(deleted))
    };
    match revoked.await {
        Ok(None) => {
            state
                .security_audit()
                .emit(
                    SecurityEvent::failure(SecurityEventKind::CredentialRemovalBlocked)
                        .user(user.id)
                        .subject(&id.to_string())
                        .ip(refused_ip)
                        .detail("removing", "passkey")
                        .detail("reason", "second_factor_required"),
                )
                .await;
            crate::error::AppError::with_status(StatusCode::CONFLICT, second_factor::LAST_REQUIRED)
                .into_response()
        }
        Ok(Some(true)) => {
            account_proof::forget_recent_sign_in(&session).await;
            info!(user_id = %user.id, credential = %id, "passkey revoked");
            Json(serde_json::json!({ "success": true })).into_response()
        }
        Ok(Some(false)) => {
            crate::error::AppError::with_status(StatusCode::NOT_FOUND, "No such passkey.")
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to revoke credential");
            crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not remove the passkey.",
            )
            .into_response()
        }
    }
}

/// `POST /user/password/remove` — go passwordless (D-33).
///
/// The other half of the invariant, and the one with the real friction: a
/// password may only be dropped when a passkey **and** a non-password recovery
/// path both exist. There is deliberately no way to force it.
async fn remove_password(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    axum::Extension(client_ip): axum::Extension<crate::middleware::ClientIp>,
) -> Response {
    let user = match require_login_json(&state, &session).await {
        Ok(u) => u,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let ip = client_ip.0;

    if user.pass.is_empty() {
        return Json(serde_json::json!({
            "success": true,
            "message": "This account already has no password."
        }))
        .into_response();
    }

    let access = account_access(&state, &user).await;
    if let Err(blocked) = access.can_remove_password() {
        state
            .security_audit()
            .emit(
                SecurityEvent::failure(SecurityEventKind::CredentialRemovalBlocked)
                    .user(user.id)
                    .ip(ip)
                    .detail("removing", "password")
                    .detail("reason", blocked.as_str())
                    .detail("passkey_count", access.passkey_count)
                    .detail("recovery_paths", access.non_password_recovery_paths),
            )
            .await;
        return crate::error::AppError::with_status(StatusCode::CONFLICT, blocked.message())
            .into_response();
    }

    let acting = crate::routes::helpers::user_context_for(&state, &user).await;
    // `password.removed` commits with the change, or neither happens.
    let event = SecurityEvent::new(SecurityEventKind::PasswordRemoved)
        .user(user.id)
        .ip(ip)
        .detail("passkey_count", access.passkey_count)
        .detail("recovery_paths", access.non_password_recovery_paths);
    if let Err(e) = state.users().remove_password(user.id, &acting, event).await {
        tracing::error!(error = %e, "failed to remove password");
        return crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not remove the password.",
        )
        .into_response();
    }

    // An auth-state change, so the fixation defence fires here too.
    if let Err(e) = session.cycle_id().await {
        warn!(error = %e, "failed to cycle session after going passwordless");
    }
    account_proof::forget_recent_sign_in(&session).await;

    info!(user_id = %user.id, "account went passwordless");

    Json(serde_json::json!({ "success": true })).into_response()
}

/// The passkey of `credentials` its owner may not remove because a role
/// requires a second factor and it is the last one, if there is one.
async fn kept_for_a_role(
    state: &AppState,
    user: &crate::models::User,
    credentials: &[WebauthnCredential],
) -> anyhow::Result<Option<String>> {
    if credentials.is_empty() {
        return Ok(None);
    }
    let here = state.factors_here();
    let mut conn = state.db().acquire().await?;
    let Some(last) = second_factor::only_passkey(&mut conn, user.id, here).await? else {
        return Ok(None);
    };
    let kept = second_factor::last_required(&mut conn, user.id, here, Factor::Passkey(last));
    Ok(kept.await?.then(|| last.to_string()))
}

// ─── The SSR entry page ──────────────────────────────────────────────────────

/// `GET /user/passkeys` — the passkey management page.
///
/// The SSR half of "one ceremony, two entry pages": this renders the credential
/// list and ships the glue JS that calls the same JSON endpoints a pure-API
/// client would, rather than duplicating ceremony logic.
async fn passkeys_page(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let csrf_token = crate::form::csrf::generate_csrf_token(&session).await;

    let credentials = WebauthnCredential::list_for_user(state.db(), user.id)
        .await
        .unwrap_or_default();
    let active_rp_id = state.webauthn_settings().rp_id.clone();
    let views: Vec<CredentialView> = credentials
        .iter()
        .map(|c| CredentialView::new(c, &active_rp_id))
        .collect();

    let access = account_access(&state, &user).await;

    // A held session (B353) is shown how to register one and nothing else. If
    // its account needs none by now, or has one it did not use, the two factor
    // page says so.
    let held = match super::sign_in::hold(&state, &session, user.id).await {
        Ok(Hold::None) => false,
        Ok(Hold::Setup) => true,
        Ok(Hold::Over | Hold::SignInAgain) => {
            return axum::response::Redirect::to(&super::two_factor::url()).into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read a held session");
            return crate::routes::helpers::render_server_error(
                "Could not render the passkeys page.",
            );
        }
    };
    let here = state.factors_here();
    // A held visitor is not sent into a ceremony the browser refuses here.
    let available = state.webauthn().is_some() && (!held || here.rp_id.is_some());
    // The passkey a role keeps, so that the page says so before it is tried.
    let kept = match kept_for_a_role(&state, &user, &credentials).await {
        Ok(kept) => kept,
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read which passkey stays");
            None
        }
    };

    // The proof a registration asks for, shown before the button is pressed
    // (B674).
    let proofs = match account_proof::accepted_for(&state, user.id).await {
        Ok(proofs) => proofs.unwrap_or_default(),
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read what proves an account");
            return crate::routes::helpers::render_server_error(
                "Could not render the passkeys page.",
            );
        }
    };
    let proof_names: Vec<&str> = proofs.iter().map(|p| p.as_str()).collect();
    let recent = account_proof::signed_in_recently(&session).await;

    let mut context = tera::Context::new();
    context.insert("proofs", &proof_names);
    context.insert("signed_in_recently", &recent);
    context.insert("csrf_token", &csrf_token);
    context.insert("user", &user);
    context.insert("credentials", &views);
    context.insert("webauthn_available", &available);
    context.insert("held", &held);
    context.insert("passkey_address", &state.passkey_address());
    context.insert("kept_for_a_role", &kept);
    context.insert("has_password", &access.has_password);
    context.insert("recovery_paths", &access.non_password_recovery_paths);
    // Pre-computed so the template states the outcome rather than re-deriving
    // the invariant in Tera, where it could drift from the enforced rule.
    context.insert("can_go_passwordless", &access.can_remove_password().is_ok());
    context.insert(
        "passwordless_blocker",
        &access.can_remove_password().err().map(|b| b.message()),
    );
    crate::routes::helpers::inject_site_context(&state, &session, &mut context, "/user/passkeys")
        .await;

    match state.theme().tera().render("user/passkeys.html", &context) {
        Ok(html) => axum::response::Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the passkeys page");
            crate::routes::helpers::render_server_error("Could not render the passkeys page.")
        }
    }
}

/// The routes this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] = &[
    super::account::AccountRoute {
        path: "/user/passkeys",
        param: super::account::Param::Any,
        methods: || crate::routes::routing::get(passkeys_page),
    },
    super::account::AccountRoute {
        path: "/user/webauthn/register/start",
        param: super::account::Param::Any,
        methods: || post(register_start),
    },
    super::account::AccountRoute {
        path: "/user/webauthn/register/finish",
        param: super::account::Param::Any,
        methods: || post(register_finish),
    },
    super::account::AccountRoute {
        path: "/user/webauthn/proof/start",
        param: super::account::Param::Any,
        methods: || post(proof_start),
    },
    super::account::AccountRoute {
        path: "/user/webauthn/login/start",
        param: super::account::Param::Any,
        methods: || post(login_start),
    },
    super::account::AccountRoute {
        path: "/user/webauthn/login/finish",
        param: super::account::Param::Any,
        methods: || post(login_finish),
    },
    super::account::AccountRoute {
        path: "/user/passkeys/{id}/rename",
        param: super::account::Param::Any,
        methods: || post(rename_credential),
    },
    super::account::AccountRoute {
        path: "/user/passkeys/{id}/revoke",
        param: super::account::Param::Any,
        methods: || post(revoke_credential),
    },
    super::account::AccountRoute {
        path: "/user/password/remove",
        param: super::account::Param::Any,
        methods: || post(remove_password),
    },
];

/// After a sign in, tell a user who has passkeys of another RP ID (kept from
/// before a domain move) that they no longer work, once, with a link to the
/// passkeys page. Never deletes anything. A failure is logged and ignored: a
/// missing notice is not a reason to fail a sign in.
pub(crate) async fn notify_stale_passkeys(state: &AppState, session: &Session, user_id: Uuid) {
    let active = &state.webauthn_settings().rp_id;
    match WebauthnCredential::has_stale_for_user(state.db(), user_id, active).await {
        Ok(true) => {
            super::flash::set(
                session,
                super::flash::Level::Warning,
                crate::i18n::UiMessage::new(
                    "Some of your passkeys were made for the site's old domain and no longer \
                     work here.",
                )
                .link("/user/passkeys", "Add a new passkey"),
            )
            .await;
        }
        Ok(false) => {}
        Err(e) => warn!(error = %e, %user_id, "could not check for passkeys of another domain"),
    }
}

/// The reserved path a browser fetches for WebAuthn related origin requests.
pub const WELL_KNOWN_PATH: &str = "/.well-known/webauthn";

/// `GET /.well-known/webauthn`: the origins allowed to use this site's RP ID.
///
/// A browser on a related origin fetches `https://<rp id>/.well-known/webauthn`
/// and accepts the ceremony only when its page origin is listed. After a move
/// that is the old domain, so this answers on whatever host asks and never
/// consults the request's `Host`. 404 unless `WEBAUTHN_RELATED_ORIGINS` is set.
async fn well_known(State(state): State<AppState>) -> Response {
    match state.webauthn_settings().well_known_body() {
        Some(body) => (
            [
                (axum::http::header::CONTENT_TYPE, "application/json"),
                (axum::http::header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            body.to_owned(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The WebAuthn ceremony router.
pub fn router() -> Router<AppState> {
    super::account::serve(
        Router::new().route(WELL_KNOWN_PATH, axum::routing::get(well_known)),
        ACCOUNT_ROUTES,
    )
}
