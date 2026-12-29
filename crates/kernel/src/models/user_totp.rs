//! The stored TOTP factor (B350): `user_totp`, one row per account.
//!
//! A row with `confirmed_at` `NULL` is an in-progress enrolment and never
//! counts as an active second factor, and [`UserTotp::find_confirmed`] is the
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
    /// When the current setup started (reset each time an unconfirmed setup restarts).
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
    pub async fn find<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user_id: Uuid,
    ) -> Result<Option<Self>> {
        Ok(sqlx::query_as("SELECT * FROM user_totp WHERE user_id = $1")
            .bind(user_id)
            .fetch_optional(executor)
            .await?)
    }

    /// The confirmed factor for `user_id`: `None` for no factor and for an
    /// unconfirmed one, which by design is not an active second factor.
    pub async fn find_confirmed<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user_id: Uuid,
    ) -> Result<Option<Self>> {
        Ok(sqlx::query_as(
            "SELECT * FROM user_totp WHERE user_id = $1 AND confirmed_at IS NOT NULL",
        )
        .bind(user_id)
        .fetch_optional(executor)
        .await?)
    }

    /// Start enrolment: store a fresh, unconfirmed secret for `user_id`,
    /// replacing an earlier unconfirmed one (and resetting `created_at` to
    /// now). `false` when the account already has a confirmed factor: that
    /// factor is never overwritten by an enrolment that may be abandoned, so
    /// replacing it means [`Self::delete`] first, then starting again.
    pub async fn start_setup(pool: &PgPool, user_id: Uuid, sealed_secret: &[u8]) -> Result<bool> {
        let result = sqlx::query(
            "INSERT INTO user_totp (user_id, secret, confirmed_at, last_used_step)
             VALUES ($1, $2, NULL, 0)
             ON CONFLICT (user_id) DO UPDATE
             SET secret = EXCLUDED.secret, last_used_step = 0, created_at = NOW()
             WHERE user_totp.confirmed_at IS NULL",
        )
        .bind(user_id)
        .bind(sealed_secret)
        .execute(pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Mark the row confirmed, provided it still holds `sealed_secret`, the
    /// secret whose code was just checked. `false` if there is no unconfirmed
    /// row with that secret (setup never started, already confirmed, or the
    /// setup was restarted with a different secret meanwhile).
    pub async fn confirm<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        user_id: Uuid,
        sealed_secret: &[u8],
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE user_totp SET confirmed_at = NOW()
             WHERE user_id = $1 AND secret = $2 AND confirmed_at IS NULL",
        )
        .bind(user_id)
        .bind(sealed_secret)
        .execute(executor)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Accept `step` as the time step just used for the confirmed factor
    /// holding `sealed_secret`, provided it is strictly greater than the
    /// stored `last_used_step`. The factor check, the comparison and the update
    /// are one statement, so two concurrent requests presenting the same step
    /// cannot both succeed (replay protection), and a step verified against a
    /// factor that has since been removed or replaced is never spent on its
    /// successor.
    pub async fn advance_step<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user_id: Uuid,
        sealed_secret: &[u8],
        step: i64,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE user_totp SET last_used_step = $3
             WHERE user_id = $1 AND secret = $2
               AND confirmed_at IS NOT NULL AND last_used_step < $3",
        )
        .bind(user_id)
        .bind(sealed_secret)
        .bind(step)
        .execute(executor)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Remove the factor and every recovery code issued for it, in one
    /// transaction. `false` if there was no factor.
    pub async fn delete(pool: &PgPool, user_id: Uuid) -> Result<bool> {
        let mut tx = pool.begin().await?;
        let deleted = Self::delete_in(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(deleted)
    }

    /// [`Self::delete`] inside the caller's transaction, so what must go with
    /// the removal commits with it.
    pub async fn delete_in(conn: &mut sqlx::PgConnection, user_id: Uuid) -> Result<bool> {
        sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        let result = sqlx::query("DELETE FROM user_totp WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
