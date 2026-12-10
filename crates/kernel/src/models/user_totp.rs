//! The stored TOTP factor (B350): `user_totp`, one row per account.
//!
//! A row with `confirmed_at` `NULL` is an in-progress enrolment and never
//! counts as an active second factor — [`UserTotp::find_confirmed`] is the
//! only read a route should trust to answer "does this account have TOTP?".
//! `secret` is sealed under [`crate::secret_box::SecretBox`]
//! ([`crate::services::totp`]), never the plain secret.

use anyhow::Result;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// One account's TOTP enrolment, confirmed or not.
#[derive(Clone, sqlx::FromRow)]
pub struct UserTotp {
    /// The owning account. Primary key: one factor per account.
    pub user_id: Uuid,
    /// The TOTP secret, sealed under `SecretBox` with `user_id` as associated
    /// data. Never the plain secret.
    pub secret: Vec<u8>,
    /// When the enrolment was confirmed with a correct code. `NULL` means
    /// setup started but was never completed.
    pub confirmed_at: Option<DateTime<Utc>>,
    /// The time step of the last code accepted, for replay protection
    /// ([`Self::advance_step`]). `0` before any code has been accepted.
    pub last_used_step: i64,
    /// When setup started.
    pub created_at: DateTime<Utc>,
}

impl std::fmt::Debug for UserTotp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserTotp")
            .field("user_id", &self.user_id)
            .field("secret", &"<redacted>")
            .field("confirmed_at", &self.confirmed_at)
            .field("last_used_step", &self.last_used_step)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl UserTotp {
    /// The row for `user_id`, confirmed or not.
    pub async fn find(pool: &PgPool, user_id: Uuid) -> Result<Option<Self>> {
        Ok(sqlx::query_as("SELECT * FROM user_totp WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await?)
    }

    /// The confirmed factor for `user_id` — `None` for no factor and for an
    /// unconfirmed one, which by design is not an active second factor.
    pub async fn find_confirmed(pool: &PgPool, user_id: Uuid) -> Result<Option<Self>> {
        Ok(sqlx::query_as(
            "SELECT * FROM user_totp WHERE user_id = $1 AND confirmed_at IS NOT NULL",
        )
        .bind(user_id)
        .fetch_optional(pool)
        .await?)
    }

    /// Start (or restart) enrolment: replace any row for `user_id` with a
    /// fresh, unconfirmed secret. A fresh call always wins — re-running setup
    /// after a confirmed factor drops that factor's protection until the new
    /// one is confirmed, matching the passkey "start over" shape (nothing is
    /// removed from the account's access until the replacement is proven to
    /// work... except here there is only ever one TOTP factor, so the old
    /// secret stops being checkable the moment this runs).
    pub async fn start_setup(pool: &PgPool, user_id: Uuid, sealed_secret: &[u8]) -> Result<()> {
        sqlx::query(
            "INSERT INTO user_totp (user_id, secret, confirmed_at, last_used_step)
             VALUES ($1, $2, NULL, 0)
             ON CONFLICT (user_id) DO UPDATE
             SET secret = EXCLUDED.secret, confirmed_at = NULL, last_used_step = 0",
        )
        .bind(user_id)
        .bind(sealed_secret)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Mark the row confirmed. `false` if there is no unconfirmed row for
    /// `user_id` to confirm (setup was never started, or already confirmed).
    pub async fn confirm<'e, E: sqlx::PgExecutor<'e>>(executor: E, user_id: Uuid) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE user_totp SET confirmed_at = NOW()
             WHERE user_id = $1 AND confirmed_at IS NULL",
        )
        .bind(user_id)
        .execute(executor)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Accept `step` as the time step just used, provided it is strictly
    /// greater than the stored `last_used_step` — the comparison and the
    /// update happen in the one statement, so two concurrent requests
    /// presenting the same step cannot both succeed (replay protection).
    pub async fn advance_step(pool: &PgPool, user_id: Uuid, step: i64) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE user_totp SET last_used_step = $2
             WHERE user_id = $1 AND last_used_step < $2",
        )
        .bind(user_id)
        .bind(step)
        .execute(pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Remove the factor. `false` if there was none.
    pub async fn delete<'e, E: sqlx::PgExecutor<'e>>(executor: E, user_id: Uuid) -> Result<bool> {
        let result = sqlx::query("DELETE FROM user_totp WHERE user_id = $1")
            .bind(user_id)
            .execute(executor)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
