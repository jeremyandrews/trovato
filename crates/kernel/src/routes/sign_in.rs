//! The one place that signs somebody in (B352).
//!
//! Every way to sign in (password, JSON, external, account recovery, passkey)
//! proves who is there in its own route and then comes here. `decide` says
//! what the account still owes, and it is the only place that does: an account
//! with a confirmed second factor gets a `Waiting` marker and no session.
//! `check_code` holds a code against the factor. `sign_in` makes the
//! session, and takes a `Cleared`, which nothing outside this module can
//! make but through `decide`, `check_code` or `Cleared::by_passkey` (a
//! passkey is a second factor itself). So a new way to sign in cannot leave
//! the code out: it has nothing to hand to `sign_in`.
//!
//! `decide` also reads whether a role the account holds requires a second
//! factor (B353). An account without an app that has a passkey for this address
//! is refused, because it signs in with that. One with neither gets a session
//! that is held: `sign_in` flags it, and `middleware::required_action` opens
//! nothing to it but the pages that set a factor up. `release` takes the flag
//! off once the account has one.
//!
//! The marker is kept in the visitor's session (`wait`) under a new session
//! id, which identifies nobody. It lives five minutes, on one site, and holds
//! a digest of the account's password hash and sealed factor, so a password
//! change, a removed or replaced factor and an administrator's reset all end
//! it. It ends too when another sign in starts (`forget`), at sign out, and
//! when it is used.
//!
//! A wrong code counts toward the account's lockout and in its `password` rate
//! limit. Failed attempts are cleared, the login recorded (which runs
//! `tap_user_login`) and `auth.login_succeeded` sent only once the session
//! exists.

use crate::routes::routing::{Erase as _, get};
use axum::Router;
use axum::extract::{Form as Posted, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tower_sessions::Session;
use tracing::info;
use uuid::Uuid;

use super::auth::{
    self, LoginError, SESSION_ACTIVE_STAGE, SESSION_LOGIN_NOTICE, SESSION_REMEMBER_ME,
    SESSION_TENANT_ID, SESSION_USER_ID,
};
use super::two_factor::{self, never_stored, take_code};
use crate::audit::{SecurityEvent, SecurityEventKind};
use crate::content::submission::PostedForm;
use crate::form::{Form, FormElement, ValidationError};
use crate::middleware::ClientIp;
use crate::middleware::language::SESSION_ACTIVE_LANGUAGE;
use crate::models::{User, UserRecoveryCode, UserTotp};
use crate::redis_conn::BoundedRedis;
use crate::services::second_factor::{self, Checked, Owed, Proof};
use crate::state::AppState;
use crate::tenant_scope::write_tenant;

/// The page that asks for the code.
pub(crate) const VERIFY_PATH: &str = "/user/login/verify";
const VERIFY_FORM: &str = "user_login_verify";

/// Session key of the sign in that waits for its code.
const SESSION_PENDING: &str = "pending_sign_in";

/// How long a sign in waits for its code, in seconds.
const WAIT_SECS: i64 = 300;

/// How somebody proved who they are, before any code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum By {
    /// The account's password, on the form or as JSON.
    Password,
    /// An external provider.
    External,
    /// Account recovery, which has just set a new password.
    Recovery,
    /// A passkey.
    Passkey,
}

impl By {
    fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::External => "external",
            Self::Recovery => "recovery",
            Self::Passkey => "passkey",
        }
    }

    /// The `method` a security event names, with what proved the factor.
    fn method(self, second: Option<Proof>) -> String {
        match second {
            Some(proof) => format!("{}+{}", self.as_str(), proof.as_str()),
            None => self.as_str().to_string(),
        }
    }
}

/// What a sign in asked for, kept while it waits for a code.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Asked {
    /// How the visitor proved who they are.
    pub by: By,
    /// What was typed to name the account, which the lockout counts by. The
    /// account's name where nothing was typed.
    pub typed: String,
    /// Whether to remember the browser.
    pub remember_me: bool,
    /// Whether the password just used is past the site's maximum age.
    pub password_expired: bool,
    /// Where to go afterwards. Checked with `auth::is_safe_destination` by
    /// whoever read it from a request, and again before it is used.
    pub destination: Option<String>,
}

impl Asked {
    /// A sign in as `user` that asked for nothing.
    pub(crate) fn plain(by: By, user: &User) -> Self {
        Self {
            by,
            typed: user.name.clone(),
            remember_me: false,
            password_expired: false,
            destination: None,
        }
    }

    fn destination(&self) -> Option<&str> {
        self.destination
            .as_deref()
            .filter(|d| auth::is_safe_destination(d))
    }
}

/// Who is asking: the vetted client address and the browser's name.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Client<'a> {
    pub ip: &'a str,
    pub user_agent: &'a str,
}

/// Leave to make a session for one account. Its fields are private, so this
/// module alone decides who gets one.
pub(crate) struct Cleared {
    user: User,
    asked: Asked,
    second: Option<Proof>,
    /// The passkey that proved it, for the security event.
    passkey: Option<String>,
    /// A role requires a second factor and the account has none: the session
    /// reaches the pages that set one up and nothing else.
    held: bool,
}

