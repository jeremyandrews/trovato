//! An account's second factor as one thing (B350d): start a setup, confirm it,
//! prove it, remove it.
//!
//! The parts are [`crate::services::totp`] (codes and their storage form) and
//! the two models. This module is the order they go in, and the transaction
//! around them: [`confirm`] and [`remove`] lock the account's row first, so of
//! two requests that arrive together one is decided after the other, and the
//! security event commits with the change.
//!
//! [`prove`] is the only place a typed code is held against a confirmed
//! factor. It spends what it accepts. The caller counts the attempt in the
//! account's rate limit before it asks.
//!
//! [`owed`] and `last_required` answer what a role that requires a second
//! factor asks of an account (B353): the first at sign in, the second before
//! a removal. Both read what counts as a factor from one place: a confirmed
//! app, or a passkey that works where the request is.
//!
//! No function here logs or records a secret, a code or a hash.

use anyhow::{Context, Result};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::audit::{SecurityAudit, SecurityEvent, SecurityEventKind};
use crate::models::webauthn_credential::WebauthnCredential;
use crate::models::{Role, UserRecoveryCode, UserTotp};
use crate::secret_box::SecretBox;
use crate::services::totp;

/// A setup just started: what the setup page shows, once.
pub struct Setup {
    /// The key to type, base32 in groups of four.
    pub key: String,
    /// The same key, the site's name and the account's as an `<svg>` QR code.
    pub qr_svg: String,
}

/// What [`confirm`] decided.
pub enum Confirmed {
    /// The factor is on. The recovery codes as shown, which exist in the clear
    /// here and nowhere else.
    Now(Vec<String>),
    /// The code is not one the current setup accepts.
    WrongCode,
    /// The factor was on already: nothing changed. Whether the code is one of
    /// that factor's is not looked at, since the answer would tell.
    AlreadyOn,
    /// Asked by a held session, whose account has a passkey by now: nothing
    /// changed ([`confirm_held`]).
    HasPasskey,
    /// There is no setup to confirm, or none this server's key opens.
    NoSetup,
}

/// What proved a confirmed factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// A current code from the authenticator app.
    Totp,
    /// A recovery code.
    RecoveryCode,
}

impl Proof {
    /// The word a security event records it under.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::RecoveryCode => "recovery_code",
        }
    }
}

/// What [`prove`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    /// The code was right and is spent now.
    Proved(Proof),
    /// The code was wrong, or was spent before.
    WrongCode,
    /// The account has no confirmed factor.
    NoFactor,
    /// The stored secret does not open under this server's `ENCRYPTION_KEY`,
    /// so no code can be checked. Never a pass; the log says why.
    KeyMismatch,
}

/// Where a request is: the site whose roles count, the relying party id
/// passkeys work under there, if they work there at all, and what opens an
/// app's secret (`AppState::factors_here`).
#[derive(Clone, Copy)]
pub struct Here<'a> {
    /// The site.
    pub tenant: Uuid,
    /// The relying party id, `None` where no passkey works.
    pub rp_id: Option<&'a str>,
    /// What app secrets are sealed under, `None` without `ENCRYPTION_KEY`.
    pub secret_box: Option<&'a SecretBox>,
}

impl Here<'_> {
    /// Whether somebody could set a second factor up here: an authenticator
    /// app, with `ENCRYPTION_KEY`, or a passkey, where passkeys work. Where
    /// neither can be, a requirement that came by default holds nobody (B676).
    pub fn can_set_up(&self) -> bool {
        self.secret_box.is_some() || self.rp_id.is_some()
    }
}

/// Whether a role that requires a second factor by default goes unasked
/// where `here` is, because nobody could set one up there (B676): what the
/// status report, the admin pages and the log at startup warn about. Reads
/// the database only where no factor can be set up.
///
/// # Errors
///
/// When the roles cannot be read.
pub async fn defaults_unasked(pool: &PgPool, here: Here<'_>) -> Result<bool> {
    if here.can_set_up() {
        return Ok(false);
    }
    Role::any_factor_by_default(pool, here.tenant).await
}

