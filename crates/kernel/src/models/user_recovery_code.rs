//! One-time TOTP recovery codes (B350): `user_recovery_codes`.
//!
//! `code_hash` is HMAC-SHA256 ([`crate::services::totp::hash_recovery_code`]),
//! never the code itself. [`UserRecoveryCode::mark_used`] is conditioned on
//! `used_at IS NULL` so a code can be consumed exactly once even under two
//! concurrent attempts with the same code.

use anyhow::Result;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// One issued recovery code.
#[derive(Clone, sqlx::FromRow)]
pub struct UserRecoveryCode {
    /// Row identifier.
    pub id: Uuid,
    /// Owning account.
    pub user_id: Uuid,
    /// HMAC-SHA256 of the code, never the code.
    pub code_hash: Vec<u8>,
    /// When this code was spent. `NULL` means still usable.
    pub used_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for UserRecoveryCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserRecoveryCode")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("code_hash", &"<redacted>")
            .field("used_at", &self.used_at)
            .finish()
    }
}

impl UserRecoveryCode {
    /// Replace every recovery code for `user_id` with `hashes`, as part of
    /// confirming an enrolment. Deletes first: a re-confirmation (setup run
    /// again, then confirmed again) must not leave the previous batch usable
    /// alongside the new one.
    ///
    /// Takes a concrete `&mut PgConnection` (rather than a generic
    /// `PgExecutor`, as the single-statement model methods do) because it
    /// runs two statements and needs to reborrow the connection for the
    /// second; a transaction's `&mut *tx` derefs to exactly this.
    pub async fn replace_all(
        conn: &mut sqlx::PgConnection,
        user_id: Uuid,
        hashes: &[Vec<u8>],
    ) -> Result<()> {
        let ids: Vec<Uuid> = (0..hashes.len()).map(|_| Uuid::new_v4()).collect();
        let user_ids = vec![user_id; hashes.len()];
        sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO user_recovery_codes (id, user_id, code_hash)
             SELECT * FROM UNNEST($1::uuid[], $2::uuid[], $3::bytea[])",
        )
        .bind(&ids)
        .bind(&user_ids)
        .bind(hashes)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Every unused code for `user_id`, for the caller to compare against
    /// (constant time, in [`crate::services::totp::recovery_code_matches`])
    /// rather than matching the hash in SQL.
    pub async fn find_unused(pool: &PgPool, user_id: Uuid) -> Result<Vec<Self>> {
        Ok(sqlx::query_as(
            "SELECT * FROM user_recovery_codes WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .fetch_all(pool)
        .await?)
    }

    /// How many unused codes `user_id` has left.
    pub async fn count_unused(pool: &PgPool, user_id: Uuid) -> Result<i64> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM user_recovery_codes WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await?;
        Ok(count)
    }

    /// Spend code `id`, provided it is still unused. `false` means another
    /// request already spent it first.
    pub async fn mark_used(pool: &PgPool, id: Uuid) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE user_recovery_codes SET used_at = NOW()
             WHERE id = $1 AND used_at IS NULL",
        )
        .bind(id)
        .execute(pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}
