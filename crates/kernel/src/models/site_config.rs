//! Site configuration model for installation status and site settings.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::services::standard_menus::APART_KEY;
use crate::theme::default_tiles::PLACED_KEY;

/// Site configuration record.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct SiteConfig {
    /// Configuration key.
    pub key: String,

    /// Configuration value (JSON).
    pub value: serde_json::Value,

    /// When this config was last updated.
    pub updated: chrono::DateTime<chrono::Utc>,
}

/// Site setting naming what happens to the metadata of an uploaded image:
/// `strip` (the default when absent), `uploader_choice` or `keep`.
pub const FILE_METADATA_POLICY_KEY: &str = "file_metadata_policy";

/// Site setting (boolean, default false): keep the location in the metadata of
/// an image the site keeps metadata of.
pub const FILE_METADATA_KEEP_LOCATION_KEY: &str = "file_metadata_keep_location";

/// Site setting naming who may create an account.
pub const USER_REGISTRATION_KEY: &str = "user_registration";

/// The boolean this setting replaces.
///
/// Read as a fallback so a site that opened registration through config import —
/// the only way it could be done — keeps working, and cleared the first time the
/// admin form saves, so the two cannot disagree afterwards.
pub const LEGACY_REGISTRATION_KEY: &str = "allow_user_registration";

/// Who may create an account.
///
/// The admin form offered three modes (open, admin_only, closed) and saved them,
/// while the register route gated on the unrelated boolean
/// `allow_user_registration` — so the selector changed nothing and the only way to
/// open registration was a config import of the boolean. This is the one key now,
/// and the route honours it.
///
/// Two modes rather than three: `admin_only` and `closed` differed in wording
/// only. Both close the public register route, and neither can stop an
/// administrator creating an account, which is the one account-creation path that
/// has to keep working. A stored `closed` still reads as closed to the public.
///
/// The third mode is registration *with approval* (B156, Drupal's "Visitors,
/// but administrator approval is required"): the public route is open, and an
/// account it creates stays blocked, even once its address is confirmed, until
/// an administrator activates it on its edit form. The blocked accounts on
/// `/admin/people` are the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationMode {
    /// Anyone may register at `/user/register`.
    Open,
    /// Anyone may apply at `/user/register`; an administrator activates.
    Approval,
    /// Only an administrator creates accounts; the public route is closed.
    AdminOnly,
}

impl RegistrationMode {
    /// The stored value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Approval => "approval",
            Self::AdminOnly => "admin_only",
        }
    }

    /// Whether the public registration route is available.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::Approval)
    }

    /// Whether an account the public route creates waits for an administrator.
    pub fn needs_approval(self) -> bool {
        matches!(self, Self::Approval)
    }

    /// The mode a stored or submitted value names, if it names one.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "approval" => Some(Self::Approval),
            // `closed` is accepted and means closed; see the type docs.
            "admin_only" | "closed" => Some(Self::AdminOnly),
            _ => None,
        }
    }

    /// Resolve the mode from the two settings' raw values.
    ///
    /// Precedence: an explicit `user_registration` wins; otherwise the legacy
    /// boolean decides; otherwise closed. An unrecognised mode string is closed
    /// too — with registration, the safe direction for a value nobody can parse is
    /// "not open".
    ///
    /// Split from the database read so the precedence is testable without one.
    pub fn resolve(
        configured: Option<&serde_json::Value>,
        legacy: Option<&serde_json::Value>,
    ) -> Self {
        if let Some(value) = configured.and_then(|v| v.as_str()) {
            return match Self::parse(value) {
                Some(mode) => mode,
                None => {
                    tracing::warn!(
                        %value,
                        "unrecognised {USER_REGISTRATION_KEY}; treating registration as closed"
                    );
                    Self::AdminOnly
                }
            };
        }

        if legacy.and_then(|v| v.as_bool()) == Some(true) {
            return Self::Open;
        }

        Self::AdminOnly
    }

    /// Load the effective mode.
    pub async fn load(pool: &PgPool) -> Self {
        let configured = SiteConfig::get(pool, USER_REGISTRATION_KEY)
            .await
            .ok()
            .flatten();
        let legacy = SiteConfig::get(pool, LEGACY_REGISTRATION_KEY)
            .await
            .ok()
            .flatten();

        Self::resolve(configured.as_ref(), legacy.as_ref())
    }

    /// Store the mode, and drop the boolean it supersedes.
    ///
    /// Clearing the legacy key is the migration: after one save there is one
    /// setting, and a stale `allow_user_registration` cannot contradict it.
    pub async fn save(self, pool: &PgPool) -> Result<()> {
        SiteConfig::set(
            pool,
            USER_REGISTRATION_KEY,
            serde_json::json!(self.as_str()),
        )
        .await?;
        SiteConfig::delete(pool, LEGACY_REGISTRATION_KEY).await?;
        Ok(())
    }
}