/// Where the second factor a role requires by default goes unasked (B676), by
/// name: `SITE_URL` when nobody could set one up there, and each hosted
/// site, by machine name, whose own addresses have no passkeys, where that
/// site has such a role. Empty on a server with `ENCRYPTION_KEY`, without
/// reading the database. What the log at startup warns about.
///
/// # Errors
///
/// When the roles cannot be read.
pub async fn unasked_anywhere(state: &crate::state::AppState) -> Result<Vec<String>> {
    if state.secret_box().is_some() {
        return Ok(Vec::new());
    }
    let mut unasked = Vec::new();
    if defaults_unasked(state.db(), state.factors_here()).await? {
        unasked.push(state.runtime().site_url.clone());
    }
    let mut sites = state.tenant_domains().sites();
    sites.sort_by(|a, b| a.machine_name.cmp(&b.machine_name));
    for site in sites {
        if site.id == crate::models::tenant::DEFAULT_TENANT_ID {
            continue;
        }
        let scope = crate::tenant_scope::Scope {
            tenant: site.id,
            network_host: false,
        };
        let here = crate::tenant_scope::scope(scope, async {
            defaults_unasked(state.db(), state.factors_here()).await
        });
        if Box::pin(here).await? {
            unasked.push(site.machine_name.to_string());
        }
    }
    Ok(unasked)
}

/// What the warnings say when [`defaults_unasked`] is true.
pub const DEFAULTS_UNASKED: &str = "Nobody can set up a second factor on this server, so the \
     second factor that administrators and site owners need by default is not asked for. Set \
     ENCRYPTION_KEY (for example to the output of openssl rand -hex 32) and restart the \
     server, or serve the site over HTTPS so that passkeys work.";

/// What a role that requires a second factor asks of an account that has no
/// authenticator app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owed {
    /// Nothing: no role it holds requires one.
    Nothing,
    /// To sign in with the passkey it has.
    Passkey,
    /// To set a factor up.
    Setup,
}

/// What `user_id`, which has no confirmed app, owes at a sign in made without
/// a passkey.
///
/// # Errors
///
/// When the database cannot be read: the caller must not take that for
/// "nothing".
pub async fn owed(conn: &mut PgConnection, user_id: Uuid, here: Here<'_>) -> Result<Owed> {
    if !Role::second_factor_required(&mut *conn, user_id, here.tenant, here.can_set_up()).await? {
        return Ok(Owed::Nothing);
    }
    Ok(if working_passkeys(conn, user_id, here).await?.is_empty() {
        Owed::Setup
    } else {
        Owed::Passkey
    })
}

/// The passkeys of `user_id` a browser can sign in with where the request is:
/// those of the relying party id in use that this server can read.
async fn working_passkeys(
    conn: &mut PgConnection,
    user_id: Uuid,
    here: Here<'_>,
) -> Result<Vec<Uuid>> {
    let Some(rp_id) = here.rp_id else {
        return Ok(Vec::new());
    };
    Ok(WebauthnCredential::list_for_user(conn, user_id)
        .await?
        .into_iter()
        .filter(|c| c.works_under(rp_id) && c.passkey().is_ok())
        .map(|c| c.id)
        .collect())
}

/// The one passkey of `user_id` that works where the request is, `None` when
/// there are none or several.
pub(crate) async fn only_passkey(
    conn: &mut PgConnection,
    user_id: Uuid,
    here: Here<'_>,
) -> Result<Option<Uuid>> {
    Ok(
        match working_passkeys(conn, user_id, here).await?.as_slice() {
            [one] => Some(*one),
            _ => None,
        },
    )
}

/// A factor about to be taken off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Factor {
    /// The authenticator app.
    App,
    /// The passkey with this id.
    Passkey(Uuid),
}

/// Why the last factor stays, as the person who asked is told.
pub const LAST_REQUIRED: &str = "One of your roles requires a second factor, and this is your last \
     one. Set up another one before you remove it.";

