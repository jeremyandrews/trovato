//! The background export of a stored gather (BG11 part 15).
//!
//! A signed in user asks for a stored `item` gather to run in the background.
//! [`GatherExportExecutor::request`] checks the gather as the page would, writes
//! one `gather_export_job` row, creates the progress record on the batch tracker
//! and queues the first job ([`KERNEL_GATHER_EXPORT_PLUGIN`]). Each job
//! ([`GatherExportExecutor::step`]) reads one keyset window of at most
//! [`EXPORT_ROWS_PER_JOB`] rows that pass item and field access **as the
//! requester**, writes it as one private file part and queues the next job
//! from the last item id it read. The last job marks the export ready; the
//! requester downloads the parts, in order, once
//! ([`GatherExportExecutor::begin_download`]), after which the parts are
//! deleted. Parts nobody downloaded are deleted 24 hours after the export
//! finished ([`GatherExportExecutor::sweep`]).
//!
//! The order is the item id ascending (a UUIDv7, so roughly creation order),
//! whatever sorts the gather's display declares: a keyset over an arbitrary
//! display sort is later work.
//!
//! A job is safe to deliver twice. The job row is locked `FOR UPDATE`, and a
//! job for any part but the row's `next_part` (or for an export that is no
//! longer running) changes nothing. A job that dies after writing its part
//! writes the same part again at the same URI.
//!
//! Before every job the requester is read again from the database and their
//! permissions are read fresh, as the bulk action executor does: an account
//! that was blocked or deleted fails the export, and what the account may see
//! is what it may see now.

use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
use sqlx::PgPool;
use sqlx::Row;
use uuid::Uuid;

use super::service::BatchService;
use super::types::{BatchStatus, CreateBatch};
use crate::file::FileService;
use crate::gather::{
    ExportRefusal, GatherDenied, GatherQuery, GatherService, QueryContext, authorize_gather,
};
use crate::models::User;
use crate::permissions::PermissionService;
use crate::tap::UserContext;

/// Reserved `plugin_queue.plugin_name` for the kernel's gather export jobs;
/// no plugin can have it (their names begin with a lowercase letter).
pub const KERNEL_GATHER_EXPORT_PLUGIN: &str = crate::plugin::names::KERNEL_GATHER_EXPORT;

/// The one queue of [`KERNEL_GATHER_EXPORT_PLUGIN`].
pub const GATHER_EXPORT_QUEUE_NAME: &str = "gather_export";

/// The `operation_type` of an export's progress record.
pub const GATHER_EXPORT_OPERATION: &str = "gather_export";

/// The most rows one job writes into its part.
pub const EXPORT_ROWS_PER_JOB: usize = 1000;

/// How many hours a finished export waits to be downloaded.
pub const EXPORT_RETENTION_HOURS: i64 = 24;

/// How many exports one sweep pass clears.
const SWEEP_BATCH: i64 = 50;

/// How long a started download blocks another one (seconds).
const DOWNLOAD_LEASE_SECS: i64 = 3600;

/// Writes the rows of one part. A format is one implementation; the executor
/// knows nothing else about it.
pub trait PartEncoder: Send + Sync {
    /// The file extension of a part, without the dot.
    fn extension(&self) -> &'static str;
    /// The `Content-Type` of the downloaded file.
    fn content_type(&self) -> &'static str;
    /// The bytes of one part holding `rows`. Concatenating the parts, in
    /// order, is a complete file.
    fn encode(&self, rows: &[serde_json::Value]) -> Result<Vec<u8>>;
}

/// JSON Lines: one access filtered row per line.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonLines;

impl PartEncoder for JsonLines {
    fn extension(&self) -> &'static str {
        "jsonl"
    }

    fn content_type(&self) -> &'static str {
        "application/x-ndjson"
    }

    fn encode(&self, rows: &[serde_json::Value]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for row in rows {
            serde_json::to_writer(&mut out, row).context("encode a row")?;
            out.push(b'\n');
        }
        Ok(out)
    }
}