impl Cleared {
    /// For an account whose passkey `credential` was just verified. A passkey
    /// is a second factor, so no code follows.
    pub(crate) fn by_passkey(user: User, credential: String) -> Self {
        Self {
            asked: Asked::plain(By::Passkey, &user),
            user,
            second: None,
            passkey: Some(credential),
            held: false,
        }
    }

    /// Whether the session this makes is held until the account has a second
    /// factor.
    pub(crate) fn is_held(&self) -> bool {
        self.held
    }
}

/// A sign in that waits for its code.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Waiting {
    /// Names this one sign in, so it makes one session at most.
    nonce: Uuid,
    user: Uuid,
    tenant: Uuid,
    started: i64,
    /// [`account_digest`] when it started.
    account: String,
    #[serde(flatten)]
    asked: Asked,
}

impl Waiting {
    fn is_live(&self, now: i64) -> bool {
        (0..WAIT_SECS).contains(&(now - self.started)) && self.tenant == write_tenant()
    }
}

/// What [`decide`] says.
pub(crate) enum Decision {
    /// Nothing more is owed.
    Cleared(Box<Cleared>),
    /// The account has a second factor: ask for a code.
    CodeNeeded(Waiting),
}

/// The session that was made.
pub(crate) struct SignedIn {
    /// Where to send the visitor.
    pub destination: String,
    /// The destination of the external sign in this one linked, if it did.
    pub linked: Option<String>,
    /// Whether the visitor has a second factor to set up next.
    pub held: bool,
}

/// What of the account a waiting sign in depends on, as a digest: its password
/// and its factor.
fn account_digest(user: &User, factor: &UserTotp) -> String {
    let mut digest = Sha256::new();
    digest.update(user.pass.as_bytes());
    digest.update([0]);
    digest.update(&factor.secret);
    hex::encode(digest.finalize())
}

/// What `user`, who has just proved who they are, still owes. THE one decision
/// at sign in: every route asks it, and nothing else makes a [`Cleared`]
/// without a code.
///
/// `user` must be the row as it is stored now.
///
/// # Errors
///
/// [`LoginError::PasskeyOnly`] when a role requires a second factor and the
/// one the account has is a passkey. [`LoginError::Unavailable`] when the account has a factor this server
/// cannot check; never a pass, and the log says why. [`LoginError::Internal`]
/// when the database cannot say whether it has one, or whether a role requires
/// one.
pub(crate) async fn decide(
    state: &AppState,
    user: User,
    asked: Asked,
    client: Client<'_>,
) -> Result<Decision, LoginError> {
    let factor = match UserTotp::find_confirmed(state.db(), user.id).await {
        Ok(Some(factor)) => factor,
        Ok(None) => {
            let held = match owed(state, user.id).await {
                Ok(Owed::Nothing) => false,
                Ok(Owed::Setup) => true,
                Ok(Owed::Passkey) => {
                    refused(state, &user, asked.by, client, "passkey_required").await;
                    let address = state.passkey_address();
                    return Err(LoginError::passkey_only(&user.name, address.as_deref()));
                }
                Err(e) => {
                    tracing::error!(error = %e, user_id = %user.id, "failed to read whether an account must have a second factor");
                    refused(state, &user, asked.by, client, "internal_error").await;
                    return Err(internal());
                }
            };
            return Ok(Decision::Cleared(Box::new(Cleared {
                user,
                asked,
                second: None,
                passkey: None,
                held,
            })));
        }
        Err(e) => {
            tracing::error!(error = %e, user_id = %user.id, "failed to read an account's second factor");
            refused(state, &user, asked.by, client, "internal_error").await;
            return Err(internal());
        }
    };
    let usable = match state.secret_box() {
        Some(secret_box) => second_factor::opens(secret_box, &factor),
        None => {
            log_missing_key(user.id);
            false
        }
    };
    if !usable {
        refused(state, &user, asked.by, client, "second_factor_unavailable").await;
        return Err(LoginError::Unavailable);
    }
    Ok(Decision::CodeNeeded(Waiting {
        nonce: Uuid::new_v4(),
        user: user.id,
        tenant: write_tenant(),
        started: chrono::Utc::now().timestamp(),
        account: account_digest(&user, &factor),
        asked,
    }))
}

/// What a role asks of the account `user_id`, which has no confirmed app.
async fn owed(state: &AppState, user_id: Uuid) -> anyhow::Result<Owed> {
    let mut conn = state.db().acquire().await?;
    second_factor::owed(&mut conn, user_id, state.factors_here()).await
}

fn log_missing_key(user_id: Uuid) {
    tracing::error!(
        %user_id,
        "refused a sign in: the account has a second factor and this server has no \
         ENCRYPTION_KEY to check its codes with"
    );
}

fn internal() -> LoginError {
    LoginError::Internal("Internal server error".to_string())
}