/// Purge the CDN for a `site_config` write to `key`, unless it is state
/// rather than configuration ([`crate::config_storage::RUNTIME_STATE_KEYS`])
/// or a plugin variable (`plugin.<name>.<key>`, often written from cron: out
/// of scope for B303, see the prompt's "Out of scope").
///
/// Every other key renders on every page (the front page path, a feature
/// flag read while building chrome, and so on), so it purges `site`.
///
/// `pub(crate)` so a caller that writes through [`SiteConfig::set_in`] on its
/// own transaction (one that must purge only after its own commit, as
/// [`crate::timer::save_settings_recorded`] does) can call this directly
/// rather than duplicate the same exclusion rule.
/// Tell every server a `site_config` row changed: each drops its in-memory
/// site config (the front page path), and for a key the theme map is built
/// from, rebuilds that map too (`theme::choice::is_theme_key`).
pub(crate) fn bump_for_key(key: &str) {
    if matches!(key, "ai_switch" | "ai_providers") {
        crate::services::ai_switch::invalidate();
    }
    if key == crate::services::ai_profile::CONFIG_KEY {
        crate::services::ai_profile::invalidate();
    }
    if matches!(key, "site_name" | "site_mail") {
        crate::services::mail_worker::forget_senders();
    }
    // A human check provider's description may read its variables.
    crate::services::human_check::forget(key);
    crate::cache::generation::bump(crate::cache::generation::CacheKind::SiteConfig);
    if crate::theme::choice::is_theme_key(key) {
        crate::cache::generation::bump(crate::cache::generation::CacheKind::Themes);
    }
}

pub(crate) fn purge_for_key(key: &str) {
    if key.starts_with("plugin.") || crate::config_storage::RUNTIME_STATE_KEYS.contains(&key) {
        return;
    }
    crate::edge_cache::purge([crate::edge_cache::tags::SITE]);
}

/// The per site keys a site role may write (`docs/design/hosted-tenancy.md`,
/// "Per-site settings"): the site's theme choice. Every key not listed here
/// or matched by [`SITE_ROLE_KEY_PREFIXES`] is written by a network
/// administrator only, `themes_extra`, `themes_offered`,
/// `theme_network_default`, `theme_admin` and `theme_css.*` among them. The
/// site roles of hosted tenancy part BG4i read this list; until they exist
/// only a network administrator writes any site's keys.
pub const SITE_ROLE_KEYS: &[&str] = &[crate::theme::registry::DEFAULT_THEME_KEY];

/// Key prefixes a site role may write: its settings for each theme.
pub const SITE_ROLE_KEY_PREFIXES: &[&str] = &[crate::theme::choice::SETTINGS_PREFIX];

impl SiteConfig {
    /// Whether a site role may write `key` for its own site.
    pub fn site_role_may_write(key: &str) -> bool {
        SITE_ROLE_KEYS.contains(&key)
            || SITE_ROLE_KEY_PREFIXES.iter().any(|prefix| {
                key.strip_prefix(prefix)
                    .is_some_and(|rest| !rest.is_empty())
            })
    }