/// Why an export was not started.
#[derive(Debug)]
pub enum ExportError {
    /// No such gather on this site.
    NotFound,
    /// The requester may not run the gather.
    Denied(GatherDenied),
    /// The gather cannot be exported; the reason is for the requester.
    Unsupported(String),
    /// The requester already has an export running on this site.
    Conflict,
    /// The export could not be stored or queued.
    Internal(anyhow::Error),
}

/// An export that was created.
#[derive(Debug, Clone, Copy)]
pub struct Requested {
    /// The export, for the download.
    pub export_id: Uuid,
    /// The progress record on the batch tracker.
    pub batch_id: Uuid,
}

/// A claimed download: the parts to send and when it was claimed.
#[derive(Debug)]
pub struct Download {
    /// The URIs of the parts, in order.
    pub uris: Vec<String>,
    /// When the download was claimed; only this claim may finish or release it.
    claim: chrono::DateTime<chrono::Utc>,
}

/// Gives a claimed download back when its stream is dropped before the end.
struct Lease {
    executor: GatherExportExecutor,
    export_id: Uuid,
    claim: chrono::DateTime<chrono::Utc>,
    armed: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let executor = self.executor.clone();
        let (export_id, claim) = (self.export_id, self.claim);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { executor.release_download(export_id, claim).await });
        }
    }
}

/// What a download asks for.
#[derive(Debug)]
pub enum DownloadStart {
    /// Nothing the requester may know of.
    NotFound,
    /// Downloaded, expired, failed or cancelled.
    Gone(String),
    /// Still running, or a download is already in progress.
    NotReady(String),
    /// The parts to send, in order.
    Ready(Download),
}

/// The columns of an export job a step reads.
struct Job {
    batch_id: Uuid,
    owner_id: Option<Uuid>,
    tenant_id: Option<Uuid>,
    network_host: bool,
    query_id: String,
    status: String,
    cursor: Option<Uuid>,
    next_part: i32,
    rows: i64,
    skipped: i64,
}

/// Runs gather exports.
#[derive(Clone)]
pub struct GatherExportExecutor {
    batch: Arc<BatchService>,
    gather: Arc<GatherService>,
    permissions: PermissionService,
    files: Arc<FileService>,
    pool: PgPool,
}

impl GatherExportExecutor {
    /// An executor over the site's services.
    pub fn new(
        batch: Arc<BatchService>,
        gather: Arc<GatherService>,
        permissions: PermissionService,
        files: Arc<FileService>,
        pool: PgPool,
    ) -> Self {
        Self {
            batch,
            gather,
            permissions,
            files,
            pool,
        }
    }