/// The security event of a sign in refused after the first proof.
async fn refused(state: &AppState, user: &User, by: By, client: Client<'_>, reason: &str) {
    let mut event = SecurityEvent::failure(SecurityEventKind::LoginFailed)
        .user(user.id)
        .ip(client.ip)
        .detail("reason", reason)
        .detail("method", by.as_str());
    if !client.user_agent.is_empty() {
        event = event.user_agent(client.user_agent);
    }
    state.security_audit().emit(event).await;
}

/// Keep `waiting` in the visitor's session, under a new session id. Whoever
/// was signed in there still is, until the code is right.
///
/// # Errors
///
/// When the session store cannot be written.
pub(crate) async fn wait(session: &Session, waiting: &Waiting) -> Result<(), LoginError> {
    let kept = async {
        session.cycle_id().await?;
        session.insert(SESSION_PENDING, waiting).await?;
        // With an id by the end of the request, so the device list of whoever
        // is still signed in here follows it and can end it.
        session.save().await
    };
    kept.await.map_err(|e| {
        tracing::error!(error = %e, "failed to keep a sign in that waits for its code");
        internal()
    })
}

/// End the sign in this session waits with, if there is one: another starts.
pub(crate) async fn forget(session: &Session) {
    if !matches!(session.get_value(SESSION_PENDING).await, Ok(None)) {
        let _ = session.remove_value(SESSION_PENDING).await;
    }
}

/// The sign in this session waits with, when it is this site's and not over.
async fn waiting(session: &Session) -> Option<Waiting> {
    session
        .get::<Waiting>(SESSION_PENDING)
        .await
        .ok()
        .flatten()
        .filter(|w| w.is_live(chrono::Utc::now().timestamp()))
}

/// Hold `typed`, a code from the app or a recovery code, against the factor of
/// the account `waiting` is for, after every check a password sign in makes
/// before the password.
///
/// The account's row is locked while the code is checked and spent, so two
/// requests with one code, or with one waiting sign in, are decided one after
/// the other and one of them is refused.
///
/// # Errors
///
/// Why not; [`LoginError::WrongCode`] and [`LoginError::Limited`] leave the
/// sign in waiting, every other one ends it.
pub(crate) async fn check_code(
    state: &AppState,
    waiting: &Waiting,
    typed: &str,
    client: Client<'_>,
) -> Result<Cleared, LoginError> {
    let asked = &waiting.asked;
    if !waiting.is_live(chrono::Utc::now().timestamp()) {
        return Err(LoginError::Ended);
    }
    let db_failed = |e: anyhow::Error| {
        tracing::error!(error = %e, user_id = %waiting.user, "failed to check a sign in code");
        internal()
    };
    let Some(user) = state
        .users()
        .find_by_id(waiting.user)
        .await
        .map_err(db_failed)?
        .filter(User::is_active)
    else {
        return Err(LoginError::Ended);
    };

    // The account is named by what was typed and by its own name: a sign in by
    // mail address must not get past a lock or a rule on the name.
    let mut names = vec![asked.typed.as_str()];
    if !asked.typed.trim().eq_ignore_ascii_case(&user.name) {
        names.push(&user.name);
    }
    for name in &names {
        if let Err(e) = auth::refused_by_rule(state, name, client.ip).await {
            refused(state, &user, asked.by, client, "access_rule").await;
            return Err(e);
        }
    }
    // Wrong codes have a count of their own too, which a new password does not
    // clear.
    let code_name = crate::lockout::code_name(user.id);
    names.push(&code_name);
    for name in &names {
        match auth::refused_by_lock(state, name, client.ip).await {
            Ok(None) => {}
            Ok(Some(e)) => {
                refused(state, &user, asked.by, client, "locked").await;
                return Err(e);
            }
            // Without the lockout nothing would stop guessing.
            Err(e) => return Err(db_failed(e)),
        }
    }
    let Some(secret_box) = state.secret_box() else {
        log_missing_key(user.id);
        refused(state, &user, asked.by, client, "second_factor_unavailable").await;
        return Err(LoginError::Unavailable);
    };
    // Counted before it is looked at, by account, whatever the address.
    state
        .rate_limiter()
        .check_closed("password", &user.id.to_string())
        .await
        .map_err(LoginError::Limited)?;

    let checked = prove_once(state, secret_box, waiting, typed, client)
        .await
        .map_err(db_failed)?;
    match checked {
        Once::Proved(user, proof) => Ok(Cleared {
            user: *user,
            asked: asked.clone(),
            second: Some(proof),
            passkey: None,
            held: false,
        }),
        Once::Changed => Err(LoginError::Ended),
        Once::Used => Err(LoginError::Used),
        Once::Unavailable => {
            refused(state, &user, asked.by, client, "second_factor_unavailable").await;
            Err(LoginError::Unavailable)
        }
        Once::Wrong => {
            refused(state, &user, asked.by, client, "second_factor").await;
            let mut locked = false;
            for name in &names {
                match state.lockout().record_failed_attempt(name, client.ip).await {
                    Ok((now_locked, _)) => locked |= now_locked,
                    Err(e) => return Err(db_failed(e)),
                }
            }
            info!(
                log_type = "user",
                username = %asked.typed,
                "login failed: wrong code"
            );
            Err(if locked {
                auth::locked_by_failures()
            } else {
                LoginError::WrongCode
            })
        }
    }
}

