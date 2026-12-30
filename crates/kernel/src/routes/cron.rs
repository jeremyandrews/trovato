//! Cron route handlers.

use crate::routes::routing::{Erase as _, get, post};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tower_sessions::Session;
use tracing::info;

use crate::cron::CronResult;
use crate::state::AppState;

use super::helpers::require_permission;

/// Create the cron router.
pub fn router() -> Router<AppState> {
    Router::new().route("/cron/{key}", post(run_cron)).route(
        "/cron/status",
        get(cron_status).post(run_cron_status_key.erased()),
    )
}

/// Cron run response.
#[derive(Debug, Serialize)]
pub struct CronResponse {
    pub status: String,
    pub tasks: Option<Vec<String>>,
    pub duration_ms: Option<u64>,
    pub message: Option<String>,
}

/// Await `fut` on a task of its own, so dropping *this* future cancels only the
/// waiting and never the work.
///
/// A request handler's future is dropped as soon as its client disconnects.
/// Anything awaited inline is dropped with it, part way through whatever it was
/// doing; anything spawned is not, because a `JoinHandle` that is dropped stops
/// observing a task, it does not stop the task. Cron needs the second
/// behaviour: a run that is torn up mid-flight leaves claimed queue rows, an
/// unreleased lock, and an orphaned heartbeat behind it.
async fn detached<F>(fut: F) -> Result<F::Output, tokio::task::JoinError>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(fut).await
}

/// Whether `provided` is the configured cron key, compared in constant time so
/// the answer does not leak how much of a guess was right. Both sides are
/// hashed first, so the compared operands have the same length whatever the
/// configured key's length is.
fn key_matches(expected: &str, provided: &str) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let a = Sha256::digest(expected.as_bytes());
    let b = Sha256::digest(provided.as_bytes());
    a.as_slice().ct_eq(b.as_slice()).into()
}

/// `POST /cron/status`: the static status route shadows `/cron/{key}` for the
/// literal key `status`, so a POST there is handled as that key.
async fn run_cron_status_key(State(state): State<AppState>) -> Response {
    run_cron(State(state), Path("status".to_string())).await
}

/// Run cron tasks (protected by secret key).
async fn run_cron(State(state): State<AppState>, Path(key): Path<String>) -> Response {
    // Validate cron key. Resolved once at startup rather than read from the
    // environment on every request to this endpoint. A site with no key has
    // HTTP cron switched off: every key is refused, so a stranger cannot
    // trigger cron on a site that never chose a secret.
    let refuse = |message: &str| {
        (
            StatusCode::FORBIDDEN,
            Json(CronResponse {
                status: "error".to_string(),
                tasks: None,
                duration_ms: None,
                message: Some(message.to_string()),
            }),
        )
            .into_response()
    };
    let Some(expected_key) = state.runtime().cron_key.as_deref() else {
        info!("cron request refused: HTTP cron is disabled, CRON_KEY is not set");
        return refuse("HTTP cron is disabled on this site: set CRON_KEY");
    };
    if !key_matches(expected_key, &key) {
        // Never the key itself: a near miss of the real secret does not belong
        // in a log.
        info!("cron request refused: invalid cron key");
        return refuse("Invalid cron key");
    }

    // Run cron on its own task rather than inline.
    //
    // The handler's future is dropped the instant the client that triggered
    // cron hangs up, and the poker allows each run only 30 seconds. Awaiting
    // `run` inline meant that disconnect tore a live cron run apart mid-await:
    // its queue jobs were aborted with their rows still `claimed`, its lock was
    // never released, and the heartbeat task it owned but did not contain was
    // orphaned. Detaching the work means a disconnect cancels only the waiting:
    // the run finishes and releases what it holds.
    info!("cron triggered via HTTP");
    // Catch any field index work a missed signal left (B207): it runs in the
    // background and never holds the cron run up.
    state.reconcile_field_indexes();
    let cron = state.cron().clone();
    let result = match detached(async move { cron.run().await }).await {
        Ok(result) => result,
        Err(e) => CronResult::Failed(format!("cron task did not finish: {e}")),
    };

    match result {
        CronResult::Completed {
            tasks_run,
            duration_ms,
        } => (
            StatusCode::OK,
            Json(CronResponse {
                status: "completed".to_string(),
                tasks: Some(tasks_run),
                duration_ms: Some(duration_ms),
                message: None,
            }),
        )
            .into_response(),
        CronResult::Skipped => (
            StatusCode::OK,
            Json(CronResponse {
                status: "skipped".to_string(),
                tasks: None,
                duration_ms: None,
                message: Some("Another instance is running cron".to_string()),
            }),
        )
            .into_response(),
        CronResult::Failed(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(CronResponse {
                status: "failed".to_string(),
                tasks: None,
                duration_ms: None,
                message: Some(error),
            }),
        )
            .into_response(),
    }
}

/// Cron status response.
#[derive(Debug, Serialize)]
pub struct CronStatusResponse {
    pub last_run: Option<LastRunInfo>,
    /// Background jobs in `plugin_queue`, by status. `None` when the count
    /// could not be read, so a database error never reads as an empty queue.
    pub plugin_queue: Option<PluginQueueCounts>,
    /// Mail in `mail_outbox`, by status. `None` when the count could not be
    /// read.
    pub mail_outbox: Option<MailOutboxCounts>,
}

