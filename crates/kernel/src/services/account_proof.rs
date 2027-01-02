//! The proof that an account is its owner's, asked before a way into it is
//! added (B674): a passkey, an authenticator app, recovery codes, or a link to
//! an external provider.
//!
//! An open session is not that proof. Whoever sits at an unlocked laptop holds
//! one, and a passkey or an app they add would let them back in from then on.
//! So every such change asks, in the same attempt, for one of the proofs
//! [`accepted`] lists, and [`check`] holds what was given against it. Both are
//! the one place the rule is written; every route that adds a way in calls
//! them, and [`still_accepted`] asks again where the change is stored.
//!
//! Which proof, first match wins:
//!
//! | The account | Proof accepted |
//! |---|---|
//! | has a confirmed authenticator app | a current code or an unused recovery code |
//! | no app, a role requires a second factor, a passkey that works here | one of those passkeys |
//! | no app, a password | the password, or a passkey that works here |
//! | no app, no password, a passkey that works here | one of those passkeys |
//! | none of these | a sign in made in this session less than ten minutes ago |
//!
//! When the database or Redis cannot be read the answer is a refusal, never a
//! pass. A wrong password or code counts in the account's `password` rate
//! limit and in the lockout counters a sign in uses, the separate one for
//! codes included; a right one clears nothing. Each refusal is a security
//! event (`account.proof_refused`) with its reason and purpose, and never
//! holds what was typed.

use anyhow::Result;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use tower_sessions::Session;
use uuid::Uuid;
use webauthn_rs::prelude::PublicKeyCredential;

use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::models::webauthn_credential::{counter_regressed, encode_credential_id};
use crate::models::{Role, User, UserRecoveryCode, UserTotp, WebauthnCredential};
use crate::services::second_factor::{self, Checked, Here, Proof};
use crate::services::webauthn::{PendingProof, SESSION_WEBAUTHN_PROOF, ceremony_is_live};
use crate::state::AppState;

/// The session value that says when the session signed in, in Unix seconds.
/// Written by `routes::sign_in`, the one place a session is made.
pub const SESSION_SIGNED_IN_AT: &str = "signed_in_at";

/// How long a sign in stays recent enough to be the proof, in seconds.
pub const RECENT_SIGN_IN_SECS: i64 = 600;

/// One kind of proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofKind {
    /// A current code from the authenticator app, or an unused recovery code.
    Code,
    /// An assertion of one of the account's passkeys that work here.
    Passkey,
    /// The account's current password.
    Password,
    /// A sign in made in this session less than [`RECENT_SIGN_IN_SECS`] ago.
    RecentSignIn,
}

impl ProofKind {
    /// The word an API client and a security event read it as.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Passkey => "passkey",
            Self::Password => "password",
            Self::RecentSignIn => "recent_sign_in",
        }
    }
}

/// What a proof is asked for. A proof given for one is not one for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// Registering a passkey.
    AddPasskey,
    /// Setting up an authenticator app.
    SetUpApp,
    /// Making a new set of account recovery codes.
    RecoveryCodes,
    /// Linking an external provider's identity.
    LinkProvider,
}

impl Purpose {
    /// The word a security event records it under.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AddPasskey => "add_passkey",
            Self::SetUpApp => "set_up_app",
            Self::RecoveryCodes => "recovery_codes",
            Self::LinkProvider => "link_provider",
        }
    }
}

/// What of an account the rule reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    /// It has a confirmed authenticator app.
    pub app: bool,
    /// A role it holds where the request is requires a second factor.
    pub required: bool,
    /// It has a passkey that works where the request is.
    pub passkey: bool,
    /// It has a password.
    pub password: bool,
}

/// The proofs an account of `standing` may choose from: the table at the top
/// of this module, first match wins. Never empty.
pub fn accepted(standing: Standing) -> Vec<ProofKind> {
    let Standing {
        app,
        required,
        passkey,
        password,
    } = standing;
    if app {
        vec![ProofKind::Code]
    } else if required && passkey {
        vec![ProofKind::Passkey]
    } else if password && passkey {
        vec![ProofKind::Password, ProofKind::Passkey]
    } else if password {
        vec![ProofKind::Password]
    } else if passkey {
        vec![ProofKind::Passkey]
    } else {
        vec![ProofKind::RecentSignIn]
    }
}

/// What [`standing`] read of an account: how it stands, and what a proof given
/// now is checked against and recorded with.
#[derive(Debug, Clone)]
pub struct Read {
    /// How it stands.
    pub standing: Standing,
    /// The stored password hash, read in the same request as the rest: a
    /// typed password is checked against it, never against a copy of the
    /// account read earlier.
    pass: String,
    /// A digest of the password hash and of the confirmed app's secret.
    account: String,
    /// The ids of the passkeys that work here. Empty when an app decides.
    working: Vec<String>,
}

