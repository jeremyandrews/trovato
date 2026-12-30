//! Individual cron tasks.

use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::PgPool;
use tracing::debug;

use crate::file::FileService;
use crate::services;

/// Temporary file max age in seconds (6 hours).
const TEMP_FILE_MAX_AGE_SECS: i64 = 6 * 60 * 60;

/// Items scanned per [`CronTasks::backfill_accessibility_scan`] run.
const ACCESSIBILITY_BACKFILL_BATCH: i64 = 500;

/// Collection of cron tasks.
pub struct CronTasks {
    pub(crate) archive_worker: Option<services::data_export::ArchiveWorker>,
    pool: PgPool,
    files: Option<Arc<FileService>>,
    content_lock: Option<Arc<services::content_lock::ContentLockService>>,
    /// Whether `trovato_image_styles` was enabled at boot, so its styles are
    /// loaded and the old derivatives of each can be told apart.
    image_styles: bool,
    audit: Option<Arc<services::audit::AuditService>>,
    email: Option<Arc<services::email::EmailService>>,
    /// Retention window for the kernel security audit stream, in days.
    ///
    /// Defaults to [`crate::audit::DEFAULT_RETENTION_DAYS`] so a harness that
    /// builds tasks without a `Config` still prunes to a bounded window;
    /// `AppState` overwrites it from [`crate::config::RuntimeConfig`].
    security_audit_retention_days: i64,
    /// The site log's retention: days and rows, the smaller set kept. From
    /// [`crate::config::RuntimeConfig`]; the defaults otherwise.
    system_log_retention: (i64, i64),
    /// Days an erased account's id stays in the erasure ledger.
    erasure_ledger_retention_days: i64,
    /// How the update check reaches the release endpoint, and whether it may.
    ///
    /// `None` disables the check outright, which is what `UPDATE_CHECK=0` produces
    /// and what a harness that never wants an outbound request gets by default.
    update_check: Option<UpdateCheckConfig>,
}

/// What the update check needs: where to ask, how to ask, and how often.
///
/// Carried on the tasks rather than read from the environment, so a test drives
/// the same code path against a local endpoint and the production path is not a
/// second implementation. `AppState` builds this from
/// [`crate::config::RuntimeConfig`].
#[derive(Clone)]
pub struct UpdateCheckConfig {
    /// The latest-release endpoint.
    pub endpoint: String,
    /// The client to use. Production passes the SSRF-hardened outbound client.
    pub client: reqwest::Client,
    /// Minimum seconds between checks.
    pub interval_secs: u64,
}

impl std::fmt::Debug for UpdateCheckConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateCheckConfig")
            .field("endpoint", &self.endpoint)
            .field("interval_secs", &self.interval_secs)
            .finish_non_exhaustive()
    }
}