    /// A tenant's own value for `key`, exactly as stored: never the default
    /// tenant's value when the tenant has none, and never an `env:` or
    /// `literal:` reference resolved, for the default tenant too. A single
    /// per site theme key is read through this (the theme map reads every
    /// theme row in one query, `theme::choice::read_rows`, with the same
    /// rule).
    pub async fn get_own_for_tenant<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        key: &str,
        tenant_id: uuid::Uuid,
    ) -> Result<Option<serde_json::Value>> {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2",
        )
        .bind(key)
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .context("failed to get a tenant's own site config")
    }

    /// The value the current site itself stores for `key`: a hosted site's own
    /// row on its own host and in its jobs, the network's everywhere else, and
    /// never the network's in place of a site's. Every AI setting is read this
    /// way: each site pays for its own AI.
    pub async fn get_own_here<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        key: &str,
    ) -> Result<Option<serde_json::Value>> {
        Self::get_own_for_tenant(pool, key, crate::tenant_scope::write_tenant()).await
    }

    /// Store the current site's own value for `key`: the other half of
    /// [`Self::get_own_here`].
    pub async fn set_here(pool: &PgPool, key: &str, value: serde_json::Value) -> Result<()> {
        Self::set_for_tenant(pool, key, value, crate::tenant_scope::write_tenant()).await
    }

    /// Get a configuration value by key (default tenant).
    pub async fn get<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        key: &str,
    ) -> Result<Option<serde_json::Value>> {
        Self::get_for_tenant(pool, key, crate::models::tenant::DEFAULT_TENANT_ID).await
    }

    /// Get a configuration value by key for a specific tenant.
    ///
    /// Falls back to the default tenant if the key is not found
    /// for the requested tenant. One statement either way: the tenant's own
    /// row is preferred over the default tenant's in the same read.
    pub async fn get_for_tenant<'e>(
        pool: impl sqlx::PgExecutor<'e>,
        key: &str,
        tenant_id: uuid::Uuid,
    ) -> Result<Option<serde_json::Value>> {
        let default = crate::models::tenant::DEFAULT_TENANT_ID;
        if tenant_id == default {
            return sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT value FROM site_config WHERE key = $1 AND tenant_id = $2",
            )
            .bind(key)
            .bind(tenant_id)
            .fetch_optional(pool)
            .await
            .context("failed to get site config");
        }
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT value FROM site_config WHERE key = $1 AND tenant_id IN ($2, $3) \
             ORDER BY tenant_id = $2 DESC LIMIT 1",
        )
        .bind(key)
        .bind(tenant_id)
        .bind(default)
        .fetch_optional(pool)
        .await
        .context("failed to get a tenant's site config")
    }

    /// Set a configuration value (default tenant).
    pub async fn set(pool: &PgPool, key: &str, value: serde_json::Value) -> Result<()> {
        Self::set_for_tenant(pool, key, value, crate::models::tenant::DEFAULT_TENANT_ID).await
    }

    /// Set a configuration value for a specific tenant.
    pub async fn set_for_tenant(
        pool: &PgPool,
        key: &str,
        value: serde_json::Value,
        tenant_id: uuid::Uuid,
    ) -> Result<()> {
        let unused_keys = (key == "ai_providers").then(|| value.clone());
        Self::set_in(pool, key, value, tenant_id).await?;
        if let Some(providers) = unused_keys {
            crate::models::AiProviderKey::keep_only_used(pool, tenant_id, &providers).await?;
        }
        bump_for_key(key);
        purge_for_key(key);

        Ok(())
    }

    /// [`Self::set`] on `executor` (a transaction the caller commits),
    /// without telling the other servers: the caller bumps
    /// `CacheKind::SiteConfig` once the write has committed.
    ///
    /// Every write of a hosted site's setting passes here, so this is where a
    /// provider a site may not have (`ai_provider::check_site_providers`) is
    /// refused, whichever form, call or import it came from.
    pub(crate) async fn set_in<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        key: &str,
        value: serde_json::Value,
        tenant_id: uuid::Uuid,
    ) -> Result<()> {
        if key == "ai_providers" && tenant_id != crate::models::tenant::DEFAULT_TENANT_ID {
            crate::services::ai_provider::check_site_providers(&value)?;
        }
        // Another label of the privacy notice than the one held records when,
        // in the statement that stores it; a first label records nothing.
        let sql = if key == PRIVACY_NOTICE_VERSION_KEY {
            r#"
            WITH held AS (
                SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2
            ), changed AS (
                INSERT INTO site_config (tenant_id, key, value, updated)
                SELECT $1, 'privacy_notice_changed',
                       to_jsonb(extract(epoch FROM NOW())::bigint), NOW()
                FROM held WHERE held.value <> $3
                ON CONFLICT (tenant_id, key)
                DO UPDATE SET value = EXCLUDED.value, updated = NOW()
            )
            INSERT INTO site_config (tenant_id, key, value, updated)
            VALUES ($1, $2, $3, NOW())
            ON CONFLICT (tenant_id, key) DO UPDATE SET value = $3, updated = NOW()
            "#
        } else {
            r#"
            INSERT INTO site_config (tenant_id, key, value, updated)
            VALUES ($1, $2, $3, NOW())
            ON CONFLICT (tenant_id, key) DO UPDATE SET value = $3, updated = NOW()
            "#
        };
        sqlx::query(sql)
            .bind(tenant_id)
            .bind(key)
            .bind(value)
            .execute(executor)
            .await
            .context("failed to set site config")?;

        Ok(())
    }

    /// Get a config value with secret reference resolution.
    ///
    /// String values prefixed with `env:` are resolved from environment
    /// variables at read time. The prefix `literal:` escapes the `env:` prefix
    /// for values that literally start with `env:`.
    ///
    /// Examples:
    /// - `"env:OPENAI_API_KEY"` → reads `OPENAI_API_KEY` from env
    /// - `"literal:env:NOT_A_SECRET"` → returns `"env:NOT_A_SECRET"`
    /// - `"plain value"` → returns `"plain value"` unchanged
    pub async fn get_resolved(pool: &PgPool, key: &str) -> Result<Option<serde_json::Value>> {
        let value = Self::get(pool, key).await?;
        Ok(value.map(Self::resolve_secret_refs))
    }

    /// [`Self::get_resolved`] for a specific tenant.
    ///
    /// `env:`/`literal:` resolution applies only for the default tenant: a
    /// site's own value is returned exactly as stored, even if it happens to
    /// start with `env:`, so a site role can never read a process
    /// environment variable by typing the right prefix into a per-site
    /// field. A non-default tenant with no row of its own falls back to the
    /// default tenant's value (via [`Self::get_for_tenant`]), and that is
    /// returned unresolved too: a network secret reference is never resolved
    /// into a site's read (`docs/design/hosted-tenancy.md`, "Per-site
    /// settings"). Network-only keys are read through [`Self::get_resolved`].
    pub async fn get_resolved_for_tenant(
        pool: &PgPool,
        key: &str,
        tenant_id: uuid::Uuid,
    ) -> Result<Option<serde_json::Value>> {
        let value = Self::get_for_tenant(pool, key, tenant_id).await?;
        if tenant_id == crate::models::tenant::DEFAULT_TENANT_ID {
            Ok(value.map(Self::resolve_secret_refs))
        } else {
            Ok(value)
        }
    }

    /// Resolve secret references in a JSON value.
    ///
    /// Recursively processes strings with `env:` and `literal:` prefixes.
    /// Non-string values are returned unchanged.
    fn resolve_secret_refs(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::String(s) => {
                serde_json::Value::String(Self::resolve_secret_string(&s))
            }
            serde_json::Value::Object(map) => {
                let resolved: serde_json::Map<String, serde_json::Value> = map
                    .into_iter()
                    .map(|(k, v)| (k, Self::resolve_secret_refs(v)))
                    .collect();
                serde_json::Value::Object(resolved)
            }
            serde_json::Value::Array(arr) => {
                serde_json::Value::Array(arr.into_iter().map(Self::resolve_secret_refs).collect())
            }
            other => other,
        }
    }

    /// Resolve a single string value's secret reference.
    fn resolve_secret_string(s: &str) -> String {
        if let Some(var_name) = s.strip_prefix("env:") {
            // Read from environment variable
            std::env::var(var_name).unwrap_or_else(|_| {
                tracing::warn!(var = var_name, "secret config references missing env var");
                String::new()
            })
        } else if let Some(rest) = s.strip_prefix("literal:") {
            // Escape mechanism: strip the literal: prefix and return the rest
            rest.to_string()
        } else {
            s.to_string()
        }
    }

    /// Check if the site is installed.
    /// Delete a setting (default tenant only, every caller today deletes a
    /// network-only key; a site's own row, if one could exist, is untouched).
    ///
    /// Used when one key supersedes another, so a site is not left with two
    /// settings that can disagree.
    pub async fn delete(pool: &PgPool, key: &str) -> Result<bool> {
        let deleted = Self::delete_in(pool, key).await?;
        if key == "ai_providers" {
            let site = crate::models::tenant::DEFAULT_TENANT_ID;
            crate::models::AiProviderKey::keep_only_used(pool, site, &serde_json::Value::Null)
                .await?;
        }
        bump_for_key(key);
        purge_for_key(key);

        Ok(deleted)
    }

    /// [`Self::delete`] on `executor` (a transaction the caller commits),
    /// without telling the other servers: the caller bumps
    /// `CacheKind::SiteConfig` and purges once the write has committed, as
    /// [`Self::set_in`] documents.
    pub(crate) async fn delete_in<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        key: &str,
    ) -> Result<bool> {
        Self::delete_own_in(executor, key, crate::models::tenant::DEFAULT_TENANT_ID).await
    }

    /// [`Self::delete_in`] for a hosted site's own row, so the site shows
    /// what it inherits again, or nothing. The time the privacy notice changed
    /// goes with its label.
    pub(crate) async fn delete_own_in<'e, E: sqlx::PgExecutor<'e>>(
        executor: E,
        key: &str,
        tenant_id: uuid::Uuid,
    ) -> Result<bool> {
        let keys: &[&str] = if key == PRIVACY_NOTICE_VERSION_KEY {
            &[PRIVACY_NOTICE_VERSION_KEY, PRIVACY_NOTICE_CHANGED_KEY]
        } else {
            &[key]
        };
        let result = sqlx::query("DELETE FROM site_config WHERE key = ANY($1) AND tenant_id = $2")
            .bind(keys)
            .bind(tenant_id)
            .execute(executor)
            .await
            .context("failed to delete site config")?;

        Ok(result.rows_affected() > 0)
    }

    pub async fn is_installed(pool: &PgPool) -> Result<bool> {
        let value = Self::get(pool, "installed").await?;
        Ok(value.map(|v| v.as_bool().unwrap_or(false)).unwrap_or(false))
    }

    /// Mark the site as installed.
    pub async fn mark_installed(pool: &PgPool) -> Result<()> {
        Self::set(pool, "installed", serde_json::json!(true)).await
    }

    /// The network's own site name (the default tenant's row), whatever the
    /// scope: for the network's settings form and boot. A page, mail or
    /// prompt naming the site reads [`Self::site_name_here`].
    pub async fn site_name<'e>(pool: impl sqlx::PgExecutor<'e>) -> Result<String> {
        let value =
            Self::get_own_for_tenant(pool, "site_name", crate::models::tenant::DEFAULT_TENANT_ID)
                .await?;
        Ok(value
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "Trovato".to_string()))
    }

    /// `key` as the current scope shows it (BG52a): on a site's own host, or
    /// in a job of a site, the site's own row of a [`SITE_SHOWN_KEYS`] key
    /// when it has one, else the network's; everywhere else, and for every
    /// other key, the network's row exactly as [`Self::site_name`] reads it,
    /// one statement either way.
    async fn shown_here<'e>(
        executor: impl sqlx::PgExecutor<'e>,
        key: &str,
    ) -> Result<Option<serde_json::Value>> {
        let default = crate::models::tenant::DEFAULT_TENANT_ID;
        let tenant = crate::tenant_scope::site_host_tenant()
            .filter(|_| SITE_SHOWN_KEYS.contains(&key))
            .unwrap_or(default);
        Self::get_for_tenant(executor, key, tenant).await
    }

    /// The site name the current request or job shows: a site's own on its
    /// host or in its job, else the network's, in one statement. What every
    /// page, mail and prompt naming the site reads; [`Self::site_name`] is
    /// the network's own, for the network's settings form.
    pub async fn site_name_here<'e>(pool: impl sqlx::PgExecutor<'e>) -> Result<String> {
        Ok(Self::shown_here(pool, "site_name")
            .await?
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "Trovato".to_string()))
    }

    /// The slogan the current request or job shows, as
    /// [`Self::site_name_here`] reads the name.
    pub async fn site_slogan_here(pool: &PgPool) -> Result<String> {
        Ok(Self::shown_here(pool, "site_slogan")
            .await?
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default())
    }

    /// Set the site name.
    pub async fn set_site_name(pool: &PgPool, name: &str) -> Result<()> {
        Self::set(pool, "site_name", serde_json::json!(name)).await
    }

    /// The network's own site slogan; see [`Self::site_slogan_here`].
    pub async fn site_slogan(pool: &PgPool) -> Result<String> {
        let value = Self::get(pool, "site_slogan").await?;
        Ok(value
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default())
    }

    /// Set the site slogan.
    pub async fn set_site_slogan(pool: &PgPool, slogan: &str) -> Result<()> {
        Self::set(pool, "site_slogan", serde_json::json!(slogan)).await
    }

    /// Get the site email.
    pub async fn site_mail(pool: &PgPool) -> Result<String> {
        let value = Self::get(pool, "site_mail").await?;
        Ok(value
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default())
    }

    /// Set the site email.
    pub async fn set_site_mail(pool: &PgPool, mail: &str) -> Result<()> {
        Self::set(pool, "site_mail", serde_json::json!(mail)).await
    }

    /// Get the front page path.
    pub async fn front_page(pool: &PgPool) -> Result<Option<String>> {
        let value = Self::get(pool, "site_front_page").await?;
        Ok(value
            .and_then(|v| v.as_str().map(String::from))
            .filter(|s| !s.is_empty()))
    }

    /// Set the front page path (e.g., "/item/{uuid}").
    pub async fn set_front_page(pool: &PgPool, path: &str) -> Result<()> {
        Self::set(pool, "site_front_page", serde_json::json!(path)).await
    }

    /// Get several configuration values by key, in one query (default tenant).
    ///
    /// A key with no stored value is simply absent from the map: the caller
    /// applies its own default, as [`Self::get`] callers do. Built for a
    /// handler that used to call [`Self::get`] once per key on every request
    /// (`/robots.txt` and its nine keys): one round trip rather than nine.
    pub async fn get_many(
        pool: &PgPool,
        keys: &[&str],
    ) -> Result<std::collections::HashMap<String, serde_json::Value>> {
        if keys.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT key, value FROM site_config WHERE key = ANY($1) AND tenant_id = $2",
        )
        .bind(keys)
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .fetch_all(pool)
        .await
        .context("failed to get several site configs")?;
        Ok(rows.into_iter().collect())
    }

    /// Get all configuration as a map (default tenant).
    ///
    /// Explicitly scoped rather than an unfiltered `SELECT`: once a second
    /// tenant can hold a row for the same key (the composite `(tenant_id,
    /// key)` primary key), an unfiltered read would mix every tenant's rows
    /// into one map keyed by `key` alone, silently dropping whichever row a
    /// `HashMap` collected last.
    pub async fn all(
        pool: &PgPool,
    ) -> Result<std::collections::HashMap<String, serde_json::Value>> {
        let configs = sqlx::query_as::<_, SiteConfig>(
            "SELECT key, value, updated FROM site_config WHERE tenant_id = $1",
        )
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .fetch_all(pool)
        .await
        .context("failed to get all site configs")?;

        Ok(configs.into_iter().map(|c| (c.key, c.value)).collect())
    }

    /// [`Self::all`] as the current request's pages show it: on a site's own
    /// host, the site's own [`SITE_SHOWN_KEYS`] over the network's settings,
    /// read in the one statement a single site's read costs (hosted tenancy
    /// part 11). Everywhere else, [`Self::all`]. No other key of the site's
    /// is read, so a site row can never change a network setting, but for the
    /// tiles the site was given (`theme::default_tiles::PLACED_KEY`), which
    /// say whether one of them draws its main menu, whether its `account` menu
    /// is one of its own (`services::standard_menus::APART_KEY`), and its AI
    /// settings ([`AI_CONFIG_KEYS`]), which are the site's own or absent, never
    /// the network's. The network's AI switch, which still decides above the
    /// site's, is the one exception and comes under [`NETWORK_AI_SWITCH_KEY`].
    pub async fn all_shown_here(
        pool: &PgPool,
    ) -> Result<std::collections::HashMap<String, serde_json::Value>> {
        let Some(site) = crate::tenant_scope::site_host_tenant() else {
            return Self::all(pool).await;
        };
        let rows = sqlx::query_as::<_, (Uuid, String, serde_json::Value)>(
            "SELECT tenant_id, key, value FROM site_config \
             WHERE tenant_id = $1 OR (tenant_id = $2 AND key = ANY($3))",
        )
        .bind(crate::models::tenant::DEFAULT_TENANT_ID)
        .bind(site)
        .bind([SITE_SHOWN_KEYS, &[PLACED_KEY, APART_KEY], AI_CONFIG_KEYS].concat())
        .fetch_all(pool)
        .await
        .context("failed to get the site configs shown here")?;
        let (own, network): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|(tenant, _, _)| *tenant == site);
        // A venue is a place, the tiles given are a site's own record, each
        // site pays for its own AI, and each is its own controller, with its
        // own privacy notice: a site never shows the network's.
        Ok(network
            .into_iter()
            .filter_map(|(_, key, value)| match key.as_str() {
                "ai_switch" => Some((NETWORK_AI_SWITCH_KEY.to_string(), value)),
                "venue"
                | PLACED_KEY
                | APART_KEY
                | PRIVACY_NOTICE_KEY
                | PRIVACY_NOTICE_VERSION_KEY
                | PRIVACY_NOTICE_CHANGED_KEY => None,
                key if AI_CONFIG_KEYS.contains(&key) => None,
                _ => Some((key, value)),
            })
            .chain(own.into_iter().map(|(_, key, value)| (key, value)))
            .collect())
    }
}