/// How `user_id` stands where the request is, read on `conn`. `None` when the
/// account is gone. A confirmed app decides the rule alone, so with one no
/// passkey and no role is read.
///
/// # Errors
///
/// When the database cannot be read: the caller refuses then.
pub async fn standing(
    conn: &mut PgConnection,
    user_id: Uuid,
    here: Here<'_>,
) -> Result<Option<Read>> {
    let pass: Option<String> = sqlx::query_scalar("SELECT pass FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(pass) = pass else {
        return Ok(None);
    };
    let app = UserTotp::find_confirmed(&mut *conn, user_id).await?;
    let account = account_digest(&pass, app.as_ref().map(|a| a.secret.as_slice()));
    let password = !pass.is_empty();
    if app.is_some() {
        let standing = Standing {
            app: true,
            required: false,
            passkey: false,
            password,
        };
        return Ok(Some(Read {
            standing,
            pass,
            account,
            working: Vec::new(),
        }));
    }
    let working: Vec<String> = match here.rp_id {
        Some(rp_id) => WebauthnCredential::list_for_user(&mut *conn, user_id)
            .await?
            .into_iter()
            .filter(|c| c.works_under(rp_id) && c.passkey().is_ok())
            .map(|c| c.credential_id)
            .collect(),
        None => Vec::new(),
    };
    let required =
        Role::second_factor_required(&mut *conn, user_id, here.tenant, here.can_set_up()).await?;
    let standing = Standing {
        app: false,
        required,
        passkey: !working.is_empty(),
        password,
    };
    Ok(Some(Read {
        standing,
        pass,
        account,
        working,
    }))
}

/// The proofs `user` may choose from where the request is.
///
/// # Errors
///
/// When the database cannot be read.
pub async fn accepted_for(state: &AppState, user_id: Uuid) -> Result<Option<Vec<ProofKind>>> {
    let mut conn = state.db().acquire().await?;
    Ok(standing(&mut conn, user_id, state.factors_here())
        .await?
        .map(|read| accepted(read.standing)))
}

/// A digest of the stored password hash and of the confirmed app's sealed
/// secret, so that a change made with a proof can be refused when the
/// password changed, or the app was replaced, after it was given.
fn account_digest(pass: &str, app: Option<&[u8]>) -> String {
    let mut digest = Sha256::new();
    digest.update(b"b674 account proof\0");
    digest.update(pass.as_bytes());
    digest.update(b"\0");
    if let Some(secret) = app {
        digest.update(secret);
    }
    hex::encode(digest.finalize())
}

/// Whether a sign in at `at` is recent at `now`. One in the future is not.
pub fn is_recent(at: Option<i64>, now: i64) -> bool {
    at.is_some_and(|at| (0..RECENT_SIGN_IN_SECS).contains(&(now - at)))
}

/// Whether this session signed in less than [`RECENT_SIGN_IN_SECS`] ago. A
/// session that never recorded when, from before B674, did not; nor one whose
/// store cannot be read.
pub async fn signed_in_recently(session: &Session) -> bool {
    let at = session
        .get::<i64>(SESSION_SIGNED_IN_AT)
        .await
        .ok()
        .flatten();
    is_recent(at, chrono::Utc::now().timestamp())
}

/// Make this session's sign in no longer recent, after it removed a password
/// or a passkey. An account left with neither takes a recent sign in as its
/// proof, and a session that took them away has not shown the account is its
/// owner's: it signs in again first.
pub async fn forget_recent_sign_in(session: &Session) {
    if let Err(e) = session.remove::<i64>(SESSION_SIGNED_IN_AT).await {
        tracing::warn!(error = %e, "failed to forget when a session signed in");
    }
}

/// What proved, and of which password, app and passkey: kept with a change
/// that is finished in a later request, which [`still_accepted`] reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Proven {
    /// What was given.
    pub kind: ProofKind,
    /// A digest of the password hash and of the app's secret when it was
    /// given.
    account: String,
    /// The passkey that was asserted, for a passkey proof: the change is
    /// refused when that passkey is gone by the time it is stored.
    #[serde(default)]
    credential: Option<String>,
}

/// What was given as the proof. Every value is taken out of the request
/// before anything else reads it, and none is logged or recorded.
#[derive(Default)]
pub struct Given {
    /// The current password, as typed.
    pub password: String,
    /// A code from the app or a recovery code, as typed.
    pub code: String,
    /// An assertion of one of the account's passkeys.
    pub passkey: Option<PublicKeyCredential>,
}