/// Whether `factor` is the last one of `user_id` and a role requires one, so
/// its owner may not take it off. On the transaction that holds
/// [`lock_account`], so two removals at once cannot each count the other's.
///
/// # Errors
///
/// When the database cannot be read; the caller refuses the removal then.
pub(crate) async fn last_required(
    conn: &mut PgConnection,
    user_id: Uuid,
    here: Here<'_>,
    factor: Factor,
) -> Result<bool> {
    let app = UserTotp::find_confirmed(&mut *conn, user_id).await?;
    let passkeys = working_passkeys(&mut *conn, user_id, here).await?;
    let last = match factor {
        Factor::App => app.is_some() && passkeys.is_empty(),
        // One that does not work here is no factor, so nothing is lost.
        // Nor is an app whose codes this server cannot check.
        Factor::Passkey(id) => {
            let usable = |app| here.secret_box.is_some_and(|key| opens(key, &app));
            passkeys == [id] && !app.is_some_and(usable)
        }
    };
    Ok(last && Role::second_factor_required(conn, user_id, here.tenant, here.can_set_up()).await?)
}

/// Whether `user_id` has a confirmed factor.
///
/// # Errors
///
/// When the database cannot be read: the caller must not take that for "no".
pub async fn is_on(pool: &PgPool, user_id: Uuid) -> Result<bool> {
    Ok(UserTotp::find_confirmed(pool, user_id).await?.is_some())
}

/// Whether `secret_box` opens the stored secret of `factor`. When it does not,
/// the log names the account and the setting, never a value.
pub fn opens(secret_box: &SecretBox, factor: &UserTotp) -> bool {
    open(secret_box, factor).is_some()
}

fn open(secret_box: &SecretBox, factor: &UserTotp) -> Option<Vec<u8>> {
    match totp::unseal_secret(secret_box, factor.user_id, &factor.secret) {
        Ok(secret) => Some(secret),
        Err(_) => {
            tracing::error!(
                user_id = %factor.user_id,
                "a stored second factor does not open under this server's ENCRYPTION_KEY: \
                 set the key it was made under"
            );
            None
        }
    }
}

/// Start (or start again) a setup for `user_id`, shown in the authenticator
/// app as `account` at `site`. `None` when the account has a confirmed factor,
/// which a setup never replaces.
///
/// # Errors
///
/// When the setup cannot be stored or drawn.
pub async fn start(
    pool: &PgPool,
    secret_box: &SecretBox,
    user_id: Uuid,
    site: &str,
    account: &str,
) -> Result<Option<Setup>> {
    let factor = totp::build_totp(None, site, account)?;
    let setup = Setup {
        key: totp::grouped_secret(&factor),
        qr_svg: totp::qr_svg(&factor)?,
    };
    let sealed = totp::seal_secret(secret_box, user_id, &factor);
    let started = UserTotp::start_setup(pool, user_id, &sealed)
        .await
        .context("failed to store the setup")?;
    Ok(started.then_some(setup))
}

/// Confirm the current setup of `user_id` with `code`. On success the factor,
/// the time step of the code, ten recovery codes and the `totp.enrolled` event
/// are stored together.
///
/// # Errors
///
/// When the database fails; nothing is stored then.
pub async fn confirm(
    pool: &PgPool,
    secret_box: &SecretBox,
    audit: &SecurityAudit,
    user_id: Uuid,
    code: &str,
    ip: &str,
) -> Result<Confirmed> {
    confirm_held(pool, secret_box, audit, user_id, code, ip, None).await
}

