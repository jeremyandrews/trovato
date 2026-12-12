//! `trovato domain check`: who would be locked out by a domain move (B391).
//!
//! Read only. Given the settings a site would run with after the move, it
//! counts the passkeys that would stop working and names every active account
//! left with no way to sign in: no password and no passkey usable under the new
//! relying party. Nothing here writes.

use anyhow::{Context, Result};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

/// What a move would do to passkeys and accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainCheckReport {
    /// The RP ID passkeys are bound to now.
    pub current_rp_id: String,
    /// The RP ID the new settings give.
    pub new_rp_id: String,
    /// Passkeys registered in total.
    pub passkeys_total: usize,
    /// Passkeys that would stop working.
    pub passkeys_broken: usize,
    /// Active accounts with no password and no passkey usable under the new
    /// settings, by username.
    pub locked_out: Vec<String>,
}

impl DomainCheckReport {
    /// The process exit code: 1 when anyone would be locked out.
    pub fn exit_code(&self) -> i32 {
        i32::from(!self.locked_out.is_empty())
    }

    /// The report as the command prints it.
    pub fn render(&self) -> String {
        let mut out = format!(
            "Passkey RP ID now: {}\nPasskey RP ID after the move: {}\n",
            self.current_rp_id, self.new_rp_id
        );
        out.push_str(&format!(
            "{} of {} passkeys would stop working.\n",
            self.passkeys_broken, self.passkeys_total
        ));
        if self.locked_out.is_empty() {
            out.push_str("No account would be left without a way to sign in.\n");
        } else {
            out.push_str(&format!(
                "{} accounts would have no working sign in (no password, no usable passkey):\n",
                self.locked_out.len()
            ));
            for name in &self.locked_out {
                out.push_str(&format!("  {name}\n"));
            }
        }
        out
    }
}

/// Run the check. `current_rp_id` is the RP ID of the configuration the site
/// runs today; `new_rp_id` the one it would run with. A credential not yet
/// backfilled (`rp_id = ''`) counts as registered under `current_rp_id`.
///
/// # Errors
///
/// A database error.
pub async fn check(
    pool: &PgPool,
    current_rp_id: &str,
    new_rp_id: &str,
) -> Result<DomainCheckReport> {
    let credentials: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT user_id, rp_id FROM webauthn_credentials")
            .fetch_all(pool)
            .await
            .context("failed to read the passkeys")?;
    let mut working: HashSet<Uuid> = HashSet::new();
    let mut broken = 0;
    for (user_id, rp_id) in &credentials {
        let effective = if rp_id.is_empty() {
            current_rp_id
        } else {
            rp_id.as_str()
        };
        if effective == new_rp_id {
            working.insert(*user_id);
        } else {
            broken += 1;
        }
    }

    let passwordless: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM users WHERE pass = '' AND status = 1 AND id <> $1 ORDER BY name",
    )
    .bind(Uuid::nil())
    .fetch_all(pool)
    .await
    .context("failed to read the passwordless accounts")?;
    let locked_out = passwordless
        .into_iter()
        .filter(|(id, _)| !working.contains(id))
        .map(|(_, name)| name)
        .collect();

    Ok(DomainCheckReport {
        current_rp_id: current_rp_id.to_string(),
        new_rp_id: new_rp_id.to_string(),
        passkeys_total: credentials.len(),
        passkeys_broken: broken,
        locked_out,
    })
}