impl std::fmt::Debug for Given {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Given(..)")
    }
}

impl Given {
    /// Which kind of proof this is, if any. One request gives one: a code
    /// before a password before a passkey.
    pub fn kind(&self) -> Option<ProofKind> {
        if !self.code.trim().is_empty() {
            Some(ProofKind::Code)
        } else if !self.password.is_empty() {
            Some(ProofKind::Password)
        } else if self.passkey.is_some() {
            Some(ProofKind::Passkey)
        } else {
            None
        }
    }
}

/// Why a proof was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// None was given, or one of a kind the account may not give.
    Required,
    /// The account's proof is a recent sign in, and this one is not.
    SignInAgain,
    /// The proof was of the right kind and wrong: a wrong password or code, a
    /// code used before, an assertion that does not verify.
    Wrong(ProofKind),
    /// The account is locked after too many wrong attempts. The message.
    Locked(String),
    /// The account's `password` limit is reached: retry after these seconds.
    Limited(u64),
    /// This server cannot check the account's proof: no `ENCRYPTION_KEY` that
    /// opens its app, or no passkeys here.
    Unavailable,
    /// The database or Redis could not be read.
    Failed,
}

/// A refused proof, and the proofs the account may give.
#[derive(Debug, Clone)]
pub struct Refusal {
    /// Why.
    pub why: Why,
    /// What the account may give instead.
    pub proofs: Vec<ProofKind>,
}

impl Refusal {
    fn new(why: Why, proofs: &[ProofKind]) -> Self {
        Self {
            why,
            proofs: proofs.to_vec(),
        }
    }

    /// The reason a security event records.
    pub fn reason(&self) -> &'static str {
        match &self.why {
            Why::Required => "proof_required",
            Why::SignInAgain => "sign_in_too_old",
            Why::Wrong(ProofKind::Code) => "wrong_code",
            Why::Wrong(ProofKind::Password) => "wrong_password",
            Why::Wrong(_) => "passkey_not_accepted",
            Why::Locked(_) => "locked",
            Why::Limited(_) => "rate_limited",
            Why::Unavailable => "unavailable",
            Why::Failed => "internal_error",
        }
    }

    /// The stable `code` an API client acts on.
    pub fn code(&self) -> &'static str {
        match &self.why {
            Why::Required => "proof_required",
            Why::SignInAgain => "sign_in_again",
            Why::Wrong(_) => "proof_wrong",
            Why::Locked(_) => "proof_locked",
            Why::Limited(_) => "rate_limited",
            Why::Unavailable => "service_unavailable",
            Why::Failed => "internal_error",
        }
    }

    /// The input a person types the proof into, when the refusal is about
    /// one: where a page shows it.
    pub fn field(&self) -> Option<&'static str> {
        match &self.why {
            Why::Wrong(ProofKind::Password) => Some("current_password"),
            Why::Wrong(ProofKind::Code) => Some("code"),
            Why::Locked(_) | Why::Limited(_) | Why::Required => match self.proofs.first() {
                Some(ProofKind::Password) => Some("current_password"),
                Some(ProofKind::Code) => Some("code"),
                _ => None,
            },
            _ => None,
        }
    }

    /// What the person is told, in the language of the request.
    pub fn message(&self) -> String {
        let text = |s: &str| crate::i18n::text(s, &[]);
        match &self.why {
            Why::Required => required_message(&self.proofs),
            Why::SignInAgain => sign_in_again_message(),
            Why::Wrong(ProofKind::Password) => text("Current password is incorrect."),
            Why::Wrong(ProofKind::Code) => text(
                "That code is not correct, or it was already used. Wait for the next code in \
                 your app and try again.",
            ),
            Why::Wrong(_) => text("That passkey was not accepted. Try again."),
            Why::Locked(message) => text(message),
            Why::Limited(_) => text("Too many attempts. Wait a few minutes and try again."),
            Why::Unavailable => text(
                "This site cannot check your account's proof at the moment. Contact the site's \
                 administrator.",
            ),
            Why::Failed => text("Something went wrong. Try again."),
        }
    }

    /// The HTTP status of the JSON answer.
    pub fn status(&self) -> StatusCode {
        match &self.why {
            Why::Required | Why::SignInAgain | Why::Wrong(_) | Why::Locked(_) => {
                StatusCode::FORBIDDEN
            }
            Why::Limited(_) => StatusCode::TOO_MANY_REQUESTS,
            Why::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Why::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The JSON answer: the kernel's error shape, with the proofs the account
    /// may give (`proofs`) and the input the refusal is about (`field`).
    pub fn into_json(self) -> Response {
        if let Why::Limited(retry) = self.why {
            return crate::middleware::rate_limit_response(retry);
        }
        let status = self.status();
        let body = crate::error::AppError::action_required(self.code(), self.message()).body();
        let mut value = serde_json::to_value(&body).unwrap_or_default();
        if let Some(map) = value.as_object_mut() {
            let proofs: Vec<&str> = self.proofs.iter().map(|p| p.as_str()).collect();
            map.insert("proofs".into(), serde_json::json!(proofs));
            if let Some(field) = self.field() {
                map.insert("field".into(), serde_json::json!(field));
            }
        }
        (status, Json(value)).into_response()
    }
}

/// What an account whose proofs are `proofs` is asked for.
pub fn required_message(proofs: &[ProofKind]) -> String {
    let text = |s: &str| crate::i18n::text(s, &[]);
    match proofs {
        [ProofKind::Code] => text(
            "Enter a code from your authenticator app, or a recovery code, to confirm that this \
             is your account.",
        ),
        [ProofKind::Password] => text("Current password is required."),
        [ProofKind::Password, ProofKind::Passkey] => text(
            "Enter your current password, or confirm with one of your passkeys, to show that \
             this is your account.",
        ),
        [ProofKind::Passkey] => {
            text("Confirm with one of your passkeys to show that this is your account.")
        }
        _ => sign_in_again_message(),
    }
}

/// What a person whose sign in is too old to be the proof is told.
pub fn sign_in_again_message() -> String {
    crate::i18n::text(
        "To confirm that this is your account, sign out, sign in again, and come back here \
         within 10 minutes.",
        &[],
    )
}

/// The request a proof comes with.
#[derive(Clone, Copy)]
pub struct Asking<'a> {
    /// The session it came with.
    pub session: &'a Session,
    /// What it is for.
    pub purpose: Purpose,
    /// The client's address.
    pub ip: &'a str,
}