/// [`confirm`], for a session held until the account has a factor when `held`
/// says where. Such a session proved the password and nothing else, so it adds
/// no factor to an account that has got one since.
///
/// # Errors
///
/// As [`confirm`].
pub async fn confirm_held(
    pool: &PgPool,
    secret_box: &SecretBox,
    audit: &SecurityAudit,
    user_id: Uuid,
    code: &str,
    ip: &str,
    held: Option<Here<'_>>,
) -> Result<Confirmed> {
    let mut tx = pool.begin().await?;
    lock_account(&mut tx, user_id).await?;
    if let Some(here) = held
        && !working_passkeys(&mut tx, user_id, here).await?.is_empty()
    {
        return Ok(Confirmed::HasPasskey);
    }
    let Some(row) = UserTotp::find(&mut *tx, user_id).await? else {
        return Ok(Confirmed::NoSetup);
    };
    if row.confirmed_at.is_some() {
        return Ok(Confirmed::AlreadyOn);
    }
    let Some(secret) = open(secret_box, &row) else {
        return Ok(Confirmed::NoSetup);
    };
    let factor = totp::build_totp(Some(secret), "", "")?;
    let Some(step) = totp::checked_step(&factor, code, row.last_used_step) else {
        return Ok(Confirmed::WrongCode);
    };
    // The setup was started again since it was read: this code was the old
    // one's.
    if !UserTotp::confirm(&mut *tx, user_id, &row.secret).await? {
        return Ok(Confirmed::WrongCode);
    }
    // The code is spent, so it cannot also remove the factor or sign in.
    anyhow::ensure!(
        UserTotp::advance_step(&mut *tx, user_id, &row.secret, step).await?,
        "the confirming code's step was not stored"
    );
    let codes = totp::generate_recovery_codes(secret_box, user_id);
    let (shown, hashes): (Vec<String>, Vec<Vec<u8>>) = codes
        .into_iter()
        .map(|(code, hash)| (totp::format_recovery_code(&code), hash))
        .unzip();
    UserRecoveryCode::replace_all_in(&mut tx, user_id, &hashes).await?;
    let event = SecurityEvent::new(SecurityEventKind::TotpEnrolled)
        .user(user_id)
        .ip(ip)
        .detail("recovery_codes_issued", hashes.len());
    audit.record_in(&mut tx, event).await?;
    tx.commit().await?;
    Ok(Confirmed::Now(shown))
}

/// Hold `typed`, a code from the app or a recovery code, against the confirmed
/// factor of `user_id`, and spend it when it is right.
///
/// On `conn`, so that a caller whose change depends on the proof commits the
/// two together: a code is not spent on a change that did not happen.
///
/// # Errors
///
/// When the database fails, which is never a pass.
pub async fn prove(
    conn: &mut PgConnection,
    secret_box: &SecretBox,
    user_id: Uuid,
    typed: &str,
) -> Result<Checked> {
    let Some(row) = UserTotp::find_confirmed(&mut *conn, user_id).await? else {
        return Ok(Checked::NoFactor);
    };
    let Some(secret) = open(secret_box, &row) else {
        return Ok(Checked::KeyMismatch);
    };
    let factor = totp::build_totp(Some(secret), "", "")?;
    if let Some(step) = totp::checked_step(&factor, typed, row.last_used_step) {
        let spent = UserTotp::advance_step(&mut *conn, user_id, &row.secret, step).await?;
        return Ok(if spent {
            Checked::Proved(Proof::Totp)
        } else {
            Checked::WrongCode
        });
    }
    let unused = UserRecoveryCode::find_unused(&mut *conn, user_id).await?;
    let hashes = unused.iter().map(|code| code.code_hash.as_slice());
    if let Some(at) = totp::first_recovery_match(secret_box, user_id, typed, hashes)
        && UserRecoveryCode::mark_used(&mut *conn, unused[at].id).await?
    {
        return Ok(Checked::Proved(Proof::RecoveryCode));
    }
    Ok(Checked::WrongCode)
}

/// What [`remove`] came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// A role requires a second factor and this is the last one: nothing was
    /// checked, spent or removed.
    Required,
    /// What the code was. The factor is off when it was proved.
    Checked(Checked),
}

/// Remove the factor of `user_id` and its recovery codes, given `typed` as
/// proof, unless a role the account holds `here` requires one and it has no
/// other. The codes go and `totp.removed` is recorded only when the answer is
/// [`Checked::Proved`].
///
/// # Errors
///
/// When the database fails; the factor stays then.
pub async fn remove(
    pool: &PgPool,
    secret_box: &SecretBox,
    audit: &SecurityAudit,
    user_id: Uuid,
    typed: &str,
    ip: &str,
    here: Here<'_>,
) -> Result<Removal> {
    let mut tx = pool.begin().await?;
    lock_account(&mut tx, user_id).await?;
    if last_required(&mut tx, user_id, here, Factor::App).await? {
        return Ok(Removal::Required);
    }
    let checked = prove(&mut tx, secret_box, user_id, typed).await?;
    if let Checked::Proved(proof) = checked {
        UserTotp::delete_in(&mut tx, user_id).await?;
        let event = SecurityEvent::new(SecurityEventKind::TotpRemoved)
            .user(user_id)
            .ip(ip)
            .detail("proof", proof.as_str());
        audit.record_in(&mut tx, event).await?;
        tx.commit().await?;
    }
    Ok(Removal::Checked(checked))
}