/// What [`prove_once`] found.
enum Once {
    Proved(Box<User>, Proof),
    Wrong,
    /// The account is not as it was when the sign in started.
    Changed,
    /// This sign in made its session already.
    Used,
    Unavailable,
}

/// The part of [`check_code`] under the lock on the account's row.
async fn prove_once(
    state: &AppState,
    secret_box: &crate::secret_box::SecretBox,
    waiting: &Waiting,
    typed: &str,
    client: Client<'_>,
) -> anyhow::Result<Once> {
    let mut redis = state.redis().bounded_connection().await?;
    let used = format!("sign_in:used:{}", waiting.nonce);
    let mut tx = state.db().begin().await?;
    second_factor::lock_account(&mut tx, waiting.user).await?;
    let user: Option<User> = sqlx::query_as("SELECT * FROM users WHERE id = $1 AND tenant_id = $2")
        .bind(waiting.user)
        .bind(waiting.tenant)
        .fetch_optional(&mut *tx)
        .await?;
    let factor = UserTotp::find_confirmed(&mut *tx, waiting.user).await?;
    let (Some(user), Some(factor)) = (user.filter(User::is_active), factor) else {
        return Ok(Once::Changed);
    };
    if account_digest(&user, &factor) != waiting.account {
        return Ok(Once::Changed);
    }
    if redis.exists::<_, bool>(&used).await? {
        return Ok(Once::Used);
    }
    let proof = match second_factor::prove(&mut tx, secret_box, user.id, typed).await? {
        Checked::Proved(proof) => proof,
        Checked::WrongCode => return Ok(Once::Wrong),
        Checked::NoFactor => return Ok(Once::Changed),
        Checked::KeyMismatch => return Ok(Once::Unavailable),
    };
    if proof == Proof::RecoveryCode {
        let left = UserRecoveryCode::count_unused(&mut *tx, user.id).await?;
        let event = SecurityEvent::new(SecurityEventKind::TotpRecoveryCodeUsed)
            .user(user.id)
            .ip(client.ip)
            .detail("codes_left", left);
        state.security_audit().record_in(&mut tx, event).await?;
    }
    // Before the commit, under the lock: whoever waits for it finds this set.
    redis
        .set_ex::<_, _, ()>(&used, 1, WAIT_SECS.unsigned_abs())
        .await?;
    tx.commit().await?;
    Ok(Once::Proved(Box::new(user), proof))
}

/// Make the session `cleared` allows, and then what follows a sign in: the
/// failed attempts are cleared, the login is recorded, the security event sent
/// and a waiting external identity linked.
///
/// # Errors
///
/// When the session cannot be stored; nobody is signed in then.
pub(crate) async fn sign_in(
    state: &AppState,
    session: &Session,
    cleared: Cleared,
    client: Client<'_>,
) -> Result<SignedIn, LoginError> {
    let Cleared {
        user,
        asked,
        second,
        passkey,
        held,
    } = cleared;
    let made = async {
        leave_other_account(state, session, user.id).await;
        setup_session(session, user.id, asked.remember_me).await?;
        super::webauthn::notify_stale_passkeys(state, session, user.id).await;
        if asked.password_expired {
            require_password_change(session, user.id).await?;
        }
        if held {
            require_factor(session, user.id).await?;
            keep_destination(session, asked.destination()).await;
        }
        // Stored now, not when the response leaves: what follows is recorded
        // for a session that exists.
        session.save().await.map_err(|e| {
            tracing::error!(error = %e, user_id = %user.id, "failed to store a signed in session");
            internal()
        })?;
        // In the account's device list before anything else, so whatever ends
        // the account's sessions from here on ends this one.
        crate::middleware::session_tracking::index_session(
            state,
            session,
            user.id,
            client.ip,
            client.user_agent,
        )
        .await;
        // A factor confirmed since `decide` looked ended the sessions listed
        // by then. One confirmed after this look finds this session listed.
        if second.is_none() && passkey.is_none() {
            let on = second_factor::is_on(state.db(), user.id).await;
            if on.map_err(|e| {
                tracing::error!(error = %e, user_id = %user.id, "failed to read a second factor");
                internal()
            })? {
                return Err(LoginError::Ended);
            }
        }
        // So with a passkey registered since: a held session would add
        // another to an account that has one.
        if held {
            let now = owed(state, user.id).await.map_err(|e| {
                tracing::error!(error = %e, user_id = %user.id, "failed to read a second factor");
                internal()
            })?;
            if now == Owed::Passkey {
                return Err(LoginError::Ended);
            }
        }
        Ok(())
    };
    if let Err(e) = made.await {
        // Nothing half written may be kept by whatever answer follows, and no
        // device listed that is not signed in.
        let device = forget_device(session).await;
        let _ = session.flush().await;
        crate::services::session_registry::forget_ended_session(state, user.id, device).await;
        let reason = match e {
            LoginError::Ended => "second_factor",
            _ => "internal_error",
        };
        refused(state, &user, asked.by, client, reason).await;
        return Err(e);
    }

    // A recovery that asked for no code has recorded itself, as
    // `recovery.completed`, and cleared the lockout with the new password.
    if asked.by != By::Recovery || second.is_some() {
        after_session(state, &user, &asked, second, passkey, held, client).await;
    }

    // A forced password change comes before anywhere else: the gate
    // (`middleware::required_action`) would only send the visitor back to it.
    let owes_password = crate::middleware::password_change_required(session).await;
    // An external identity waits for a local sign in, or for this code. An
    // external sign in that needed none linked its own before it came here.
    let may_link = match asked.by {
        By::Password | By::Passkey => true,
        By::External => second.is_some(),
        By::Recovery => false,
    };
    // Not on a held session either: it proved one factor of two.
    let linked = if may_link
        && !owes_password
        && !held
        && state.is_plugin_enabled(crate::plugin::names::OIDC_LOGIN)
    {
        super::external_login::after_local_login(state, session, user.id).await
    } else {
        None
    };
    let destination = if owes_password {
        "/user/profile".to_string()
    } else if held {
        two_factor::url()
    } else {
        linked
            .as_deref()
            .or_else(|| asked.destination())
            .unwrap_or("/")
            .to_string()
    };
    Ok(SignedIn {
        destination,
        linked,
        held: held && !owes_password,
    })
}