/// Hold `given` against the proofs `user` may give where the request is. A
/// code is spent when it is right; a refusal is a security event.
///
/// # Errors
///
/// The [`Refusal`], with what the account may give instead.
pub async fn check(
    state: &AppState,
    user: &User,
    asking: Asking<'_>,
    given: Given,
) -> Result<Proven, Refusal> {
    let given_kind = given.kind();
    let checked = check_inner(state, user, asking, given).await;
    if let Err(refused) = &checked {
        record_refusal(state, user.id, asking, given_kind, refused).await;
    }
    checked
}

/// Record `refused` as the security event `account.proof_refused`, with its
/// reason, the purpose and the kind of proof given, and never what was typed.
pub async fn record_refusal(
    state: &AppState,
    user_id: Uuid,
    asking: Asking<'_>,
    given: Option<ProofKind>,
    refused: &Refusal,
) {
    let event = SecurityEvent::failure(SecurityEventKind::AccountProofRefused)
        .user(user_id)
        .ip(asking.ip)
        .detail("reason", refused.reason())
        .detail("purpose", asking.purpose.as_str())
        .detail("proof", given.map_or("none", ProofKind::as_str));
    state.security_audit().emit(event).await;
    tracing::info!(
        user_id = %user_id,
        purpose = asking.purpose.as_str(),
        reason = refused.reason(),
        "refused a proof that the account is its owner's"
    );
}

async fn check_inner(
    state: &AppState,
    user: &User,
    asking: Asking<'_>,
    given: Given,
) -> Result<Proven, Refusal> {
    let failed = |e: anyhow::Error| {
        tracing::error!(error = %e, user_id = %user.id, "failed to read what proves an account");
        Refusal::new(Why::Failed, &[])
    };
    let here = state.factors_here();
    let mut conn = state.db().acquire().await.map_err(|e| failed(e.into()))?;
    let Some(read) = standing(&mut conn, user.id, here).await.map_err(failed)? else {
        return Err(Refusal::new(Why::Failed, &[]));
    };
    drop(conn);
    let proofs = accepted(read.standing);
    let refuse = |why| Refusal::new(why, &proofs);
    let proven = |kind, credential| Proven {
        kind,
        account: read.account.clone(),
        credential,
    };
    let Some(kind) = given.kind() else {
        if proofs == [ProofKind::RecentSignIn] {
            return if signed_in_recently(asking.session).await {
                Ok(proven(ProofKind::RecentSignIn, None))
            } else {
                Err(refuse(Why::SignInAgain))
            };
        }
        return Err(refuse(required(state, user, &proofs).await));
    };
    if !proofs.contains(&kind) {
        return Err(refuse(required(state, user, &proofs).await));
    }
    let mut asserted = None;
    match kind {
        ProofKind::Password => check_password(state, user, asking, &read.pass, &given.password)
            .await
            .map_err(refuse)?,
        ProofKind::Code => check_code(state, user, asking, given.code.trim())
            .await
            .map_err(refuse)?,
        ProofKind::Passkey => {
            let Some(credential) = given.passkey else {
                return Err(refuse(Why::Required));
            };
            let id = check_passkey(state, user, asking, &credential)
                .await
                .map_err(refuse)?;
            asserted = Some(id);
        }
        ProofKind::RecentSignIn => return Err(refuse(Why::Required)),
    }
    Ok(proven(kind, asserted))
}