    /// The format of every export in this release.
    fn encoder(&self) -> &'static dyn PartEncoder {
        &JsonLines
    }

    /// The file extension and content type of the downloaded file.
    pub fn format(&self) -> (&'static str, &'static str) {
        let encoder = self.encoder();
        (encoder.extension(), encoder.content_type())
    }

    /// The context an export reads in: the requester as the viewer, the
    /// default language, no URL arguments.
    fn context(viewer: &UserContext) -> QueryContext {
        QueryContext {
            current_user_id: viewer.authenticated.then_some(viewer.id),
            viewer: Some(viewer.clone()),
            ..Default::default()
        }
    }

    /// Start an export of the gather `query_id` for `requester`, on the site
    /// the request came from.
    pub async fn request(
        &self,
        requester: &UserContext,
        query_id: &str,
    ) -> Result<Requested, ExportError> {
        let query: GatherQuery = self
            .gather
            .get_query(query_id)
            .ok_or(ExportError::NotFound)?;
        authorize_gather(requester, &query).map_err(ExportError::Denied)?;
        // The checks the page makes, and the ones only an export makes.
        Box::pin(
            self.gather
                .prepare_export(&query.definition, &Self::context(requester)),
        )
        .await
        .map_err(|e| match e {
            ExportRefusal::Unsupported(reason) => ExportError::Unsupported(reason),
            ExportRefusal::Failed(e) => ExportError::Internal(e),
        })?;

        let batch = self
            .batch
            .create(
                CreateBatch {
                    operation_type: GATHER_EXPORT_OPERATION.to_string(),
                    params: serde_json::json!({ "query_id": query_id }),
                },
                requester.id,
            )
            .await
            .map_err(ExportError::Internal)?;

        let export_id = Uuid::now_v7();
        let scope = crate::tenant_scope::current();
        let stored = async {
            let mut tx = self.pool.begin().await?;
            sqlx::query(
                "INSERT INTO gather_export_job \
                 (id, batch_id, owner_id, tenant_id, network_host, query_id) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(export_id)
            .bind(batch.id)
            .bind(requester.id)
            .bind(scope.map(|s| s.tenant))
            .bind(scope.is_some_and(|s| s.network_host))
            .bind(query_id)
            .execute(&mut *tx)
            .await?;
            crate::host::enqueue_kernel_job(
                &mut *tx,
                KERNEL_GATHER_EXPORT_PLUGIN,
                GATHER_EXPORT_QUEUE_NAME,
                &serde_json::json!({ "v": super::JOB_FORMAT, "export_id": export_id, "part": 0 }),
                0,
                0,
            )
            .await?;
            tx.commit().await
        }
        .await;
        if let Err(e) = stored {
            // The record would otherwise sit pending for a day.
            let _ = self.batch.delete(batch.id).await;
            return Err(match e.as_database_error() {
                Some(db) if db.is_unique_violation() => ExportError::Conflict,
                _ => ExportError::Internal(e.into()),
            });
        }
        Ok(Requested {
            export_id,
            batch_id: batch.id,
        })
    }

    /// Run one job: the window of `part` of the export `export_id`, delivered
    /// by the queue row `queue_row`, which the transaction that records the
    /// part deletes.
    ///
    /// A delivery for a part the export has already written, or for an export
    /// that is not running, changes nothing. An `Err` is a store or database
    /// failure the queue retries.
    pub async fn step(&self, export_id: Uuid, part: i32, queue_row: i64) -> Result<()> {
        let mut tx = self.pool.begin().await.context("begin export job")?;
        let row = sqlx::query(
            "SELECT batch_id, owner_id, tenant_id, network_host, query_id, status, cursor, \
                    next_part, rows, skipped \
             FROM gather_export_job WHERE id = $1 FOR UPDATE",
        )
        .bind(export_id)
        .fetch_optional(&mut *tx)
        .await
        .context("lock the export")?;
        let Some(row) = row else {
            return Ok(());
        };
        let job = Job {
            batch_id: row.get("batch_id"),
            owner_id: row.get("owner_id"),
            tenant_id: row.get("tenant_id"),
            network_host: row.get("network_host"),
            query_id: row.get("query_id"),
            status: row.get("status"),
            cursor: row.get("cursor"),
            next_part: row.get("next_part"),
            rows: row.get("rows"),
            skipped: row.get("skipped"),
        };
        if !matches!(job.status.as_str(), "queued" | "running") || job.next_part != part {
            // A duplicate delivery: the queue row is all that is left of it.
            return Ok(());
        }

        // A cancelled export stops at the next job.
        // A tracker that is gone (the owner deleted it, the day ran out) stops
        // the export as well: nothing can read its progress any more.
        let cancelled = match self.batch.get(job.batch_id).await {
            Ok(Some(op)) => op.status == BatchStatus::Cancelled,
            Ok(None) => true,
            Err(_) => false,
        };
        if cancelled {
            self.finish_unsuccessfully(&mut tx, export_id, "cancelled", "Cancelled.")
                .await?;
            delete_queue_row(&mut tx, queue_row).await?;
            tx.commit().await.context("commit cancelled export")?;
            self.delete_unrecorded(job.tenant_id, export_id, part).await;
            return Ok(());
        }

        let run = self.window(&job);
        let outcome = match job.tenant_id {
            Some(tenant) => {
                crate::tenant_scope::scope(
                    crate::tenant_scope::Scope {
                        tenant,
                        network_host: job.network_host,
                    },
                    Box::pin(self.write_part(export_id, part, &job, run)),
                )
                .await?
            }
            None => Box::pin(self.write_part(export_id, part, &job, run)).await?,
        };

        match outcome {
            WrittenPart::Failed(reason) => {
                self.finish_unsuccessfully(&mut tx, export_id, "failed", &reason)
                    .await?;
                delete_queue_row(&mut tx, queue_row).await?;
                tx.commit().await.context("commit failed export")?;
                self.delete_unrecorded(job.tenant_id, export_id, part).await;
                if let Err(e) = self.batch.fail(job.batch_id, &reason).await {
                    tracing::warn!(error = %e, "could not fail the export's progress record");
                }
            }
            WrittenPart::Written {
                part: written,
                cursor,
                rows,
                skipped,
                done,
            } => {
                let total_rows = job.rows + rows as i64;
                sqlx::query(
                    "UPDATE gather_export_job SET \
                        status = CASE WHEN $2 THEN 'ready' ELSE 'running' END, \
                        cursor = COALESCE($3, cursor), \
                        next_part = next_part + 1, \
                        rows = rows + $4, \
                        skipped = skipped + $5, \
                        parts = parts || $6::jsonb, \
                        finished_at = CASE WHEN $2 THEN now() END, \
                        expires_at = CASE WHEN $2 THEN now() + make_interval(hours => $7) END \
                     WHERE id = $1",
                )
                .bind(export_id)
                .bind(done)
                .bind(cursor)
                .bind(rows as i64)
                .bind(skipped as i64)
                .bind(serde_json::json!([written]))
                .bind(EXPORT_RETENTION_HOURS as i32)
                .execute(&mut *tx)
                .await
                .context("record the part")?;
                if !done {
                    crate::host::enqueue_kernel_job(
                        &mut *tx,
                        KERNEL_GATHER_EXPORT_PLUGIN,
                        GATHER_EXPORT_QUEUE_NAME,
                        &serde_json::json!({
                            "v": super::JOB_FORMAT,
                            "export_id": export_id,
                            "part": part + 1
                        }),
                        0,
                        0,
                    )
                    .await
                    .context("queue the next job")?;
                }
                delete_queue_row(&mut tx, queue_row).await?;
                tx.commit().await.context("commit the part")?;

                // After the commit: the database row is the truth, the
                // tracker only reports it.
                let tracked = if done {
                    self.batch
                        .complete(
                            job.batch_id,
                            total_rows as u64,
                            Some(serde_json::json!({
                                "rows": total_rows,
                                "skipped": job.skipped + skipped as i64,
                                "parts": part + 1,
                                "export_id": export_id,
                            })),
                        )
                        .await
                } else {
                    self.batch
                        .record_progress(
                            job.batch_id,
                            total_rows as u64,
                            0,
                            Some(format!("Exported {total_rows} rows in {} parts", part + 1)),
                            Some(serde_json::json!({
                                "rows": total_rows,
                                "skipped": job.skipped + skipped as i64,
                                "parts": part + 1,
                                "export_id": export_id,
                            })),
                        )
                        .await
                };
                if let Err(e) = tracked {
                    tracing::warn!(error = %e, "could not update the export's progress record");
                }
            }
        }
        Ok(())
    }

    /// Read the window `job` is at, as its requester, and write it to storage.
    async fn write_part(
        &self,
        export_id: Uuid,
        part: i32,
        job: &Job,
        window: impl std::future::Future<Output = Result<WindowOutcome>>,
    ) -> Result<WrittenPart> {
        let window = match window.await? {
            WindowOutcome::Failed(reason) => return Ok(WrittenPart::Failed(reason)),
            WindowOutcome::Rows(window) => window,
        };
        let encoder = self.encoder();
        let bytes = encoder.encode(&window.rows)?;
        let size = bytes.len();
        let uri = part_uri(job.tenant_id, export_id, part, encoder.extension());
        self.files
            .storage()
            .write_bytes(&uri, Bytes::from(bytes))
            .await
            .context("write the part")?;
        Ok(WrittenPart::Written {
            part: serde_json::json!({
                "uri": uri,
                "rows": window.rows.len(),
                "skipped": window.skipped,
                "bytes": size,
            }),
            cursor: window.last,
            rows: window.rows.len() as u64,
            skipped: window.skipped,
            done: window.exhausted,
        })
    }

    /// The window of `job`: its requester loaded fresh and every request time
    /// check made again.
    async fn window(&self, job: &Job) -> Result<WindowOutcome> {
        let user = match job.owner_id {
            Some(owner) => User::find_by_id(&self.pool, owner)
                .await
                .context("load the requesting user")?
                .filter(User::is_active),
            None => None,
        };
        let Some(user) = user else {
            return Ok(WindowOutcome::Failed(
                "The user who requested this export is no longer active.".to_string(),
            ));
        };
        let viewer = self
            .permissions
            .user_context_fresh(&user)
            .await
            .context("read the requesting user's permissions")?;
        // A query another server saved may not have reached this one yet.
        if self.gather.get_query(&job.query_id).is_none()
            && let Err(e) = self.gather.reload_from_db().await
        {
            tracing::warn!(error = %e, "could not reload the gathers");
        }
        let Some(query) = self.gather.get_query(&job.query_id) else {
            return Ok(WindowOutcome::Failed(
                "The gather no longer exists on this site.".to_string(),
            ));
        };
        if authorize_gather(&viewer, &query).is_err() {
            return Ok(WindowOutcome::Failed(
                "The user who requested this export may no longer run the gather.".to_string(),
            ));
        }
        let plan = match Box::pin(
            self.gather
                .prepare_export(&query.definition, &Self::context(&viewer)),
        )
        .await
        {
            Ok(plan) => plan,
            Err(ExportRefusal::Unsupported(reason)) => return Ok(WindowOutcome::Failed(reason)),
            Err(ExportRefusal::Failed(e)) => return Err(e),
        };
        let window = Box::pin(
            self.gather
                .export_window(&plan, job.cursor, EXPORT_ROWS_PER_JOB),
        )
        .await?;
        Ok(WindowOutcome::Rows(window))
    }

    /// End the export unsuccessfully: its parts wait for the sweep.
    async fn finish_unsuccessfully(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        export_id: Uuid,
        status: &str,
        reason: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE gather_export_job SET status = $2, error = $3, finished_at = now(), \
                    expires_at = now() WHERE id = $1",
        )
        .bind(export_id)
        .bind(status)
        .bind(reason)
        .execute(&mut **tx)
        .await
        .context("end the export")?;
        Ok(())
    }

    /// Fail an export whose job the queue gave up on.
    ///
    /// Only the job of `part` can: a delivery of an earlier part that the queue
    /// gave up on, after the export went on without it, changes nothing.
    pub async fn abandon(&self, export_id: Uuid, part: i32, reason: &str) {
        let failed = sqlx::query(
            "UPDATE gather_export_job SET status = 'failed', error = $2, finished_at = now(), \
                    expires_at = now() \
             WHERE id = $1 AND status IN ('queued', 'running') AND next_part = $3 \
             RETURNING batch_id, tenant_id, next_part",
        )
        .bind(export_id)
        .bind(reason)
        .bind(part)
        .fetch_optional(&self.pool)
        .await;
        match failed {
            Ok(Some(row)) => {
                // A job that wrote its part and then could not record it
                // leaves a file no `parts` entry names: delete it here.
                self.delete_unrecorded(row.get("tenant_id"), export_id, row.get("next_part"))
                    .await;
                if let Err(e) = self.batch.fail(row.get("batch_id"), reason).await {
                    tracing::warn!(error = %e, "could not fail an abandoned export's record");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "could not fail an abandoned export"),
        }
    }

    /// Delete the file of part `part`, which a job may have written without
    /// the export recording it.
    async fn delete_unrecorded(&self, tenant: Option<Uuid>, export_id: Uuid, part: i32) {
        let (extension, _) = self.format();
        let orphan = part_uri(tenant, export_id, part, extension);
        if let Err(e) = self.files.storage().delete(&orphan).await {
            tracing::warn!(error = %e, "could not delete an unrecorded export part");
        }
    }

    /// Claim the download of an export for `owner` on `tenant`, and name its
    /// parts. An export that is not the owner's on this site is not found,
    /// whatever else is true of it.
    pub async fn begin_download(
        &self,
        export_id: Uuid,
        owner: Uuid,
        tenant: Option<Uuid>,
    ) -> Result<DownloadStart> {
        let claimed = sqlx::query(
            "UPDATE gather_export_job SET download_started_at = now() \
             WHERE id = $1 AND owner_id = $2 AND tenant_id IS NOT DISTINCT FROM $3 \
               AND status = 'ready' AND downloaded_at IS NULL AND expires_at > now() \
               AND (download_started_at IS NULL \
                    OR download_started_at < now() - make_interval(secs => $4)) \
             RETURNING parts, batch_id, download_started_at",
        )
        .bind(export_id)
        .bind(owner)
        .bind(tenant)
        .bind(DOWNLOAD_LEASE_SECS as f64)
        .fetch_optional(&self.pool)
        .await
        .context("claim the download")?;
        if let Some(claimed) = claimed {
            let parts: serde_json::Value = claimed.get("parts");
            let batch_id: Uuid = claimed.get("batch_id");
            let claim: chrono::DateTime<chrono::Utc> = claimed.get("download_started_at");
            // An export cancelled while its last job ran still became ready;
            // a cancelled export is not handed over.
            if matches!(
                self.batch.get(batch_id).await,
                Ok(Some(op)) if op.status == BatchStatus::Cancelled
            ) {
                self.release_download(export_id, claim).await;
                return Ok(DownloadStart::Gone("The export was cancelled.".into()));
            }
            return Ok(DownloadStart::Ready(Download {
                uris: uris_of(&parts),
                claim,
            }));
        }
        let state = sqlx::query(
            "SELECT status, downloaded_at IS NOT NULL AS downloaded, \
                    COALESCE(expires_at <= now(), false) AS expired, error \
             FROM gather_export_job \
             WHERE id = $1 AND owner_id = $2 AND tenant_id IS NOT DISTINCT FROM $3",
        )
        .bind(export_id)
        .bind(owner)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await
        .context("read the export")?;
        let Some(state) = state else {
            return Ok(DownloadStart::NotFound);
        };
        let status: String = state.get("status");
        let downloaded: bool = state.get("downloaded");
        let expired: bool = state.get("expired");
        let error: Option<String> = state.get("error");
        Ok(match status.as_str() {
            "queued" | "running" => DownloadStart::NotReady("The export is still running.".into()),
            "failed" | "cancelled" => DownloadStart::Gone(
                error.unwrap_or_else(|| "The export did not finish.".to_string()),
            ),
            _ if downloaded => DownloadStart::Gone("The export was downloaded.".into()),
            _ if expired || status == "expired" => {
                DownloadStart::Gone("The export expired.".into())
            }
            _ => DownloadStart::NotReady("The export is being downloaded.".into()),
        })
    }

    /// The bytes of the parts of `download`, one after the other, read as they
    /// are sent. When the last has been sent the export is marked downloaded
    /// and the parts are deleted. A read that fails ends the stream with the
    /// error, and a stream that is dropped before its end (the client went
    /// away) gives the download back, so it can be asked for again.
    pub fn stream(
        &self,
        export_id: Uuid,
        download: Download,
    ) -> impl futures_core::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
        use tokio_stream::StreamExt;
        let executor = self.clone();
        async_stream::try_stream! {
            let mut lease = Lease {
                executor: executor.clone(),
                export_id,
                claim: download.claim,
                armed: true,
            };
            for uri in &download.uris {
                // A stream that is still sending keeps its claim, so no other
                // download or sweep takes the file from under it.
                match executor.renew_download(export_id, lease.claim).await {
                    Some(renewed) => lease.claim = renewed,
                    None => {
                        lease.armed = false;
                        Err(std::io::Error::other("the download was taken over"))?;
                        return;
                    }
                }
                let part = match executor.files.storage().read_stream(uri, None).await {
                    Ok(part) => part,
                    Err(e) => {
                        Err(std::io::Error::other(e.to_string()))?;
                        return;
                    }
                };
                let mut chunks = part.stream;
                while let Some(chunk) = chunks.next().await {
                    match chunk {
                        Ok(bytes) => yield bytes,
                        Err(e) => {
                            Err(std::io::Error::other(e.to_string()))?;
                            return;
                        }
                    }
                }
            }
            if executor.finish_download(export_id, lease.claim, &download.uris).await {
                lease.armed = false;
            } else {
                // Not marked downloaded: the response must not end as a
                // complete file while the export stays available.
                Err(std::io::Error::other("the download could not be completed"))?;
            }
        }
    }

    /// Extend a download claimed at `claim`: the new claim, or `None` when it
    /// is no longer this stream's.
    async fn renew_download(
        &self,
        export_id: Uuid,
        claim: chrono::DateTime<chrono::Utc>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        sqlx::query_scalar(
            "UPDATE gather_export_job SET download_started_at = clock_timestamp() \
             WHERE id = $1 AND download_started_at = $2 AND downloaded_at IS NULL \
             RETURNING download_started_at",
        )
        .bind(export_id)
        .bind(claim)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten()
    }

    /// Give a download claimed at `claim` back.
    async fn release_download(&self, export_id: Uuid, claim: chrono::DateTime<chrono::Utc>) {
        let _ = sqlx::query(
            "UPDATE gather_export_job SET download_started_at = NULL \
             WHERE id = $1 AND download_started_at = $2 AND downloaded_at IS NULL",
        )
        .bind(export_id)
        .bind(claim)
        .execute(&self.pool)
        .await;
    }

    /// Mark an export claimed at `claim` downloaded and delete its parts.
    /// Whether it was marked.
    async fn finish_download(
        &self,
        export_id: Uuid,
        claim: chrono::DateTime<chrono::Utc>,
        uris: &[String],
    ) -> bool {
        let marked = sqlx::query(
            "UPDATE gather_export_job SET downloaded_at = now() \
             WHERE id = $1 AND downloaded_at IS NULL AND download_started_at = $2",
        )
        .bind(export_id)
        .bind(claim)
        .execute(&self.pool)
        .await;
        match marked {
            Ok(done) if done.rows_affected() == 1 => {}
            Ok(_) => return false,
            Err(e) => {
                tracing::warn!(error = %e, "could not mark an export downloaded");
                return false;
            }
        }
        // A part that cannot be deleted now is deleted by the sweep, which
        // reads `downloaded_at`.
        let mut all = true;
        for uri in uris {
            if self.files.storage().delete(uri).await.is_err() {
                all = false;
            }
        }
        if all {
            let _ = sqlx::query("UPDATE gather_export_job SET parts = '[]'::jsonb WHERE id = $1")
                .bind(export_id)
                .execute(&self.pool)
                .await;
        }
        true
    }

    /// Delete the parts of exports that expired or were downloaded, at most
    /// `SWEEP_BATCH` a pass, and the rows of old finished ones. Returns how
    /// many exports lost their parts.
    pub async fn sweep(&self) -> Result<u64> {
        let mut tx = self.pool.begin().await.context("begin the sweep")?;
        let due = sqlx::query(
            "SELECT id, parts FROM gather_export_job \
             WHERE parts <> '[]'::jsonb AND (expires_at <= now() OR downloaded_at IS NOT NULL) \
               AND (download_started_at IS NULL OR downloaded_at IS NOT NULL \
                    OR download_started_at < now() - make_interval(secs => $2)) \
             ORDER BY expires_at LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(SWEEP_BATCH)
        .bind(DOWNLOAD_LEASE_SECS as f64)
        .fetch_all(&mut *tx)
        .await
        .context("find expired exports")?;
        let mut swept = 0;
        for row in due {
            let id: Uuid = row.get("id");
            let parts: serde_json::Value = row.get("parts");
            let mut deleted = true;
            for uri in uris_of(&parts) {
                if let Err(e) = self.files.storage().delete(&uri).await {
                    tracing::warn!(export_id = %id, error = %e, "could not delete an export part");
                    deleted = false;
                }
            }
            if deleted {
                sqlx::query(
                    "UPDATE gather_export_job SET parts = '[]'::jsonb, \
                        status = CASE WHEN status = 'ready' AND downloaded_at IS NULL \
                                      THEN 'expired' ELSE status END \
                     WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await
                .context("clear the parts")?;
                swept += 1;
            }
        }
        // The rows themselves go a week after they stopped holding files.
        sqlx::query(
            "DELETE FROM gather_export_job WHERE id IN ( \
                SELECT id FROM gather_export_job \
                WHERE parts = '[]'::jsonb AND status NOT IN ('queued', 'running') \
                  AND COALESCE(finished_at, created) < now() - interval '7 days' \
                LIMIT $1 FOR UPDATE SKIP LOCKED)",
        )
        .bind(SWEEP_BATCH)
        .execute(&mut *tx)
        .await
        .context("remove old exports")?;
        tx.commit().await.context("commit the sweep")?;
        Ok(swept)
    }
}

/// What reading a window came to.
enum WindowOutcome {
    Rows(crate::gather::ExportWindow),
    Failed(String),
}

/// What a job did to storage.
enum WrittenPart {
    Written {
        part: serde_json::Value,
        cursor: Option<Uuid>,
        rows: u64,
        skipped: u64,
        done: bool,
    },
    Failed(String),
}

/// Where part `part` of an export is stored: keyed by site, export and part
/// number, so a job that runs again writes the same file.
fn part_uri(tenant: Option<Uuid>, export_id: Uuid, part: i32, extension: &str) -> String {
    let tenant = tenant.map_or_else(|| "network".to_string(), |t| t.to_string());
    crate::file::address::uri_of(&format!(
        "data-export/gather/{tenant}/{export_id}/part-{part:05}.{extension}"
    ))
}

/// The URIs of the parts a `parts` column names, in order.
pub(crate) fn uris_of(parts: &serde_json::Value) -> Vec<String> {
    parts
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("uri").and_then(|u| u.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn delete_queue_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    queue_row: i64,
) -> Result<()> {
    sqlx::query("DELETE FROM plugin_queue WHERE id = $1")
        .bind(queue_row)
        .execute(&mut **tx)
        .await
        .context("delete the finished job")?;
    Ok(())
}

/// The export a job payload names, and its part.
pub fn job_of(payload: &serde_json::Value) -> Option<(Uuid, i32)> {
    let export = payload
        .get("export_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())?;
    let part = payload
        .get("part")
        .and_then(|v| v.as_i64())
        .and_then(|v| i32::try_from(v).ok())?;
    Some((export, part))
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn json_lines_writes_one_row_per_line() {
        let rows = vec![serde_json::json!({"id": 1}), serde_json::json!({"id": 2})];
        let bytes = JsonLines.encode(&rows).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "{\"id\":1}\n{\"id\":2}\n"
        );
        assert!(JsonLines.encode(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_payload_names_its_export_and_part() {
        let id = Uuid::now_v7();
        let payload = serde_json::json!({ "export_id": id, "part": 3 });
        assert_eq!(job_of(&payload), Some((id, 3)));
        assert_eq!(job_of(&serde_json::json!({ "part": 3 })), None);
    }

    #[test]
    fn parts_are_named_in_order() {
        let parts = serde_json::json!([{"uri": "a"}, {"uri": "b"}]);
        assert_eq!(uris_of(&parts), vec!["a".to_string(), "b".to_string()]);
    }
}
