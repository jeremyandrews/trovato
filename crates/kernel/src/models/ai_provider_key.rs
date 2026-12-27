//! Stored AI provider keys (B607): `ai_provider_key`, one sealed key per
//! provider of one site.
//!
//! This module moves sealed bytes only. Sealing, opening and deciding which
//! key a provider uses are `AiProviderService`'s
//! ([`crate::services::ai_provider`]); nothing else reads `sealed`.

use std::collections::HashMap;

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

/// One provider's sealed key.
#[derive(Clone, sqlx::FromRow)]
pub struct AiProviderKey {
    /// The site the provider belongs to.
    pub tenant_id: Uuid,
    /// The provider's id in that site's `ai_providers`.
    pub provider_id: String,
    /// The key, sealed under `SecretBox`. Never the plain key.
    pub sealed: Vec<u8>,
    /// The key's last four characters, empty for a key too short to show any.
    pub last_four: String,
    /// Which `ENCRYPTION_KEY` sealed the row
    /// ([`crate::secret_box::SecretBox::key_id`]).
    pub sealed_with: String,
    /// When the key was set.
    pub set_at: chrono::DateTime<chrono::Utc>,
}

impl std::fmt::Debug for AiProviderKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiProviderKey")
            .field("tenant_id", &self.tenant_id)
            .field("provider_id", &self.provider_id)
            .field("sealed", &"<redacted>")
            .field("set_at", &self.set_at)
            .finish_non_exhaustive()
    }
}

impl AiProviderKey {
    /// The stored key of `tenant_id`'s provider `provider_id`.
    pub async fn find(pool: &PgPool, tenant_id: Uuid, provider_id: &str) -> Result<Option<Self>> {
        sqlx::query_as("SELECT * FROM ai_provider_key WHERE tenant_id = $1 AND provider_id = $2")
            .bind(tenant_id)
            .bind(provider_id)
            .fetch_optional(pool)
            .await
            .context("failed to read an AI provider key")
    }

    /// Every stored key of `tenant_id`, by provider id.
    pub async fn of_site(pool: &PgPool, tenant_id: Uuid) -> Result<HashMap<String, Self>> {
        let rows: Vec<Self> = sqlx::query_as("SELECT * FROM ai_provider_key WHERE tenant_id = $1")
            .bind(tenant_id)
            .fetch_all(pool)
            .await
            .context("failed to read the AI provider keys")?;
        Ok(rows
            .into_iter()
            .map(|row| (row.provider_id.clone(), row))
            .collect())
    }

    /// Store a sealed key, replacing the provider's earlier one.
    pub async fn put<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        tenant_id: Uuid,
        provider_id: &str,
        sealed: &[u8],
        last_four: &str,
        sealed_with: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO ai_provider_key (tenant_id, provider_id, sealed, last_four, sealed_with)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, provider_id) DO UPDATE
             SET sealed = EXCLUDED.sealed, last_four = EXCLUDED.last_four,
                 sealed_with = EXCLUDED.sealed_with, set_at = NOW()",
        )
        .bind(tenant_id)
        .bind(provider_id)
        .bind(sealed)
        .bind(last_four)
        .bind(sealed_with)
        .execute(executor)
        .await
        .context("failed to store an AI provider key")?;
        Ok(())
    }

    /// Remove a provider's stored key, if it has one.
    pub async fn delete<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        tenant_id: Uuid,
        provider_id: &str,
    ) -> Result<()> {
        sqlx::query("DELETE FROM ai_provider_key WHERE tenant_id = $1 AND provider_id = $2")
            .bind(tenant_id)
            .bind(provider_id)
            .execute(executor)
            .await
            .context("failed to delete an AI provider key")?;
        Ok(())
    }

    /// Remove the stored keys that `providers`, the site's new `ai_providers`
    /// value, leaves without a use: a provider that is gone, and one that now
    /// names an environment variable. Whatever writes the setting calls this,
    /// so a provider deleted by a config import loses its key as one deleted
    /// on its page does.
    ///
    /// A value that is not a list of providers keeps none: no provider can be
    /// read from it.
    pub async fn keep_only_used<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        tenant_id: Uuid,
        providers: &serde_json::Value,
    ) -> Result<()> {
        let used: Vec<String> = providers
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["api_key_env"].as_str().is_none_or(|name| name.is_empty()))
            .filter_map(|p| p["id"].as_str().map(str::to_string))
            .collect();
        sqlx::query("DELETE FROM ai_provider_key WHERE tenant_id = $1 AND provider_id <> ALL($2)")
            .bind(tenant_id)
            .bind(&used)
            .execute(executor)
            .await
            .context("failed to delete unused AI provider keys")?;
        Ok(())
    }
}