/// Why a request without the proof the account gives is refused. Where that
/// proof is typed, the request counts in the account's `password` limit as a
/// wrong one would: a missing password is a guess too.
async fn required(state: &AppState, user: &User, proofs: &[ProofKind]) -> Why {
    let typed = proofs
        .iter()
        .any(|p| matches!(p, ProofKind::Password | ProofKind::Code));
    if typed && let Err(why) = count_attempt(state, user).await {
        return why;
    }
    Why::Required
}

/// Count one typed password or code in the account's `password` limit, which
/// refuses when its counter cannot be read.
async fn count_attempt(state: &AppState, user: &User) -> Result<(), Why> {
    state
        .rate_limiter()
        .check_closed("password", &user.id.to_string())
        .await
        .map_err(Why::Limited)
}

/// Refuse when any of `names` is locked from `ip`, or when that cannot be read.
async fn refused_by_lock(state: &AppState, names: &[&str], ip: &str) -> Result<(), Why> {
    for name in names {
        let remaining = state
            .lockout()
            .get_lockout_remaining(name, ip)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "failed to read the lockout");
                Why::Failed
            })?;
        if let Some(secs) = remaining {
            let minutes = (secs / 60 + 1).to_string();
            return Err(Why::Locked(crate::i18n::text(
                "Account temporarily locked. Try again in {minutes} minutes.",
                &[("minutes", &minutes)],
            )));
        }
    }
    Ok(())
}

/// Count a wrong attempt under each of `names`, as a sign in does.
async fn count_failure(state: &AppState, names: &[&str], ip: &str, kind: ProofKind) -> Why {
    let mut locked = false;
    for name in names {
        match state.lockout().record_failed_attempt(name, ip).await {
            Ok((now_locked, _)) => locked |= now_locked,
            Err(e) => {
                tracing::error!(error = %e, "failed to count a wrong proof");
                return Why::Failed;
            }
        }
    }
    if locked {
        Why::Locked(crate::i18n::text(
            "Account temporarily locked due to too many failed attempts.",
            &[],
        ))
    } else {
        Why::Wrong(kind)
    }
}

/// Check `typed` against `pass`, the hash [`standing`] read, and not against
/// `user.pass`: the account the request loaded may be a copy from before a
/// password change, and the hash checked must be the one whose digest the
/// proof records.
async fn check_password(
    state: &AppState,
    user: &User,
    asking: Asking<'_>,
    pass: &str,
    typed: &str,
) -> Result<(), Why> {
    count_attempt(state, user).await?;
    let names = [user.name.as_str()];
    refused_by_lock(state, &names, asking.ip).await?;
    if User::verify_against_hash(pass, typed) {
        return Ok(());
    }
    Err(count_failure(state, &names, asking.ip, ProofKind::Password).await)
}

async fn check_code(
    state: &AppState,
    user: &User,
    asking: Asking<'_>,
    typed: &str,
) -> Result<(), Why> {
    let Some(secret_box) = state.secret_box() else {
        tracing::error!(
            user_id = %user.id,
            "an account has a second factor and this server has no ENCRYPTION_KEY to check it with"
        );
        return Err(Why::Unavailable);
    };
    count_attempt(state, user).await?;
    let code_name = crate::lockout::code_name(user.id);
    let names = [user.name.as_str(), code_name.as_str()];
    refused_by_lock(state, &names, asking.ip).await?;
    let failed = |e: anyhow::Error| {
        tracing::error!(error = %e, user_id = %user.id, "failed to check a code");
        Why::Failed
    };
    // Checked and spent under the account's lock, so that of two requests
    // with one code one is refused.
    let proved = async {
        let mut tx = state.db().begin().await?;
        second_factor::lock_account(&mut tx, user.id).await?;
        let checked = second_factor::prove(&mut tx, secret_box, user.id, typed).await?;
        if checked == Checked::Proved(Proof::RecoveryCode) {
            let left = UserRecoveryCode::count_unused(&mut *tx, user.id).await?;
            let event = SecurityEvent::new(SecurityEventKind::TotpRecoveryCodeUsed)
                .user(user.id)
                .ip(asking.ip)
                .detail("codes_left", left)
                .detail("purpose", asking.purpose.as_str());
            state.security_audit().record_in(&mut tx, event).await?;
        }
        if matches!(checked, Checked::Proved(_)) {
            tx.commit().await?;
        }
        anyhow::Ok(checked)
    };
    match proved.await.map_err(failed)? {
        Checked::Proved(_) => Ok(()),
        Checked::WrongCode | Checked::NoFactor => {
            Err(count_failure(state, &names, asking.ip, ProofKind::Code).await)
        }
        Checked::KeyMismatch => Err(Why::Unavailable),
    }
}