/// What is recorded once the session exists.
async fn after_session(
    state: &AppState,
    user: &User,
    asked: &Asked,
    second: Option<Proof>,
    passkey: Option<String>,
    held: bool,
    client: Client<'_>,
) {
    let external = format!("external:{}", client.ip);
    let code_name = crate::lockout::code_name(user.id);
    let mut names = vec![asked.typed.as_str()];
    // Wrong codes count by the account's name as well as by what was typed.
    if second.is_some() {
        names.extend([user.name.as_str(), &code_name]);
    }
    if asked.by == By::External {
        names.push(&external);
    }
    for name in names {
        if let Err(e) = state.lockout().clear_attempts(name, client.ip).await {
            tracing::warn!(error = %e, user_id = %user.id, "failed to clear login attempts");
        }
    }
    // Updates the timestamp and dispatches `tap_user_login`.
    if let Err(e) = state.users().record_login(user).await {
        tracing::warn!(error = %e, user_id = %user.id, "failed to record login");
    }
    let method = asked.by.method(second);
    let mut event = SecurityEvent::new(SecurityEventKind::LoginSucceeded)
        .user(user.id)
        .ip(client.ip)
        .detail("method", method.as_str());
    if !client.user_agent.is_empty() {
        event = event.user_agent(client.user_agent);
    }
    if let Some(credential) = passkey {
        event = event.subject(&credential);
    }
    if held {
        event = event.detail("second_factor", "to_be_set_up");
    }
    state.security_audit().emit(event).await;
    info!(user_id = %user.id, method, "user logged in");
}

/// Make the session nobody's again, after every session of the account it may
/// have been signed in to was ended. What it held for the visitor otherwise
/// (a language) stays.
pub(crate) async fn sign_out_ended(session: &Session) {
    let _ = session.remove_value(SESSION_USER_ID).await;
    forget_device(session).await;
    // Its record is gone from the store: it can only be kept under a new id.
    let _ = session.cycle_id().await;
}

/// Drop what ties the session to an entry of a device list, and say which.
async fn forget_device(session: &Session) -> Option<Uuid> {
    use crate::services::session_registry::{SESSION_DEVICE_ID, SESSION_REGISTERED};
    let _ = session.remove_value(SESSION_REGISTERED).await;
    session.remove(SESSION_DEVICE_ID).await.ok().flatten()
}

/// Take the session off the device list of the account that was signed in with
/// it, when that is another one: the entry is no device of the account that
/// signs in now, whose list would take it for one that was revoked.
async fn leave_other_account(state: &AppState, session: &Session, user_id: Uuid) {
    let before = session.get::<Uuid>(SESSION_USER_ID).await.ok().flatten();
    let Some(before) = before.filter(|before| *before != user_id) else {
        // The same device signs in anew, whatever was ended before.
        let _ = session
            .remove_value(crate::services::session_registry::SESSION_REGISTERED)
            .await;
        return;
    };
    let device = forget_device(session).await;
    if let Some(device) = device
        && let Err(e) = state.session_registry().revoke(before, device).await
    {
        tracing::warn!(error = %e, user_id = %before, "failed to take a session off the device list");
    }
}