/// The settings a site's own pages show from the site's own row when it has
/// one ([`SiteConfig::all_shown_here`]): its name and slogan, a venue
/// theme's details (`theme::venue`) and its privacy notice.
pub const SITE_SHOWN_KEYS: &[&str] = &[
    "site_name",
    "site_slogan",
    "venue",
    PRIVACY_NOTICE_KEY,
    PRIVACY_NOTICE_VERSION_KEY,
    PRIVACY_NOTICE_CHANGED_KEY,
];

/// Where a site's privacy notice is: a path on the site or an `https`
/// address (`services::privacy_notice`). Each site's own or none.
pub const PRIVACY_NOTICE_KEY: &str = "privacy_notice";

/// The label the site's owner gave the notice's present text.
pub const PRIVACY_NOTICE_VERSION_KEY: &str = "privacy_notice_version";

/// When [`PRIVACY_NOTICE_VERSION_KEY`] last changed from one label to
/// another, in Unix seconds. [`SiteConfig`] writes it with the label.
pub const PRIVACY_NOTICE_CHANGED_KEY: &str = "privacy_notice_changed";

/// Every AI setting. Each is the current site's own row, read and written
/// ([`SiteConfig::get_own_here`]): a hosted site with none has the setting's
/// default, never the network's value.
pub const AI_CONFIG_KEYS: &[&str] = &[
    "ai_switch",
    "ai_providers",
    "ai_defaults",
    "ai_timeouts",
    "ai_token_budgets",
    "ai_pricing",
    "ai_chat_config",
    "ai_assistant_config",
    "ai_profile",
];