async fn check_passkey(
    state: &AppState,
    user: &User,
    asking: Asking<'_>,
    credential: &PublicKeyCredential,
) -> Result<String, Why> {
    let wrong = Why::Wrong(ProofKind::Passkey);
    // Single use: taken before it is looked at, so a replay has nothing to
    // verify against.
    let pending: Option<PendingProof> = asking
        .session
        .remove(SESSION_WEBAUTHN_PROOF)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "failed to read a passkey proof ceremony");
            Why::Failed
        })?;
    let Some(pending) = pending else {
        return Err(wrong);
    };
    let here = state.factors_here();
    let live = ceremony_is_live(pending.expires_at, chrono::Utc::now().timestamp());
    if pending.user_id != user.id
        || pending.purpose != asking.purpose
        || !live
        || here.rp_id != Some(pending.rp_id.as_str())
    {
        tracing::warn!(user_id = %user.id, "a passkey proof ceremony was not this one's");
        return Err(wrong);
    }
    let Some(webauthn) = state.webauthn() else {
        return Err(Why::Unavailable);
    };
    // Two requests that loaded the session before either saved it both hold
    // the ceremony: the first to claim it in Redis is the one it proves.
    if !claim_ceremony(state, &pending.nonce).await? {
        tracing::warn!(user_id = %user.id, "a passkey proof ceremony was used twice");
        return Err(wrong);
    }
    let asserted_id = encode_credential_id(credential.raw_id.as_ref());
    let stored = WebauthnCredential::find_by_credential_id(state.db(), &asserted_id)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "failed to read a passkey");
            Why::Failed
        })?
        .filter(|c| c.user_id == user.id && c.works_under(&pending.rp_id));
    let Some(stored) = stored else {
        return Err(wrong);
    };
    let result = match webauthn.finish_passkey_authentication(credential, &pending.state) {
        Ok(result) => result,
        Err(e) => {
            let regressed = matches!(
                e,
                webauthn_rs::prelude::WebauthnError::CredentialPossibleCompromise
            );
            tracing::warn!(error = %e, user_id = %user.id, "a passkey proof did not verify");
            if regressed {
                flag_regression(state, &stored, &asserted_id, asking.ip, None).await;
            }
            return Err(wrong);
        }
    };
    // The same rule as at sign in, in the kernel's terms too.
    if counter_regressed(stored.sign_count, i64::from(result.counter())) {
        flag_regression(
            state,
            &stored,
            &asserted_id,
            asking.ip,
            Some(result.counter()),
        )
        .await;
        return Err(wrong);
    }
    if let Err(e) = stored.record_authentication(state.db(), &result).await {
        tracing::error!(error = %e, "failed to record a passkey proof");
    }
    Ok(asserted_id)
}

/// Take the passkey proof ceremony `nonce` for this request, once for its
/// whole life: `false` when another request took it. A ceremony with no nonce
/// is none this server made.
async fn claim_ceremony(state: &AppState, nonce: &str) -> Result<bool, Why> {
    use crate::redis_conn::BoundedRedis;
    if nonce.is_empty() {
        return Ok(false);
    }
    let claimed = async {
        let mut conn = state.redis().bounded_connection().await?;
        let set: Option<String> = redis::cmd("SET")
            .arg(format!("account_proof:ceremony:{nonce}"))
            .arg("1")
            .arg("NX")
            .arg("EX")
            .arg(crate::services::webauthn::CEREMONY_TTL_SECS)
            .query_async(&mut conn)
            .await?;
        anyhow::Ok(set.is_some())
    };
    claimed.await.map_err(|e| {
        tracing::error!(error = %e, "failed to claim a passkey proof ceremony");
        Why::Failed
    })
}