/// Write the signed in session. Its first act is `session.cycle_id()`, the
/// session fixation defence (FR-6/FR-9).
///
/// Private: [`sign_in`] is its one caller, and `second_factor_login_test`
/// checks that nothing else writes `SESSION_USER_ID` to a session that is
/// kept.
async fn setup_session(
    session: &Session,
    user_id: Uuid,
    remember_me: bool,
) -> Result<(), LoginError> {
    let written = async {
        session.cycle_id().await?;
        session.remove_value(SESSION_PENDING).await?;
        // What an earlier sign in owed: this one was decided anew.
        session
            .remove_value(crate::middleware::SESSION_SECOND_FACTOR_REQUIRED)
            .await?;
        session.insert(SESSION_USER_ID, user_id).await?;
        session.insert(SESSION_TENANT_ID, write_tenant()).await?;
        // When, for a change that a recent sign in proves (B674).
        session
            .insert(
                crate::services::account_proof::SESSION_SIGNED_IN_AT,
                chrono::Utc::now().timestamp(),
            )
            .await?;
        session
            .insert(SESSION_ACTIVE_STAGE, Option::<String>::None)
            .await?;
        // A language chosen before signing in is kept.
        let has_language = session
            .get::<Option<String>>(SESSION_ACTIVE_LANGUAGE)
            .await
            .ok()
            .flatten()
            .is_some();
        if !has_language {
            session
                .insert(SESSION_ACTIVE_LANGUAGE, Option::<String>::None)
                .await?;
        }
        session.insert(SESSION_REMEMBER_ME, remember_me).await
    };
    written.await.map_err(|e| {
        tracing::error!(error = %e, "failed to write a signed in session");
        internal()
    })
}

/// Flag the session just signed in for a forced password change. The
/// session gate (`middleware::required_action`) reads the flag on every later
/// request until the change succeeds; the notice (`routes::flash`) explains
/// why the visitor landed on the change password form rather than where they
/// asked to go.
///
/// A flag that cannot be stored fails the sign in, and the session it had
/// just established is dropped: the account is never let in unflagged.
async fn require_password_change(session: &Session, user_id: Uuid) -> Result<(), LoginError> {
    if let Err(e) = session
        .insert(crate::middleware::SESSION_PASSWORD_CHANGE_REQUIRED, true)
        .await
    {
        tracing::error!(error = %e, %user_id, "failed to flag an expired password");
        if let Err(e) = session.flush().await {
            tracing::error!(error = %e, %user_id, "failed to drop the unflagged session");
        }
        return Err(internal());
    }
    super::flash::set(
        session,
        super::flash::Level::Warning,
        "Your password has expired. Choose a new one to continue.",
    )
    .await;
    Ok(())
}

/// Flag the session just signed in until its account has a second factor. As
/// with [`require_password_change`], a flag that cannot be stored fails the
/// sign in.
async fn require_factor(session: &Session, user_id: Uuid) -> Result<(), LoginError> {
    if let Err(e) = session
        .insert(crate::middleware::SESSION_SECOND_FACTOR_REQUIRED, true)
        .await
    {
        tracing::error!(error = %e, %user_id, "failed to hold a session without a second factor");
        if let Err(e) = session.flush().await {
            tracing::error!(error = %e, %user_id, "failed to drop the session that is not held");
        }
        return Err(internal());
    }
    Ok(())
}

/// What a session flagged for a second factor owes when its pages are opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// It is not held.
    None,
    /// Its account has a second factor to set up.
    Setup,
    /// No role requires one any more: it is free now.
    Over,
    /// Its account got a factor, and this session did not prove it: only
    /// signing in with that one goes on from here.
    SignInAgain,
}

/// Read again what this session's hold is for, and let it go when no role
/// requires a factor any more. A session that is not held costs nothing.
///
/// # Errors
///
/// When the database cannot be read; the session stays held.
pub(crate) async fn hold(
    state: &AppState,
    session: &Session,
    user_id: Uuid,
) -> anyhow::Result<Hold> {
    if !crate::middleware::second_factor_required(session).await {
        return Ok(Hold::None);
    }
    let now = if second_factor::is_on(state.db(), user_id).await? {
        Owed::Passkey
    } else {
        owed(state, user_id).await?
    };
    match now {
        Owed::Setup => return Ok(Hold::Setup),
        Owed::Passkey if !was_released(state, session).await? => return Ok(Hold::SignInAgain),
        Owed::Passkey | Owed::Nothing => {}
    }
    unflag(session).await;
    Ok(Hold::Over)
}

/// The session key of where a held session goes once its account has a
/// factor: the page it asked for at sign in (B676).
const SESSION_HELD_DESTINATION: &str = "second_factor_destination";

/// Keep `destination`, already checked as safe, for when the hold ends, in
/// place of any an earlier sign in of the session kept. Its loss costs only
/// the way on, so a failure is logged and nothing more.
async fn keep_destination(session: &Session, destination: Option<&str>) {
    let Some(destination) = destination else {
        forget_destination(session).await;
        return;
    };
    if let Err(e) = session.insert(SESSION_HELD_DESTINATION, destination).await {
        tracing::warn!(error = %e, "failed to keep where a held session goes next");
    }
}

/// Where a session whose hold has just ended goes on to, once: the page it
/// asked for at sign in, still a safe destination, or `None`.
pub(crate) async fn take_destination(session: &Session) -> Option<String> {
    session
        .remove::<String>(SESSION_HELD_DESTINATION)
        .await
        .ok()
        .flatten()
        .filter(|d| auth::is_safe_destination(d))
}

