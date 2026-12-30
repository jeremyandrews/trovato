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
    /// confirming an enrolment, in one transaction: a failed insert keeps the
    /// old batch, and the user row is locked first so two overlapping
    /// replacements run one after the other and leave exactly one batch.
    pub async fn replace_all(pool: &PgPool, user_id: Uuid, hashes: &[Vec<u8>]) -> Result<()> {
        let mut tx = pool.begin().await?;
        Self::replace_all_in(&mut tx, user_id, hashes).await?;
        tx.commit().await?;
        Ok(())
    }

    /// [`Self::replace_all`] inside the caller's transaction, so the batch
    /// commits with the confirmation it belongs to.
    pub async fn replace_all_in(
        conn: &mut sqlx::PgConnection,
        user_id: Uuid,
        hashes: &[Vec<u8>],
    ) -> Result<()> {
        let ids: Vec<Uuid> = (0..hashes.len()).map(|_| Uuid::new_v4()).collect();
        let user_ids = vec![user_id; hashes.len()];
        sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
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

    /// Every unused code for `user_id` that belongs to a confirmed factor, for
    /// the caller to compare against
    /// ([`crate::services::totp::first_recovery_match`]) rather than matching
    /// the hash in SQL. Empty when the account has no confirmed factor.
    pub async fn find_unused<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user_id: Uuid,
    ) -> Result<Vec<Self>> {
        Ok(sqlx::query_as(
            "SELECT c.* FROM user_recovery_codes c
             WHERE c.user_id = $1 AND c.used_at IS NULL
               AND EXISTS (SELECT 1 FROM user_totp t
                           WHERE t.user_id = c.user_id AND t.confirmed_at IS NOT NULL)",
        )
        .bind(user_id)
        .fetch_all(executor)
        .await?)
    }

    /// How many unused codes `user_id` has left.
    pub async fn count_unused<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        user_id: Uuid,
    ) -> Result<i64> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM user_recovery_codes WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .fetch_one(executor)
        .await?;
        Ok(count)
    }

    /// Spend code `id`, provided it is still unused and its account still has a
    /// confirmed factor. `false` means another
    /// request already spent it first.
    pub async fn mark_used<'e>(executor: impl sqlx::PgExecutor<'e>, id: Uuid) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE user_recovery_codes SET used_at = NOW()
             WHERE id = $1 AND used_at IS NULL
               AND EXISTS (SELECT 1 FROM user_totp t
                           WHERE t.user_id = user_recovery_codes.user_id
                             AND t.confirmed_at IS NOT NULL)",
        )
        .bind(id)
        .execute(executor)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}