/// The name [`SiteConfig::all_shown_here`] gives the network's AI switch on a
/// hosted site, whose own is `ai_switch`. No stored key has it.
pub const NETWORK_AI_SWITCH_KEY: &str = "ai_switch@network";

/// The site settings a site holds its own row of in its config (BG52a, B598): what
/// `trovato config import --site` stores on the site and `config export
/// --site` writes, beside the theme keys of [`SiteConfig::site_role_may_write`]
/// and the variables of the plugins the site runs
/// ([`crate::config_storage::site::variable_not_per_site`]).
///
/// An import and export rule, not a write right: the theme screens' writers
/// may still write only [`SITE_ROLE_KEYS`] and [`SITE_ROLE_KEY_PREFIXES`]. A
/// site's owner changes the first seven here through
/// [`crate::services::site_settings`], whose own permission decides who may
/// (BG146); widening the role list would let the theme screens set them.
pub const SITE_CONFIG_KEYS: &[&str] = &[
    "site_name",
    "site_slogan",
    "site_mail",
    "site_front_page",
    LLMS_TXT_KEY,
    PRIVACY_NOTICE_KEY,
    PRIVACY_NOTICE_VERSION_KEY,
    "venue",
    // Its AI settings, but not its switch: that is changed on the site, where
    // who turned AI off and why is recorded.
    "ai_providers",
    "ai_defaults",
    "ai_timeouts",
    "ai_token_budgets",
    "ai_pricing",
    "ai_chat_config",
    "ai_assistant_config",
    "ai_profile",
];

