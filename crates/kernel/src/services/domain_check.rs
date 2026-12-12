//! `trovato domain check`: who would be locked out by a domain move (B391).
//!
//! Read only. Given the settings a site would run with after the move, it
//! counts the passkeys that would stop working and names every active account
//! left with no way to sign in: no password and no passkey usable under the new
//! relying party. Nothing here writes.

use anyhow::{Context, Result};
use sqlx::PgPool;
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
    // One snapshot, so an enrolment running meanwhile cannot make the totals
    // and the account list disagree. The database does the counting: only the
    // names of locked out accounts come back.
    let mut tx = pool.begin().await.context("failed to start the check")?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .context("failed to start a consistent read")?;

    // `broken` counts only passkeys that work today and would not after the
    // move; one already of another RP ID is not a new loss.
    let (total, broken): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), \
                COUNT(*) FILTER (WHERE COALESCE(NULLIF(rp_id, ''), $1) = $1 \
                                   AND $1 <> $2) \
         FROM webauthn_credentials",
    )
    .bind(current_rp_id)
    .bind(new_rp_id)
    .fetch_one(&mut *tx)
    .await
    .context("failed to count the passkeys")?;

    let locked_out: Vec<(String,)> = sqlx::query_as(
        "SELECT u.name FROM users u \
         WHERE u.pass = '' AND u.status = 1 AND u.id <> $3 \
           AND NOT EXISTS (SELECT 1 FROM webauthn_credentials c \
                           WHERE c.user_id = u.id \
                             AND COALESCE(NULLIF(c.rp_id, ''), $1) = $2) \
         ORDER BY u.name",
    )
    .bind(current_rp_id)
    .bind(new_rp_id)
    .bind(Uuid::nil())
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the accounts left without a sign in")?;
    tx.rollback().await.ok();

    Ok(DomainCheckReport {
        current_rp_id: current_rp_id.to_string(),
        new_rp_id: new_rp_id.to_string(),
        passkeys_total: usize::try_from(total).unwrap_or(0),
        passkeys_broken: usize::try_from(broken).unwrap_or(0),
        locked_out: locked_out.into_iter().map(|(n,)| n).collect(),
    })
}