/// Who takes a factor off an account that is not theirs.
#[derive(Debug, Clone, Copy)]
pub enum ResetBy {
    /// An administrator, on the account's page.
    Admin(Uuid),
    /// An operator, with `trovato user reset-second-factor`.
    Cli,
}

impl ResetBy {
    /// The word the security event and the audit row record.
    pub fn via(self) -> &'static str {
        match self {
            Self::Admin(_) => "admin",
            Self::Cli => "cli",
        }
    }

    /// The administrator, when it is one.
    pub fn actor(self) -> Option<Uuid> {
        match self {
            Self::Admin(id) => Some(id),
            Self::Cli => None,
        }
    }
}

/// What [`reset`] took off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reset {
    /// Whether the account had a confirmed factor.
    pub factor: bool,
    /// How many passkeys were removed.
    pub passkeys: usize,
}

impl Reset {
    /// Whether the account can sign in with less than before, so its sessions
    /// have to end and the reset belongs in the audit trail.
    pub fn changed(self) -> bool {
        self.factor || self.passkeys > 0
    }
}

/// Take the factor of `user_id` and its recovery codes off without a code, and
/// its passkeys when `passkeys` says so. The security events commit with the
/// change. Needs no `ENCRYPTION_KEY`: a server that lost it is one reason to
/// come here. The caller has checked who may, and ends the sessions. A role
/// that requires a second factor does not stop it: the account sets a new one
/// up when it signs in next.
///
/// # Errors
///
/// When the database fails; nothing is removed then.
pub async fn reset(
    pool: &PgPool,
    audit: &SecurityAudit,
    user_id: Uuid,
    passkeys: bool,
    by: ResetBy,
) -> Result<Reset> {
    let mut tx = pool.begin().await?;
    lock_account(&mut tx, user_id).await?;
    let factor = UserTotp::find_confirmed(&mut *tx, user_id).await?.is_some();
    UserTotp::delete_in(&mut tx, user_id).await?;
    let event = |kind| {
        SecurityEvent::new(kind)
            .user(user_id)
            .maybe_actor(by.actor())
            .detail("via", by.via())
    };
    if factor {
        audit
            .record_in(&mut tx, event(SecurityEventKind::TotpRemoved))
            .await?;
    }
    let removed = if passkeys {
        WebauthnCredential::delete_all_for_user(&mut *tx, user_id).await?
    } else {
        Vec::new()
    };
    for id in &removed {
        let revoked = event(SecurityEventKind::PasskeyRevoked).subject(&id.to_string());
        audit.record_in(&mut tx, revoked).await?;
    }
    tx.commit().await?;
    Ok(Reset {
        factor,
        passkeys: removed.len(),
    })
}

/// The audit trail's row for a [`reset`] that changed something, the same from
/// the admin page and the command line.
pub async fn record_reset(
    audit: &crate::services::audit::AuditTrail,
    site: Uuid,
    user_id: Uuid,
    reset: Reset,
    by: ResetBy,
) {
    audit
        .record_on(
            site,
            "reset_second_factor",
            "user",
            user_id,
            by.actor(),
            serde_json::json!({
                "via": by.via(),
                "factor": reset.factor,
                "passkeys": reset.passkeys,
            }),
        )
        .await;
}

/// Take the account's row, so requests that change its factor go one after
/// the other. Before any lock on the factor itself, the order an erasure of
/// the account takes them in.
pub(crate) async fn lock_account(conn: &mut PgConnection, user_id: Uuid) -> Result<()> {
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}