/// The key holding the text served at `/llms.txt`: a string, per site and per
/// site (a site never reads the network's).
pub const LLMS_TXT_KEY: &str = "llms_txt";

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The defect in one assertion: the mode the admin form saves is the mode the
    /// route reads.
    #[test]
    fn an_explicit_mode_decides() {
        assert_eq!(
            RegistrationMode::resolve(Some(&json!("open")), None),
            RegistrationMode::Open
        );
        assert_eq!(
            RegistrationMode::resolve(Some(&json!("admin_only")), None),
            RegistrationMode::AdminOnly
        );
    }

    /// A stored `closed` from before the reduction to two modes still means closed
    /// to the public, so no site's behaviour changes under it.
    #[test]
    fn a_stored_closed_mode_is_closed_to_the_public() {
        let mode = RegistrationMode::resolve(Some(&json!("closed")), None);

        assert_eq!(mode, RegistrationMode::AdminOnly);
        assert!(!mode.is_open());
    }

    /// The migration path: a site that opened registration through the boolean —
    /// which was the only way — keeps working before it ever saves the form.
    #[test]
    fn the_legacy_boolean_still_opens_registration() {
        assert_eq!(
            RegistrationMode::resolve(None, Some(&json!(true))),
            RegistrationMode::Open
        );
        assert_eq!(
            RegistrationMode::resolve(None, Some(&json!(false))),
            RegistrationMode::AdminOnly
        );
    }

    /// An explicit mode wins over the boolean, so the form is in charge once it
    /// has been used.
    #[test]
    fn an_explicit_mode_overrides_the_legacy_boolean() {
        assert_eq!(
            RegistrationMode::resolve(Some(&json!("admin_only")), Some(&json!(true))),
            RegistrationMode::AdminOnly
        );
        assert_eq!(
            RegistrationMode::resolve(Some(&json!("open")), Some(&json!(false))),
            RegistrationMode::Open
        );
    }

    /// Nothing configured means closed, which is what the boolean defaulted to.
    #[test]
    fn nothing_configured_is_closed() {
        assert_eq!(
            RegistrationMode::resolve(None, None),
            RegistrationMode::AdminOnly
        );
    }

    /// A value nobody can parse must not open registration.
    #[test]
    fn an_unparseable_mode_fails_closed() {
        for value in [json!("opne"), json!(true), json!(1), json!(null)] {
            assert_eq!(
                RegistrationMode::resolve(Some(&value), None),
                RegistrationMode::AdminOnly,
                "{value} must not open registration"
            );
        }
    }

    /// The stored spelling is a wire format: the form posts these strings and
    /// config import writes them.
    #[test]
    fn the_stored_spellings_are_stable() {
        assert_eq!(RegistrationMode::Open.as_str(), "open");
        assert_eq!(RegistrationMode::AdminOnly.as_str(), "admin_only");
    }
}