/// Flag a passkey whose signature counter went back, and say so, as a sign in
/// does: never revoked.
async fn flag_regression(
    state: &AppState,
    stored: &WebauthnCredential,
    asserted_id: &str,
    ip: &str,
    presented: Option<u32>,
) {
    if let Err(e) = stored
        .flag(
            state.db(),
            "signature counter regressed (possible cloned authenticator)",
        )
        .await
    {
        tracing::error!(error = %e, "failed to flag credential after counter regression");
    }
    let mut event = SecurityEvent::failure(SecurityEventKind::PasskeyCounterRegression)
        .user(stored.user_id)
        .subject(asserted_id)
        .ip(ip)
        .detail("stored_sign_count", stored.sign_count)
        .detail("disposition", "rejected_and_flagged_not_revoked");
    if let Some(presented) = presented {
        event = event.detail("presented_sign_count", presented);
    }
    state.security_audit().emit(event).await;
}

/// Whether `proven`, given earlier for a change to `user_id` that is stored
/// now, would be accepted now: the account still takes that kind of proof (no
/// app was turned on, no role began to require a factor), its password and
/// its app are the ones it had, and the passkey that proved it is still one
/// that works here. On the transaction that holds
/// `second_factor::lock_account`, where the change is stored.
///
/// # Errors
///
/// When the database cannot be read; the caller refuses then.
pub async fn still_accepted(
    conn: &mut PgConnection,
    user_id: Uuid,
    here: Here<'_>,
    session: &Session,
    proven: &Proven,
) -> Result<bool> {
    let Some(read) = standing(conn, user_id, here).await? else {
        return Ok(false);
    };
    if read.account != proven.account || !accepted(read.standing).contains(&proven.kind) {
        return Ok(false);
    }
    if proven.kind == ProofKind::Passkey
        && !proven
            .credential
            .as_ref()
            .is_some_and(|id| read.working.contains(id))
    {
        return Ok(false);
    }
    Ok(proven.kind != ProofKind::RecentSignIn || signed_in_recently(session).await)
}

/// The proof in the JSON body of a request that adds a way in: one of
/// `current_password`, `code` or `passkey` (what `navigator.credentials.get()`
/// returned for the challenge of `/user/webauthn/proof/start`).
#[derive(Deserialize, Default)]
struct ProofBody {
    #[serde(default)]
    current_password: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    passkey: Option<PublicKeyCredential>,
}

/// A JSON body that holds no proof this site reads: answered 400.
#[derive(Debug)]
pub struct UnreadableBody;

impl IntoResponse for UnreadableBody {
    fn into_response(self) -> Response {
        crate::error::AppError::bad_request(crate::i18n::text(
            "The request is not one this site understands.",
            &[],
        ))
        .into_response()
    }
}

/// Read the proof of a JSON body. An empty body gives none.
///
/// # Errors
///
/// [`UnreadableBody`] when the body is not such JSON.
pub fn given_in_json(bytes: &[u8]) -> Result<Given, UnreadableBody> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Given::default());
    }
    let body: ProofBody = serde_json::from_slice(bytes).map_err(|_| UnreadableBody)?;
    Ok(Given {
        password: body.current_password.unwrap_or_default(),
        code: body.code.unwrap_or_default(),
        passkey: body.passkey,
    })
}

/// The name of the input a form's passkey assertion is posted in, as JSON.
pub const PASSKEY_FIELD: &str = "passkey_proof";
/// The name of a form's password input.
pub const PASSWORD_FIELD: &str = "current_password";
/// The name of a form's code input.
pub const CODE_FIELD: &str = "code";