/// Forget where a held session was going: its hold ended some other way (a
/// passkey, or no role requiring a factor any more), so no later setup in it
/// leads there.
async fn forget_destination(session: &Session) {
    if let Err(e) = session.remove_value(SESSION_HELD_DESTINATION).await {
        tracing::warn!(error = %e, "failed to forget where a held session was going");
    }
}

/// Let a held session go whose account has just set a factor up in it.
///
/// Another request of the same session that was under way (a second click)
/// writes back the flag it read. So it is kept for a while that this session,
/// by its id, was let go, and [`hold`] lets it go again.
pub(crate) async fn release(state: &AppState, session: &Session) {
    if let Some(id) = session.id() {
        let kept = async {
            let mut redis = state.redis().bounded_connection().await?;
            redis
                .set_ex::<_, _, ()>(released_key(id), 1, WAIT_SECS.unsigned_abs())
                .await?;
            anyhow::Ok(())
        };
        if let Err(e) = kept.await {
            tracing::warn!(error = %e, "failed to note that a held session was let go");
        }
    }
    unflag(session).await;
}

fn released_key(id: tower_sessions::session::Id) -> String {
    let digest = hex::encode(Sha256::digest(id.to_string()));
    format!("sign_in:released:{digest}")
}

async fn was_released(state: &AppState, session: &Session) -> anyhow::Result<bool> {
    let Some(id) = session.id() else {
        return Ok(false);
    };
    let mut redis = state.redis().bounded_connection().await?;
    Ok(redis.exists::<_, bool>(released_key(id)).await?)
}

/// A flag that cannot be removed leaves the session held, which signing in
/// again ends. Where the session was going goes with it.
async fn unflag(session: &Session) {
    forget_destination(session).await;
    if let Err(e) = session
        .remove_value(crate::middleware::SESSION_SECOND_FACTOR_REQUIRED)
        .await
    {
        tracing::error!(error = %e, "failed to let a held session go");
    }
}

/// End every other session of the account, which got in without the factor it
/// has now. As after a changed password, the one that asked is kept. Returns
/// how many ended.
pub(crate) async fn end_other_sessions(
    state: &AppState,
    session: &Session,
    user_id: Uuid,
) -> usize {
    use crate::services::session_registry::{SESSION_DEVICE_ID, end_user_sessions};
    let own_device = session.get::<Uuid>(SESSION_DEVICE_ID).await.ok().flatten();
    end_user_sessions(state, user_id, own_device, None, "second_factor_on").await
}

// ---------------------------------------------------------------------------
// The page that asks for the code
// ---------------------------------------------------------------------------

/// The redirect to the code page, in the language of the request.
pub(crate) fn verify_url() -> String {
    format!("{}{VERIFY_PATH}", crate::i18n::request_language_prefix())
}

/// The form's id starts with `user_` and its field is a `one-time-code`, so no
/// plugin alters it or is handed the code (`Form::rendered_inputs`).
fn code_form() -> Form {
    Form::new(VERIFY_FORM)
        .action(verify_url())
        .attribute("class", "login-form")
        .element(
            "code",
            FormElement::input("text")
                .title("Code from your app, or a recovery code")
                .description(
                    "No phone? Enter one of the recovery codes you saved when you turned \
                     two-factor authentication on. If you have none left, contact the site's \
                     administrator.",
                )
                .required()
                .attribute("autocomplete", "one-time-code")
                .attribute("autocapitalize", "none")
                .attribute("spellcheck", "false")
                .attribute("autofocus", "autofocus")
                .weight(0),
        )
        .element("op", FormElement::submit("Sign in").weight(100))
}

async fn code_page(
    state: &AppState,
    session: &Session,
    waiting: &Waiting,
    status: StatusCode,
    errors: &[ValidationError],
) -> Response {
    let viewer = super::helpers::get_user_context(session, state).await;
    let form =
        match super::admin_form::render_as(state, session, &viewer, code_form(), errors).await {
            Ok(html) => html,
            Err(refusal) => return never_stored(refusal),
        };
    let mut context = tera::Context::new();
    context.insert("verify_form", &form);
    context.insert("destination", &waiting.asked.destination());
    super::helpers::inject_site_context_for(state, session, &viewer, &mut context, VERIFY_PATH)
        .await;
    let page = match state
        .theme()
        .tera()
        .render("user/login-verify.html", &context)
    {
        Ok(html) => (status, Html(html)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the sign in code page");
            super::helpers::render_server_error("The sign in page could not be displayed.")
        }
    };
    never_stored(page)
}

/// `GET /user/login/verify`: the form for the code, while a sign in waits.
async fn page(State(state): State<AppState>, session: Session) -> Response {
    if let Some(waiting) = waiting(&session).await {
        return code_page(&state, &session, &waiting, StatusCode::OK, &[]).await;
    }
    if matches!(session.get_value(SESSION_PENDING).await, Ok(Some(_))) {
        forget(&session).await;
        let _ = session
            .insert(SESSION_LOGIN_NOTICE, LoginError::Ended.message())
            .await;
    }
    never_stored(Redirect::to("/user/login").into_response())
}