impl CronTasks {
    /// Create a new cron tasks instance.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            files: None,
            content_lock: None,
            audit: None,
            email: None,
            security_audit_retention_days: crate::audit::DEFAULT_RETENTION_DAYS,
            system_log_retention: (
                crate::system_log::DEFAULT_RETENTION_DAYS,
                crate::system_log::DEFAULT_MAX_ROWS,
            ),
            erasure_ledger_retention_days:
                crate::services::user_erasure::DEFAULT_LEDGER_RETENTION_DAYS,
            update_check: None,
            archive_worker: None,
            image_styles: false,
        }
    }

    /// Create a new cron tasks instance with file service.
    pub fn with_file_service(pool: PgPool, files: Arc<FileService>) -> Self {
        Self {
            pool,
            files: Some(files),
            content_lock: None,
            audit: None,
            email: None,
            security_audit_retention_days: crate::audit::DEFAULT_RETENTION_DAYS,
            system_log_retention: (
                crate::system_log::DEFAULT_RETENTION_DAYS,
                crate::system_log::DEFAULT_MAX_ROWS,
            ),
            erasure_ledger_retention_days:
                crate::services::user_erasure::DEFAULT_LEDGER_RETENTION_DAYS,
            update_check: None,
            archive_worker: None,
            image_styles: false,
        }
    }

    /// Say whether the image styles plugin's styles are loaded, so
    /// [`Self::sweep_stale_derivatives`] may run.
    pub fn set_image_styles(&mut self, enabled: bool) {
        self.image_styles = enabled;
    }

    /// Remove the derivatives of image style versions no longer current
    /// ([`FileService::sweep_stale_derivatives`]); nothing without the image
    /// styles plugin, whose styles say which versions are current.
    pub async fn sweep_stale_derivatives(&self) -> Result<u64> {
        match (&self.files, self.image_styles) {
            (Some(files), true) => files.sweep_stale_derivatives().await,
            _ => Ok(0),
        }
    }

    /// Set optional plugin services for cron.
    pub fn set_plugin_services(
        &mut self,
        content_lock: Option<Arc<services::content_lock::ContentLockService>>,
        audit: Option<Arc<services::audit::AuditService>>,
    ) {
        self.content_lock = content_lock;
        self.audit = audit;
    }

    /// Set the email service for sending queued emails.
    pub fn set_email_service(&mut self, email: Option<Arc<services::email::EmailService>>) {
        self.email = email;
    }

    /// Set the security-audit retention window, in days.
    ///
    /// Non-positive values are ignored rather than honoured, for the reason given
    /// on `audit::retention_days_from`: a zero-day window prunes the
    /// whole stream.
    /// Configure the update check, or disable it with `None`.
    pub fn set_update_check(&mut self, update_check: Option<UpdateCheckConfig>) {
        self.update_check = update_check;
    }

    /// Ask GitHub whether a newer release exists, at most once per interval.
    ///
    /// Returns `Ok(None)` when nothing was asked: the check is disabled, the site
    /// setting turns it off, or the interval has not elapsed. Every failure past
    /// that point is the caller's to log at debug and ignore. A site whose update
    /// check cannot reach GitHub has a site that works and an administrator who is
    /// not told about releases, and the second is not worth making the first worse.
    ///
    /// # Errors
    ///
    /// Returns the request or storage error, for the caller to log. Nothing
    /// upstream of a page render ever sees it.
    pub async fn check_for_updates(&self) -> Result<Option<crate::update_status::UpdateStatus>> {
        let Some(config) = self.update_check.as_ref() else {
            return Ok(None);
        };

        if !crate::update_status::setting_allows_check(&self.pool).await {
            debug!("update check is turned off for this site");
            return Ok(None);
        }

        let now = chrono::Utc::now().timestamp();
        let last = crate::update_status::stored_status(&self.pool)
            .await
            .map(|status| status.checked_at);
        if !crate::update_status::is_due(last, now, config.interval_secs) {
            return Ok(None);
        }

        let status = crate::update_status::fetch_and_store(
            &self.pool,
            &config.client,
            &config.endpoint,
            now,
        )
        .await?;

        if let Some(status) = status.as_ref() {
            debug!(
                latest = %status.latest_version,
                is_security = status.is_security,
                behind = status.is_behind(),
                "checked for updates"
            );
        }

        Ok(status)
    }

    pub fn set_security_audit_retention_days(&mut self, days: i64) {
        if days > 0 {
            self.security_audit_retention_days = days;
        }
    }

    /// Set the site log's retention; a value that is not positive keeps the
    /// default.
    pub fn set_system_log_retention(&mut self, days: i64, max_rows: i64) {
        if days > 0 {
            self.system_log_retention.0 = days;
        }
        if max_rows > 0 {
            self.system_log_retention.1 = max_rows;
        }
    }

    /// Set how long the erasure ledger keeps an id; a value that is not
    /// positive keeps the default.
    pub fn set_erasure_ledger_retention_days(&mut self, days: i64) {
        if days > 0 {
            self.erasure_ledger_retention_days = days;
        }
    }

    /// Drop ledger entries older than the ledger's window.
    pub async fn prune_erasure_ledger(&self) -> Result<u64> {
        crate::services::user_erasure::prune_ledger(
            &self.pool,
            self.erasure_ledger_retention_days,
            chrono::Utc::now(),
        )
        .await
        .context("failed to prune the erasure ledger")
    }

    /// Prune the site log to the smaller of its day and row caps.
    pub async fn cleanup_system_log(&self) -> Result<u64> {
        let (days, rows) = self.system_log_retention;
        crate::system_log::prune(&self.pool, days, rows)
            .await
            .context("failed to prune the system log")
    }

    /// Prune the tool invocation record to its retention (site config,
    /// default 90 days).
    pub async fn cleanup_tool_invocations(&self) -> Result<u64> {
        crate::tools::audit::prune(&self.pool).await
    }

    /// Expire the open tool proposals past their time (site config
    /// `tools.proposal_expiry_days`, default 7 days).
    pub async fn expire_tool_proposals(&self) -> Result<u64> {
        crate::tools::proposals::expire(&self.pool).await
    }

    /// Remove the OAuth sign ins that expired and the clients that registered
    /// and came to nothing, on every site (B419g).
    pub async fn cleanup_oauth(&self) -> Result<u64> {
        crate::services::oauth::sweep(&self.pool).await
    }

    /// Prune the 404 log to the smaller of its day and row caps, reading the
    /// current settings fresh: a cron task is not the request path, so
    /// reading them here (rather than keeping its own copy) keeps a changed
    /// setting from waiting for the next deploy to take effect.
    pub async fn cleanup_not_found_log(&self) -> Result<u64> {
        let settings =
            crate::middleware::not_found_log::NotFoundLogSettings::load(&self.pool).await;
        crate::middleware::not_found_log::prune(
            &self.pool,
            settings.retention_days,
            settings.max_rows,
        )
        .await
        .context("failed to prune the 404 log")
    }

    /// Remove 404 log entries that a redirect, a URL alias or an item now
    /// answers for.
    pub async fn clear_resolved_not_found_log(&self) -> Result<u64> {
        // Read the stored status each run, so a plugin switched on or off
        // since the server started changes what this pass clears.
        let redirects_enabled = crate::plugin::status::get_enabled_names(&self.pool)
            .await
            .context("failed to read the plugin status")?
            .iter()
            .any(|name| name == crate::plugin::names::REDIRECTS);
        crate::middleware::not_found_log::clear_resolved(&self.pool, redirects_enabled)
            .await
            .context("failed to clear resolved 404 log entries")
    }

    /// Cleanup temporary files older than 6 hours.
    ///
    /// Temporary files (status=0) are uploaded but not yet attached
    /// to any content item. After 6 hours, they're considered abandoned.
    /// Deletes both storage files and database records.
    pub async fn cleanup_temp_files(&self) -> Result<u64> {
        // Use FileService if available (deletes both storage and DB)
        if let Some(files) = &self.files {
            files.erase_pending_files().await?;
            return files.cleanup_temp_files(TEMP_FILE_MAX_AGE_SECS).await;
        }

        // Fallback: database-only cleanup (for backwards compatibility)
        let cutoff = chrono::Utc::now().timestamp() - TEMP_FILE_MAX_AGE_SECS;

        let result = sqlx::query(
            r#"
            DELETE FROM file_managed
            WHERE status = 0 AND created < $1
            "#,
        )
        .bind(cutoff)
        .execute(&self.pool)
        .await;

        match result {
            Ok(res) => Ok(res.rows_affected()),
            Err(e) => {
                // Table might not exist yet
                if e.to_string().contains("file_managed") {
                    debug!("file_managed table not found, skipping cleanup");
                    Ok(0)
                } else {
                    Err(e).context("failed to cleanup temp files")
                }
            }
        }
    }

    /// Cleanup expired sessions.
    ///
    /// Sessions are stored in Redis with TTL, but we also clean up
    /// any stale session data in the database if present.
    pub async fn cleanup_expired_sessions(&self) -> Result<u64> {
        // Calculate cutoff time (sessions older than 24 hours)
        let cutoff = chrono::Utc::now().timestamp() - (24 * 60 * 60);

        // Check if sessions table exists and clean up if so
        let result = sqlx::query(
            r#"
            DELETE FROM sessions
            WHERE updated < $1
            "#,
        )
        .bind(cutoff)
        .execute(&self.pool)
        .await;

        match result {
            Ok(res) => Ok(res.rows_affected()),
            Err(e) => {
                // Table might not exist
                if e.to_string().contains("sessions") {
                    debug!("sessions table not found, skipping cleanup");
                    Ok(0)
                } else {
                    Err(e).context("failed to cleanup sessions")
                }
            }
        }
    }

    /// Cleanup form state cache entries older than 6 hours.
    pub async fn cleanup_form_state_cache(&self) -> Result<u64> {
        // Calculate cutoff time (6 hours ago)
        let cutoff = chrono::Utc::now().timestamp() - (6 * 60 * 60);

        let result = sqlx::query(
            r#"
            DELETE FROM form_state_cache
            WHERE updated < $1
            "#,
        )
        .bind(cutoff)
        .execute(&self.pool)
        .await
        .context("failed to cleanup form state cache")?;

        Ok(result.rows_affected())
    }

    /// Cleanup expired content locks.
    pub async fn cleanup_expired_locks(&self) -> Result<u64> {
        if let Some(ref service) = self.content_lock {
            service.cleanup_expired().await
        } else {
            Ok(0)
        }
    }

    /// Cleanup expired email verification tokens.
    pub async fn cleanup_verification_tokens(&self) -> Result<u64> {
        crate::models::email_verification::EmailVerificationToken::cleanup_expired(&self.pool).await
    }

    /// Cleanup expired password reset tokens.
    pub async fn cleanup_password_reset_tokens(&self) -> Result<u64> {
        crate::models::password_reset::PasswordResetToken::cleanup_expired(&self.pool).await
    }

    /// Cleanup old audit log entries (90 day retention).
    pub async fn cleanup_audit_log(&self) -> Result<u64> {
        if let Some(ref service) = self.audit {
            service.cleanup(90).await
        } else {
            Ok(0)
        }
    }

    /// Prune the kernel-internal security audit stream past its retention window.
    ///
    /// One bounded policy for the whole stream (see [`crate::audit`]): there is
    /// deliberately no per-event-kind retention, so nobody has to reason about
    /// which security events survived a prune. Unlike `cleanup_audit_log` this
    /// is unconditional — the stream is kernel infrastructure, not a plugin
    /// feature, so it always exists and always needs bounding.
    /// The window comes from the `security_audit_retention_days` field, resolved
    /// once at startup — this used to read `SECURITY_AUDIT_RETENTION_DAYS` on
    /// every prune.
    pub async fn cleanup_security_audit_log(&self) -> Result<u64> {
        crate::audit::SecurityAudit::new(self.pool.clone())
            .prune(self.security_audit_retention_days)
            .await
    }

    /// Mail retention (BG18): clear the bodies of old finished messages and
    /// delete older ones, at most a thousand of each per run.
    pub async fn purge_mail_outbox(&self) -> Result<(u64, u64)> {
        // Rows outlive a mail configuration that is later removed, so the
        // defaults apply then.
        let config = self
            .email
            .as_ref()
            .map(|e| e.config().clone())
            .unwrap_or_default();
        crate::services::mail_worker::purge(&self.pool, &config, 1000).await
    }

    /// Gives older rows of the audit log and of the tool invocations their
    /// site where it is certain, a bounded number per run
    /// ([`crate::services::audit_placing`], BG57s26). Returns how many got one.
    pub async fn audit_rows_placed(&self) -> Result<u64> {
        use crate::services::audit_placing::{BATCH, BATCHES, place};
        place(&self.pool, "cron", BATCH, BATCHES).await
    }

    /// Scans items an earlier release never counted (no `item_accessibility`
    /// row yet) for images in their rich text with no alternative, one
    /// bounded batch per run, so a site with existing content catches up over
    /// a few cron runs rather than one query that parses every item's HTML at
    /// once (B251). Returns how many it scanned.
    pub async fn backfill_accessibility_scan(&self) -> Result<u64> {
        let rows: Vec<(uuid::Uuid, serde_json::Value)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT item.id, item.fields FROM item \
             LEFT JOIN item_accessibility ON item_accessibility.item_id = item.id \
             WHERE item_accessibility.item_id IS NULL AND {} \
             LIMIT $1",
                crate::content::kind::standalone_predicate_on("item"),
            )))
            .bind(ACCESSIBILITY_BACKFILL_BATCH)
            .fetch_all(&self.pool)
            .await
            .context("accessibility backfill: find items with no scan yet")?;

        let scanned = rows.len() as u64;
        for (item_id, fields) in rows {
            let count = crate::content::accessibility_scan::count_missing_alt(&fields);
            sqlx::query(
                "INSERT INTO item_accessibility (item_id, images_missing_alt) VALUES ($1, $2) \
                 ON CONFLICT (item_id) DO UPDATE SET images_missing_alt = EXCLUDED.images_missing_alt",
            )
            .bind(item_id)
            .bind(count)
            .execute(&self.pool)
            .await
            .context("accessibility backfill: store a scan")?;
        }
        Ok(scanned)
    }
}

impl std::fmt::Debug for CronTasks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CronTasks").finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    #[test]
    fn test_cutoff_calculation() {
        let now = chrono::Utc::now().timestamp();
        let six_hours = 6 * 60 * 60;
        let cutoff = now - six_hours;

        // Cutoff should be in the past
        assert!(cutoff < now);
        // Should be exactly 6 hours ago
        assert_eq!(now - cutoff, six_hours);
    }
}