/// Take every value of `field` out of a submission, so that no form tap, form
/// state or log reads it. Returns the first that is not empty.
fn take_field(posted: &mut crate::content::submission::PostedForm, field: &str) -> String {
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

/// Take the proof out of a form submission, before anything else reads it.
/// An assertion that is not JSON is no assertion.
pub fn take_given(posted: &mut crate::content::submission::PostedForm) -> Given {
    let password = take_field(posted, PASSWORD_FIELD);
    let code = take_field(posted, CODE_FIELD);
    let passkey = take_field(posted, PASSKEY_FIELD);
    Given {
        password,
        code: code.trim().to_string(),
        passkey: serde_json::from_str(&passkey).ok(),
    }
}

/// Add to `form` the inputs an account whose proofs are `proofs` types its
/// proof into, and what tells the page's script (`static/js/account-proof.js`)
/// to ask for a passkey for `purpose`: before the form is sent when a passkey
/// is the only proof, or when the password is left empty.
pub fn form_fields(
    mut form: crate::form::Form,
    proofs: &[ProofKind],
    purpose: Purpose,
    recent: bool,
) -> crate::form::Form {
    use crate::form::FormElement;
    let passkey = proofs.contains(&ProofKind::Passkey);
    if proofs.contains(&ProofKind::Code) {
        form = form.element(
            CODE_FIELD,
            FormElement::input("text")
                .title("Code from your app, or a recovery code")
                .required()
                .attribute("autocomplete", "one-time-code")
                .attribute("autocapitalize", "none")
                .attribute("spellcheck", "false")
                .weight(0),
        );
    }
    if proofs.contains(&ProofKind::Password) {
        let mut password = FormElement::password()
            .title("Current password")
            .attribute("autocomplete", "current-password")
            .weight(0);
        if passkey {
            password = password.description(
                "Or leave it empty, and your device asks for one of your passkeys first.",
            );
        } else {
            password = password.required();
        }
        form = form.element(PASSWORD_FIELD, password);
    }
    if passkey {
        form = form
            .attribute("data-passkey-proof", purpose.as_str())
            .attribute(
                "data-passkey-only",
                if proofs.contains(&ProofKind::Password) {
                    "false"
                } else {
                    "true"
                },
            );
        if !proofs.contains(&ProofKind::Password) {
            form = form.element(
                "proof_note",
                FormElement::markup(format!(
                    "<p class=\"form-item__description\">{}</p>",
                    crate::i18n::html(
                        "Your device asks for one of your existing passkeys first.",
                        &[],
                    )
                ))
                .weight(1),
            );
        }
    }
    if proofs == [ProofKind::RecentSignIn] && !recent {
        form = form.element(
            "proof_note",
            FormElement::markup(format!(
                "<p class=\"notice notice--warn\" role=\"status\">{}</p>",
                tera::escape_html(&sign_in_again_message())
            ))
            .weight(1),
        );
    }
    form
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(app: bool, required: bool, passkey: bool, password: bool) -> Standing {
        Standing {
            app,
            required,
            passkey,
            password,
        }
    }

    #[test]
    fn the_first_row_that_matches_decides() {
        use ProofKind::*;
        // An app: its code, whatever else the account has.
        for (required, passkey, password) in [
            (false, false, false),
            (true, true, true),
            (false, true, true),
            (true, false, false),
        ] {
            assert_eq!(
                accepted(standing(true, required, passkey, password)),
                [Code]
            );
        }
        // A role that requires a factor, and a passkey: the passkey alone.
        assert_eq!(accepted(standing(false, true, true, true)), [Passkey]);
        assert_eq!(accepted(standing(false, true, true, false)), [Passkey]);
        // A password: it, or a passkey.
        assert_eq!(
            accepted(standing(false, false, true, true)),
            [Password, Passkey]
        );
        assert_eq!(accepted(standing(false, false, false, true)), [Password]);
        assert_eq!(accepted(standing(false, true, false, true)), [Password]);
        // A passkey alone.
        assert_eq!(accepted(standing(false, false, true, false)), [Passkey]);
        // Nothing: a recent sign in.
        assert_eq!(
            accepted(standing(false, false, false, false)),
            [RecentSignIn]
        );
        assert_eq!(
            accepted(standing(false, true, false, false)),
            [RecentSignIn]
        );
    }

    #[test]
    fn a_sign_in_is_recent_for_ten_minutes_and_never_from_the_future() {
        let now = 1_000_000;
        assert!(is_recent(Some(now), now));
        assert!(is_recent(Some(now - RECENT_SIGN_IN_SECS + 1), now));
        assert!(!is_recent(Some(now - RECENT_SIGN_IN_SECS), now));
        assert!(!is_recent(Some(now + 1), now));
        assert!(!is_recent(None, now));
    }

    #[test]
    fn one_request_gives_one_kind_of_proof() {
        let mut given = Given::default();
        assert_eq!(given.kind(), None);
        given.password = "p".into();
        assert_eq!(given.kind(), Some(ProofKind::Password));
        given.code = " 123 ".into();
        assert_eq!(given.kind(), Some(ProofKind::Code));
        given.code = "  ".into();
        assert_eq!(given.kind(), Some(ProofKind::Password));
        assert_eq!(format!("{given:?}"), "Given(..)");
    }

    #[test]
    fn the_ceremony_key_is_no_other_ceremonys() {
        use crate::services::webauthn::{SESSION_WEBAUTHN_AUTH, SESSION_WEBAUTHN_REG};
        for other in [
            SESSION_WEBAUTHN_AUTH,
            SESSION_WEBAUTHN_REG,
            crate::routes::user_delete::SESSION_DELETE_CEREMONY,
        ] {
            assert_ne!(SESSION_WEBAUTHN_PROOF, other);
        }
    }
}