/// Last run information.
#[derive(Debug, Serialize)]
pub struct LastRunInfo {
    pub timestamp: i64,
    pub hostname: String,
    pub result: String,
    pub time_ago: String,
}

/// `plugin_queue` rows by status. Succeeded jobs are deleted, so these are
/// the jobs still waiting, being worked, or dead-lettered.
#[derive(Debug, Default, Serialize)]
pub struct PluginQueueCounts {
    pub ready: u64,
    pub claimed: u64,
    pub dead: u64,
}

/// `mail_outbox` rows by status, every status the table allows.
#[derive(Debug, Default, Serialize)]
pub struct MailOutboxCounts {
    pub queued: u64,
    pub sending: u64,
    pub sent: u64,
    pub failed: u64,
    pub suppressed: u64,
    pub cancelled: u64,
}

/// One grouped `SELECT status, COUNT(*)` query, its rows as `(status, n)`.
async fn counts_by_status(
    pool: &sqlx::PgPool,
    sql: &'static str,
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(sql).fetch_all(pool).await
}

async fn plugin_queue_counts(pool: &sqlx::PgPool) -> Option<PluginQueueCounts> {
    let rows = counts_by_status(
        pool,
        "SELECT status, COUNT(*) FROM plugin_queue GROUP BY status",
    )
    .await
    .map_err(|e| tracing::warn!(error = %e, "failed to count plugin_queue by status"))
    .ok()?;
    let mut counts = PluginQueueCounts::default();
    for (status, n) in rows {
        let n = u64::try_from(n).unwrap_or(0);
        match status.as_str() {
            "ready" => counts.ready = n,
            "claimed" => counts.claimed = n,
            "dead" => counts.dead = n,
            _ => {}
        }
    }
    Some(counts)
}

async fn mail_outbox_counts(pool: &sqlx::PgPool) -> Option<MailOutboxCounts> {
    let rows = counts_by_status(
        pool,
        "SELECT status, COUNT(*) FROM mail_outbox GROUP BY status",
    )
    .await
    .map_err(|e| tracing::warn!(error = %e, "failed to count mail_outbox by status"))
    .ok()?;
    let mut counts = MailOutboxCounts::default();
    for (status, n) in rows {
        let n = u64::try_from(n).unwrap_or(0);
        match status.as_str() {
            "queued" => counts.queued = n,
            "sending" => counts.sending = n,
            "sent" => counts.sent = n,
            "failed" => counts.failed = n,
            "suppressed" => counts.suppressed = n,
            "cancelled" => counts.cancelled = n,
            _ => {}
        }
    }
    Some(counts)
}

/// Get cron status (admin only).
async fn cron_status(State(state): State<AppState>, session: Session) -> Response {
    // Check admin permission
    if let Err(e) = require_permission(&state, &session, "administer site").await {
        return e;
    }

    // Get last run info
    let last_run = match state.cron().last_run().await {
        Ok(Some(run)) => {
            let now = chrono::Utc::now().timestamp();
            let seconds_ago = now - run.timestamp;
            let time_ago = if seconds_ago < 60 {
                format!("{seconds_ago} seconds ago")
            } else if seconds_ago < 3600 {
                format!("{} minutes ago", seconds_ago / 60)
            } else if seconds_ago < 86400 {
                format!("{} hours ago", seconds_ago / 3600)
            } else {
                format!("{} days ago", seconds_ago / 86400)
            };

            Some(LastRunInfo {
                timestamp: run.timestamp,
                hostname: run.hostname,
                result: run.result,
                time_ago,
            })
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error = %e, "failed to get cron last run");
            None
        }
    };

    // One after the other, so a poll holds at most one pooled connection.
    let plugin_queue = plugin_queue_counts(state.db()).await;
    let mail_outbox = mail_outbox_counts(state.db()).await;

    Json(CronStatusResponse {
        last_run,
        plugin_queue,
        mail_outbox,
    })
    .into_response()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    /// Work handed to [`detached`] must finish even when the caller waiting on
    /// it goes away.
    ///
    /// This is the cron handler's situation exactly: the poker gives a run 30
    /// seconds, and on a slower run it hangs up and axum drops the handler
    /// future. While the run was awaited inline, that dropped the run itself
    /// mid-await, which is what left claimed queue rows, an unreleased lock and
    /// an orphaned heartbeat behind.
    #[tokio::test]
    async fn work_survives_the_caller_being_dropped() {
        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();

        {
            let mut waiting = Box::pin(detached(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                flag.store(true, Ordering::SeqCst);
            }));
            // Poll once so the task is actually spawned, then walk away, as a
            // disconnecting client does.
            let _ = tokio::time::timeout(Duration::from_millis(10), &mut waiting).await;
        }

        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            finished.load(Ordering::SeqCst),
            "the work was cancelled when its caller was dropped: a cron run must \
             outlive the request that triggered it, or it leaves its lock and its \
             claimed queue rows behind"
        );
    }
}
