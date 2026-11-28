//! One account's instance of a profile type (B292): the field values, not
//! the type definition (`content::profile_type::ProfileType` holds that).
//!
//! One row per `(user_id, profile_type)`, enforced by the table's unique
//! constraint — an account carries at most one profile of each type.
//! Deleted with the account (`ON DELETE CASCADE`) and with its type.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// One account's values for one profile type.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct UserProfile {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_type: String,
    pub fields: serde_json::Value,
    pub created: DateTime<Utc>,
    pub changed: DateTime<Utc>,
}

impl UserProfile {
    /// `user_id`'s profile of `profile_type`, if they have one.
    pub async fn find<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        user_id: Uuid,
        profile_type: &str,
    ) -> Result<Option<Self>> {
        sqlx::query_as::<_, Self>(
            "SELECT * FROM user_profile WHERE user_id = $1 AND profile_type = $2",
        )
        .bind(user_id)
        .bind(profile_type)
        .fetch_optional(executor)
        .await
        .context("failed to load a user profile")
    }

    /// Every profile `user_id` carries, in no particular order.
    pub async fn list_for_user(pool: &PgPool, user_id: Uuid) -> Result<Vec<Self>> {
        sqlx::query_as::<_, Self>("SELECT * FROM user_profile WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(pool)
            .await
            .context("failed to list a user's profiles")
    }

    /// Create `user_id`'s profile of `profile_type`, empty, if they do not
    /// already have one. A no-op (not an error) when they do: this is what a
    /// required type's auto-attachment calls, which may race a save of the
    /// same profile.
    pub async fn create_if_absent(
        pool: &PgPool,
        user_id: Uuid,
        profile_type: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO user_profile (id, user_id, profile_type, fields) \
             VALUES ($1, $2, $3, '{}'::jsonb) ON CONFLICT (user_id, profile_type) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(profile_type)
        .execute(pool)
        .await
        .context("failed to create a user profile")?;
        Ok(())
    }

    /// Create or overwrite `user_id`'s profile of `profile_type` with
    /// `fields`.
    pub async fn upsert<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        user_id: Uuid,
        profile_type: &str,
        fields: &serde_json::Value,
    ) -> Result<Self> {
        sqlx::query_as::<_, Self>(
            "INSERT INTO user_profile (id, user_id, profile_type, fields) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (user_id, profile_type) \
             DO UPDATE SET fields = EXCLUDED.fields, changed = NOW() \
             RETURNING *",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(profile_type)
        .bind(fields)
        .fetch_one(executor)
        .await
        .context("failed to save a user profile")
    }

    /// Remove `user_id`'s profile of `profile_type`. `false` when there was
    /// none.
    pub async fn delete(pool: &PgPool, user_id: Uuid, profile_type: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM user_profile WHERE user_id = $1 AND profile_type = $2")
            .bind(user_id)
            .bind(profile_type)
            .execute(pool)
            .await
            .context("failed to delete a user profile")?;
        Ok(result.rows_affected() > 0)
    }
}