/// The sign in form again, saying why the one that waited is over.
async fn over(
    state: &AppState,
    session: &Session,
    destination: Option<&str>,
    error: &LoginError,
) -> Response {
    if matches!(error, LoginError::Used) {
        // Another request made the session and this one's id is gone: writing
        // under it would fail. What is answered here is a new, empty session.
        let _ = session.flush().await;
        let _ = session.cycle_id().await;
    } else {
        forget(session).await;
    }
    never_stored(auth::login_refused(state, session, destination, error).await)
}

/// `POST /user/login/verify`: sign in with a code.
async fn verify(
    State(state): State<AppState>,
    session: Session,
    axum::Extension(ip): axum::Extension<ClientIp>,
    headers: HeaderMap,
    Posted(pairs): Posted<Vec<(String, String)>>,
) -> Response {
    let mut posted = PostedForm(pairs);
    let code = take_code(&mut posted);
    let Some(waiting) = waiting(&session).await else {
        return over(&state, &session, None, &LoginError::Ended).await;
    };
    let viewer = super::helpers::get_user_context(&session, &state).await;
    let checked =
        super::admin_form::check_as(&state, &session, &viewer, &posted, VERIFY_FORM, Vec::new());
    let form = match checked.await {
        Ok(form) => form,
        // A page left open or sent twice: nothing was tried. Show it afresh.
        Err(Err(refusal)) if refusal.status() == StatusCode::BAD_REQUEST => {
            let errors = [ValidationError::form(
                "This form was already sent, or it has expired. Enter the code again.",
            )];
            let status = StatusCode::BAD_REQUEST;
            return code_page(&state, &session, &waiting, status, &errors).await;
        }
        Err(Err(refusal)) => return never_stored(refusal),
        Err(Ok(errors)) => {
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            return code_page(&state, &session, &waiting, status, &errors).await;
        }
    };
    let client = Client {
        ip: &ip.0,
        user_agent: auth::user_agent(&headers),
    };
    let signed_in = match check_code(&state, &waiting, &code, client).await {
        Ok(cleared) => sign_in(&state, &session, cleared, client).await,
        Err(e) => Err(e),
    };
    match signed_in {
        Ok(signed_in) => {
            state
                .forms()
                .submitted(
                    &form,
                    &posted,
                    None,
                    &super::item_form::tap_state(&state, &viewer),
                )
                .await;
            never_stored(Redirect::to(&signed_in.destination).into_response())
        }
        Err(LoginError::WrongCode) => {
            let errors = [ValidationError::field(
                "code",
                LoginError::WrongCode.message(),
            )];
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            code_page(&state, &session, &waiting, status, &errors).await
        }
        Err(LoginError::Limited(retry)) => {
            never_stored(crate::middleware::rate_limit_response(retry))
        }
        Err(e) => over(&state, &session, waiting.asked.destination(), &e).await,
    }
}

/// The route this module serves under `/user` (`super::account`).
pub(crate) const ACCOUNT_ROUTES: &[super::account::AccountRoute] =
    &[super::account::AccountRoute {
        path: "/user/login/verify",
        param: super::account::Param::Any,
        methods: || get(page).post(verify.erased()),
    }];

/// The code page's router.
pub fn router() -> Router<AppState> {
    super::account::serve(Router::new(), ACCOUNT_ROUTES)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tower_sessions::session::{Id, Record};
    use tower_sessions::session_store::{self, SessionStore};

    /// A session store that is down: every read and write fails.
    #[derive(Debug)]
    struct DownStore;

    #[async_trait::async_trait]
    impl SessionStore for DownStore {
        async fn save(&self, _: &Record) -> session_store::Result<()> {
            Err(session_store::Error::Backend("down".into()))
        }
        async fn load(&self, _: &Id) -> session_store::Result<Option<Record>> {
            Err(session_store::Error::Backend("down".into()))
        }
        async fn delete(&self, _: &Id) -> session_store::Result<()> {
            Err(session_store::Error::Backend("down".into()))
        }
    }

    /// So does one whose hold cannot.
    #[tokio::test]
    async fn a_hold_that_cannot_be_stored_fails_the_sign_in() {
        let session = Session::new(Some(Id::default()), Arc::new(DownStore), None);
        let result = require_factor(&session, uuid::Uuid::nil()).await;
        assert!(matches!(result, Err(LoginError::Internal(_))));
    }

    /// A sign in whose password change flag cannot be stored fails as a
    /// server error rather than signing the account in unflagged.
    #[tokio::test]
    async fn a_flag_that_cannot_be_stored_fails_the_sign_in() {
        let session = Session::new(Some(Id::default()), Arc::new(DownStore), None);
        let result = require_password_change(&session, uuid::Uuid::nil()).await;
        assert!(
            matches!(result, Err(LoginError::Internal(_))),
            "{:?}",
            result.err()
        );
        assert_eq!(
            result.unwrap_err().status_code(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
