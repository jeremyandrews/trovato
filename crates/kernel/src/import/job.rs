//! Import jobs: `trovato import` handed to the running server (B458).
//!
//! Every `trovato` process pays the same startup floor before it reads a
//! line: the plugins compiled, the templates parsed, the pools opened. An
//! import run as its own process paid it a second time beside the server it
//! was importing into. A job instead hands the file to the server already
//! serving the site, which runs [`super::import`] inside its own process,
//! with the plugins, templates and pools it already holds, and adds only the
//! import's per record memory (`docs/design/import.md`, "Imports run inside
//! the server").
//!
//! The command stores the file through the site's file storage as a private
//! upload (a working name the file routes refuse, [`is_upload_name`]) and
//! records an `import_job` row for one tenant. A server claims queued jobs,
//! streams the upload line by line and runs the import in the job's tenant
//! scope, then removes the upload, whether the job succeeded or failed. A
//! removal that fails is tried again before the server next claims a job.
//!
//! Two fixed rules, not settings: a server process runs at most one import at
//! a time (its worker runs one job, then the next), and a tenant has at most
//! one running import across every server (the unique index
//! `import_job_one_running_per_tenant`); further jobs wait, queued, until the
//! tenant's job before them has finished, its work after the commit included.
//!
//! The job is marked succeeded inside the import's own transaction
//! (`JobRun::confirm_in`), so the two commit together or not at all. A
//! running job's server writes a heartbeat every few seconds; a job whose
//! heartbeat stops (its server stopped, so its transaction rolled back and
//! nothing was written) is marked failed by whichever server or waiting
//! command next looks ([`fail_orphans`]), and is never run again by itself.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use super::{ImportFailed, ImportReport, Input, RECORD_TYPES};
use crate::file::FileStorage;
use crate::state::AppState;

/// What a server reads a job's upload through: the storage's byte stream,
/// buffered, so the import takes it one line at a time.
pub type StoredReader =
    tokio_util::io::StreamReader<Pin<Box<dyn Stream<Item = std::io::Result<Bytes>> + Send>>, Bytes>;

/// The Postgres `NOTIFY` channel a new or finished job is announced on, so a
/// server claims it at once rather than at its next recheck.
pub const NOTIFY_CHANNEL: &str = "trovato_import_job";

/// How often a running job's server renews its heartbeat.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);

/// A running job whose heartbeat is older than this belongs to a server that
/// has stopped (or stalled for a minute): it is failed when next seen.
pub const ORPHAN_AFTER_SECS: i64 = 60;

/// How often an idle server looks for queued jobs without being told: what a
/// lost `NOTIFY` costs at most.
const RECHECK_EVERY: Duration = Duration::from_secs(30);

/// The start of an upload's working name. The file routes refuse every path
/// with a component that starts with it (`routes::file::is_original_upload_path`),
/// so an upload is never served, whatever the storage.
pub const UPLOAD_PREFIX: &str = ".trovato-import-";

/// Whether a path component is an import job's upload.
pub fn is_upload_name(component: &str) -> bool {
    component
        .as_bytes()
        .get(..UPLOAD_PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(UPLOAD_PREFIX.as_bytes()))
}

/// Where a job's upload is stored.
pub fn upload_uri(job: Uuid) -> String {
    crate::file::address::uri_of(&format!("{UPLOAD_PREFIX}{}.ndjson", job.simple()))
}

/// A job's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// Waiting for a server.
    Queued,
    /// Claimed, and being imported.
    Running,
    /// Imported (or, for a dry run, checked).
    Succeeded,
    /// Refused or abandoned; nothing was written.
    Failed,
}

impl JobState {
    fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            other => anyhow::bail!("unknown import job state '{other}'"),
        })
    }
}

/// One `import_job` row, as the command waiting on it reads it.
#[derive(Debug, Clone)]
pub struct Job {
    /// The job's id.
    pub id: Uuid,
    /// The tenant it imports into.
    pub tenant_id: Uuid,
    /// The file's name, for messages.
    pub source: String,
    /// Where the upload is stored.
    pub file_uri: String,
    /// Check everything, write nothing.
    pub dry_run: bool,
    /// Where it is.
    pub state: JobState,
    /// The last line read, while running.
    pub progress: i64,
    /// What it did, once it has succeeded.
    pub report: Option<ImportReport>,
    /// Why it failed.
    pub error: Option<String>,
    /// The line that failed, when one did.
    pub error_line: Option<i64>,
    /// The server that claimed it.
    pub claimed_by: Option<String>,
    /// Whether the job has finished in full: its run over and its result
    /// recorded. The tenant's next job waits until then.
    pub finished: bool,
    /// Whether its upload is gone from the server's storage.
    pub upload_removed: bool,
}

#[derive(sqlx::FromRow)]
struct JobRow {
    id: Uuid,
    tenant_id: Uuid,
    source: String,
    file_uri: String,
    dry_run: bool,
    state: String,
    progress: i64,
    report: Option<serde_json::Value>,
    error: Option<String>,
    error_line: Option<i64>,
    claimed_by: Option<String>,
    finished: Option<i64>,
    upload_removed: bool,
}

const JOB_COLUMNS: &str = "id, tenant_id, source, file_uri, dry_run, state, progress, report, \
                           error, error_line, claimed_by, finished, upload_removed";

impl JobRow {
    fn into_job(self) -> Result<Job> {
        Ok(Job {
            id: self.id,
            tenant_id: self.tenant_id,
            source: self.source,
            file_uri: self.file_uri,
            dry_run: self.dry_run,
            state: JobState::parse(&self.state)?,
            progress: self.progress,
            report: self
                .report
                .map(|r| report_from_json(r, self.dry_run))
                .transpose()?,
            error: self.error,
            error_line: self.error_line,
            claimed_by: self.claimed_by,
            finished: self.finished.is_some(),
            upload_removed: self.upload_removed,
        })
    }
}

/// An [`ImportReport`] as a job stores it.
#[derive(Serialize, Deserialize)]
struct StoredReport {
    records: usize,
    counts: std::collections::BTreeMap<String, super::Counts>,
    #[serde(default)]
    cache_note: Option<String>,
    #[serde(default)]
    file_cleanup_warnings: Vec<String>,
    #[serde(default)]
    refused: Vec<super::ImportRefusal>,
    #[serde(default)]
    warnings: Vec<String>,
}

fn report_to_json(report: &ImportReport) -> serde_json::Value {
    let stored = StoredReport {
        records: report.records,
        counts: report
            .counts
            .iter()
            .map(|(t, c)| ((*t).to_string(), *c))
            .collect(),
        cache_note: report.cache_note.clone(),
        file_cleanup_warnings: report.file_cleanup_warnings.clone(),
        refused: report.refused.clone(),
        warnings: report.warnings.clone(),
    };
    serde_json::to_value(stored).unwrap_or(serde_json::Value::Null)
}

pub(crate) fn report_from_json(value: serde_json::Value, dry_run: bool) -> Result<ImportReport> {
    let stored: StoredReport =
        serde_json::from_value(value).context("an import job's report could not be read")?;
    let mut counts = std::collections::BTreeMap::new();
    for (name, c) in stored.counts {
        let Some(t) = RECORD_TYPES.iter().find(|t| **t == name) else {
            anyhow::bail!("an import job's report names an unknown record type '{name}'");
        };
        counts.insert(*t, c);
    }
    Ok(ImportReport {
        dry_run,
        records: stored.records,
        counts,
        cache_note: stored.cache_note,
        file_cleanup_warnings: stored.file_cleanup_warnings,
        refused: stored.refused,
        warnings: stored.warnings,
    })
}

/// This process's name as a claimer: host, process id and a random part, so
/// two processes never share one, even across a restart that reuses the id.
pub fn instance_name() -> String {
    let host = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "unknown-host".to_string());
    let random = Uuid::new_v4().simple().to_string();
    format!("{host}:{}:{}", std::process::id(), &random[..12])
}

/// Store `data` as a job's upload and queue the job for `tenant`.
///
/// The upload is written first and the row second, so a server never claims
/// a job whose file is not there yet; a row that cannot be written removes
/// the upload again.
pub async fn enqueue(
    pool: &PgPool,
    storage: &dyn FileStorage,
    tenant: Uuid,
    source: &str,
    data: &[u8],
    dry_run: bool,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    let uri = upload_uri(id);
    storage
        .write(&uri, data)
        .await
        .context("failed to store the import file for the server")?;
    let queued = async {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO import_job (id, tenant_id, source, file_uri, dry_run, state, created) \
             VALUES ($1, $2, $3, $4, $5, 'queued', EXTRACT(EPOCH FROM now())::bigint)",
        )
        .bind(id)
        .bind(tenant)
        .bind(source)
        .bind(&uri)
        .bind(dry_run)
        .execute(&mut *tx)
        .await?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(NOTIFY_CHANNEL)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
    .await;
    if let Err(e) = queued {
        let _ = storage.delete(&uri).await;
        return Err(anyhow::Error::new(e).context("failed to queue the import job"));
    }
    Ok(id)
}

/// The job `id`, as it stands.
pub async fn load(pool: &PgPool, id: Uuid) -> Result<Option<Job>> {
    let sql = format!("SELECT {JOB_COLUMNS} FROM import_job WHERE id = $1");
    let row: Option<JobRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to read the import job")?;
    row.map(JobRow::into_job).transpose()
}

/// Take back a job no server has claimed yet: its row and its upload are
/// removed. `false` when a server claimed it first.
pub async fn withdraw(pool: &PgPool, storage: &dyn FileStorage, id: Uuid) -> Result<bool> {
    let uri: Option<String> = sqlx::query_scalar(
        "DELETE FROM import_job WHERE id = $1 AND state = 'queued' RETURNING file_uri",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("failed to withdraw the import job")?;
    let Some(uri) = uri else {
        return Ok(false);
    };
    if let Err(e) = storage.delete(&uri).await {
        warn!(uri = %uri, error = %format!("{e:#}"), "import job: failed to remove a withdrawn upload");
    }
    Ok(true)
}

/// Fail every job whose server stopped while running it, and remove its
/// upload. Its transaction ended with its server's connection, so nothing it
/// read was written; the job is not queued again. Returns how many.
pub async fn fail_orphans(pool: &PgPool, storage: &dyn FileStorage) -> Result<usize> {
    let orphans: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "UPDATE import_job SET \
            state = CASE WHEN state = 'running' THEN 'failed' ELSE state END, \
            error = CASE WHEN state = 'running' THEN \
                'the server running this import stopped before it finished; nothing was \
                 imported' ELSE error END, \
            finished = EXTRACT(EPOCH FROM now())::bigint \
         WHERE state IN ('running', 'succeeded') AND finished IS NULL \
           AND heartbeat < EXTRACT(EPOCH FROM now())::bigint - $1 \
         RETURNING id, file_uri, claimed_by",
    )
    .bind(ORPHAN_AFTER_SECS)
    .fetch_all(pool)
    .await
    .context("failed to look for abandoned import jobs")?;
    for (id, uri, claimed_by) in &orphans {
        warn!(
            job = %id, claimed_by = claimed_by.as_deref().unwrap_or("?"),
            "import job abandoned by a stopped server: marked failed"
        );
        match storage.delete(uri).await {
            Ok(()) => {
                sqlx::query("UPDATE import_job SET upload_removed = true WHERE id = $1")
                    .bind(id)
                    .execute(pool)
                    .await
                    .context("failed to record an import upload's removal")?;
            }
            Err(e) => {
                warn!(uri = %uri, error = %format!("{e:#}"), "import job: failed to remove an abandoned upload; tried again later");
            }
        }
    }
    Ok(orphans.len())
}

/// How many left over uploads one sweep removes at most.
const UPLOADS_PER_SWEEP: i64 = 100;

/// Remove the uploads of finished jobs whose removal failed when they ended,
/// and record each removal, so no import file stays in the site's storage.
/// Run by a server, with its own storage, before it claims a job.
pub async fn remove_left_uploads(pool: &PgPool, storage: &dyn FileStorage) -> Result<()> {
    let left: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, file_uri FROM import_job \
         WHERE finished IS NOT NULL AND NOT upload_removed ORDER BY finished DESC LIMIT $1",
    )
    .bind(UPLOADS_PER_SWEEP)
    .fetch_all(pool)
    .await
    .context("failed to look for import uploads left behind")?;
    for (id, uri) in left {
        if let Err(e) = storage.delete(&uri).await {
            warn!(job = %id, uri = %uri, error = %format!("{e:#}"), "import job: failed to remove its upload; tried again later");
            continue;
        }
        sqlx::query("UPDATE import_job SET upload_removed = true WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await
            .context("failed to record an import upload's removal")?;
    }
    Ok(())
}

/// Remove the upload of job `id` from `storage` once the job is over:
/// finished, withdrawn or gone. `false`, removing nothing, while the job is
/// still queued or running, since its server reads the upload yet.
pub async fn remove_upload_if_over(
    pool: &PgPool,
    storage: &dyn FileStorage,
    id: Uuid,
) -> Result<bool> {
    if load(pool, id).await?.is_some_and(|job| !job.finished) {
        return Ok(false);
    }
    storage.delete(&upload_uri(id)).await?;
    Ok(true)
}

/// The queued jobs a claim may take: their tenant has no import unfinished.
const ELIGIBLE: &str = "j.state = 'queued' \
    AND NOT EXISTS (SELECT 1 FROM import_job r \
                    WHERE r.tenant_id = j.tenant_id \
                      AND r.state IN ('running', 'succeeded') \
                      AND r.finished IS NULL)";

/// Claim the oldest queued job whose tenant has no import unfinished, for
/// `instance`. A job that has committed but not yet finished (its upload
/// and its result still being dealt with) holds its tenant's turn too. `None`
/// when there is none to claim, including when another server claimed the
/// same tenant's job at the same moment (the unique index on a running job's
/// tenant refuses the second).
///
/// On a `host` mode install the sites take turns (BG66b): the claim takes the
/// oldest eligible job of the first site after the one the last claim served,
/// in tenant order, wrapping round. A site with three imports queued takes
/// its turn once, not three times ahead of every later site. The turn is kept
/// in `background_turn`, read and moved in this one statement, and the
/// `(tenant_id, created, id)` index finds a site's oldest job without reading
/// the rest of the queue.
pub async fn claim<'e, E>(executor: E, instance: &str) -> Result<Option<Job>>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    claim_with(executor, instance, crate::background_fair::hosted()).await
}

/// [`claim`], with whether the sites take turns given rather than read from the
/// install, so a test can run either claim in one process.
pub async fn claim_with<'e, E>(executor: E, instance: &str, hosted: bool) -> Result<Option<Job>>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let sql = if hosted {
        format!(
            "WITH cur AS MATERIALIZED ( \
                SELECT COALESCE((SELECT cursor FROM background_turn \
                                 WHERE resource = 'import' FOR UPDATE), \
                                '00000000-0000-0000-0000-000000000000'::uuid) AS c), \
             nxt AS MATERIALIZED ( \
                SELECT COALESCE( \
                  (SELECT j.id FROM import_job j, cur \
                    WHERE {ELIGIBLE} AND j.tenant_id > cur.c \
                    ORDER BY j.tenant_id, j.created, j.id LIMIT 1 \
                    FOR UPDATE OF j SKIP LOCKED), \
                  (SELECT j.id FROM import_job j \
                    WHERE {ELIGIBLE} \
                    ORDER BY j.tenant_id, j.created, j.id LIMIT 1 \
                    FOR UPDATE OF j SKIP LOCKED)) AS id), \
             served AS ( \
                INSERT INTO background_turn (resource, cursor) \
                SELECT 'import', tenant_id FROM import_job \
                 WHERE id = (SELECT id FROM nxt) \
                ON CONFLICT (resource) DO UPDATE \
                  SET cursor = EXCLUDED.cursor, updated = now()) \
             UPDATE import_job SET state = 'running', claimed_by = $1, \
                started = EXTRACT(EPOCH FROM now())::bigint, \
                heartbeat = EXTRACT(EPOCH FROM now())::bigint \
             WHERE id = (SELECT id FROM nxt) \
             RETURNING {JOB_COLUMNS}"
        )
    } else {
        format!(
            "UPDATE import_job SET state = 'running', claimed_by = $1, \
                started = EXTRACT(EPOCH FROM now())::bigint, \
                heartbeat = EXTRACT(EPOCH FROM now())::bigint \
             WHERE id = ( \
                SELECT j.id FROM import_job j WHERE {ELIGIBLE} \
                ORDER BY j.created, j.id LIMIT 1 FOR UPDATE SKIP LOCKED) \
             RETURNING {JOB_COLUMNS}"
        )
    };
    let claimed: Result<Option<JobRow>, sqlx::Error> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(instance)
        .fetch_optional(executor)
        .await;
    match claimed {
        Ok(row) => row.map(JobRow::into_job).transpose(),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context("failed to claim an import job")),
    }
}

/// A claimed job while it runs: what `import_from` reports its
/// progress to and confirms the job through.
pub(crate) struct JobRun {
    id: Uuid,
    instance: String,
    progress: Arc<AtomicUsize>,
}

impl JobRun {
    /// The import has read through line `line`.
    pub(crate) fn progress(&self, line: usize) {
        self.progress.store(line, Ordering::Relaxed);
    }

    /// Mark the job succeeded inside the import's own transaction, just
    /// before it commits. Fails, and so rolls the import back, when the job
    /// is no longer this server's to finish: [`fail_orphans`] found its
    /// heartbeat stale and failed it while this run was stalled.
    pub(crate) async fn confirm_in(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        report: &ImportReport,
    ) -> Result<()> {
        let confirmed = sqlx::query(
            "UPDATE import_job SET state = 'succeeded', progress = $3, report = $4 \
             WHERE id = $1 AND claimed_by = $2 AND state = 'running'",
        )
        .bind(self.id)
        .bind(&self.instance)
        .bind(self.progress.load(Ordering::Relaxed) as i64)
        .bind(report_to_json(report))
        .execute(&mut **tx)
        .await
        .context("failed to record the import job's result")?;
        if confirmed.rows_affected() != 1 {
            anyhow::bail!(
                "the import job was given up as abandoned while it ran; nothing was imported"
            );
        }
        Ok(())
    }
}

/// Run a claimed job to its end in this process: stream its upload, import
/// it in its tenant's scope, record the result, remove the upload and tell
/// the other servers a tenant's turn is free.
pub async fn run_claimed(state: &AppState, job: Job, instance: &str) {
    let progress = Arc::new(AtomicUsize::new(0));
    let run = JobRun {
        id: job.id,
        instance: instance.to_string(),
        progress: progress.clone(),
    };

    // The heartbeat, until the job's result is recorded, or this future is
    // dropped: a job cut off stops beating, and is failed as abandoned.
    let beating = CancellationToken::new();
    let _stop_beating = beating.clone().drop_guard();
    let heartbeat = {
        let pool = state.db().clone();
        let beating = beating.clone();
        let instance = instance.to_string();
        let id = job.id;
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(HEARTBEAT_EVERY);
            loop {
                tokio::select! {
                    () = beating.cancelled() => break,
                    _ = interval.tick() => {
                        let beat = sqlx::query(
                            "UPDATE import_job SET heartbeat = EXTRACT(EPOCH FROM now())::bigint, \
                             progress = GREATEST(progress, $3) \
                             WHERE id = $1 AND claimed_by = $2 AND finished IS NULL",
                        )
                        .bind(id)
                        .bind(&instance)
                        .bind(progress.load(Ordering::Relaxed) as i64)
                        .execute(&pool)
                        .await;
                        if let Err(e) = beat {
                            warn!(job = %id, error = %e, "import job heartbeat failed");
                        }
                    }
                }
            }
        })
    };

    info!(job = %job.id, tenant = %job.tenant_id, source = %job.source, dry_run = job.dry_run, "import job started");
    let scope = crate::tenant_scope::Scope {
        tenant: job.tenant_id,
        network_host: job.tenant_id == crate::models::tenant::DEFAULT_TENANT_ID,
    };
    let outcome = crate::tenant_scope::scope(scope, async {
        let stream = state
            .files()
            .storage()
            .read_stream(&job.file_uri, None)
            .await
            .context(
                "the server could not read the import file from its file storage: the command \
                 and the server must use the same storage (FILE_STORAGE, and UPLOADS_DIR for a \
                 directory), or import with --in-process",
            )?;
        let bytes: Pin<Box<dyn Stream<Item = std::io::Result<Bytes>> + Send>> =
            Box::pin(tokio_stream::StreamExt::map(stream.stream, |chunk| {
                chunk.map_err(|e| std::io::Error::other(format!("{e:#}")))
            }));
        let reader: StoredReader = tokio_util::io::StreamReader::new(bytes);
        let lines = tokio::io::AsyncBufReadExt::lines(reader);
        super::import_from::<std::io::Empty>(
            state,
            Input::Stored(lines),
            job.dry_run,
            super::ImportOptions::default(),
            // A job carries no `--as`: `trovato import` runs in its own
            // process when one is given.
            &crate::services::operator::Operator::System,
            Some(&run),
        )
        .await
    })
    .await;

    // Removed before the result is recorded; a removal that fails is
    // recorded too, and tried again by the abandoned job sweep.
    let upload_removed = match state.files().storage().delete(&job.file_uri).await {
        Ok(()) => true,
        Err(e) => {
            warn!(uri = %job.file_uri, error = %format!("{e:#}"), "import job: failed to remove its upload; tried again later");
            false
        }
    };
    let recorded = match &outcome {
        Ok(report) => {
            sqlx::query(
                "UPDATE import_job SET state = 'succeeded', progress = GREATEST(progress, $3), \
             report = $4, upload_removed = $5, finished = EXTRACT(EPOCH FROM now())::bigint \
             WHERE id = $1 AND claimed_by = $2 AND state IN ('running', 'succeeded') \
               AND finished IS NULL",
            )
            .bind(job.id)
            .bind(instance)
            .bind(report.records as i64)
            .bind(report_to_json(report))
            .bind(upload_removed)
            .execute(state.db())
            .await
        }
        Err(e) => {
            let (message, line) = match e.downcast_ref::<ImportFailed>() {
                Some(failed) => (failed.message.clone(), Some(failed.line as i64)),
                None => (format!("{e:#}"), None),
            };
            sqlx::query(
                "UPDATE import_job SET state = 'failed', error = $3, error_line = $4, \
                 upload_removed = $5, finished = EXTRACT(EPOCH FROM now())::bigint \
                 WHERE id = $1 AND claimed_by = $2 AND state = 'running' AND finished IS NULL",
            )
            .bind(job.id)
            .bind(instance)
            .bind(message)
            .bind(line)
            .bind(upload_removed)
            .execute(state.db())
            .await
        }
    };
    beating.cancel();
    let _ = heartbeat.await;
    if let Err(e) = recorded {
        warn!(job = %job.id, error = %e, "import job: failed to record its result");
    }
    match &outcome {
        Ok(report) => {
            info!(job = %job.id, records = report.records, changes = report.changes(), "import job succeeded");
        }
        Err(e) => {
            info!(job = %job.id, error = %format!("{e:#}"), "import job failed");
        }
    }

    // A tenant's turn is free: a server holding that tenant's next job
    // claims it now.
    let _ = sqlx::query("SELECT pg_notify($1, $2)")
        .bind(NOTIFY_CHANNEL)
        .bind(job.id.to_string())
        .execute(state.db())
        .await;
}

/// Fail abandoned jobs, then claim and run one queued job, as `instance`.
/// The id of the job run, `None` when there was nothing to claim.
pub async fn run_next(state: &AppState, instance: &str) -> Result<Option<Uuid>> {
    fail_orphans(state.db(), state.files().storage().as_ref()).await?;
    remove_left_uploads(state.db(), state.files().storage().as_ref()).await?;
    let Some(job) = claim(state.db(), instance).await? else {
        return Ok(None);
    };
    let id = job.id;
    run_claimed(state, job, instance).await;
    Ok(Some(id))
}

/// The key of the shared advisory lock every server that runs import jobs
/// holds for as long as it runs, on its worker's listening connection
/// ([`run_worker`]). The lock is the database's own record of which
/// servers are serving it: it goes when the server's connection does, crash
/// included, and a command pointed at another site's database never sees it.
pub const PRESENCE_LOCK: i64 = 0x0B45_8000_0000_0001;

/// Whether a server that runs import jobs is serving this database: one
/// holds [`PRESENCE_LOCK`].
pub async fn server_present(pool: &PgPool) -> Result<bool> {
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND granted \
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
           AND ((classid::bigint << 32) | objid::bigint) = $1 AND objsubid = 1)",
    )
    .bind(PRESENCE_LOCK)
    .fetch_one(pool)
    .await
    .context("failed to ask whether a server is running")?;
    Ok(present)
}

/// The import worker of `trovato serve`: one per process, so the process
/// runs at most one import at a time. Renews the server's presence, wakes
/// for a new job (Postgres `NOTIFY`) or every 30 seconds, and runs
/// queued jobs one after another. From `shutdown` on it claims nothing; a job
/// already running finishes, or ends with the process and is failed as
/// abandoned when next seen.
pub async fn run_worker(state: AppState, shutdown: CancellationToken) {
    let instance = instance_name();
    let wake = Arc::new(Notify::new());
    let listener = tokio::spawn(listen(state.db().clone(), wake.clone(), shutdown.clone()));
    info!(instance = %instance, "Import worker started");
    loop {
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            match run_next(&state, &instance).await {
                Ok(Some(_)) => continue,
                Ok(None) => break,
                Err(e) => {
                    warn!(error = %format!("{e:#}"), "import worker could not look for jobs");
                    break;
                }
            }
        }
        tokio::select! {
            () = shutdown.cancelled() => break,
            () = wake.notified() => {}
            () = tokio::time::sleep(RECHECK_EVERY) => {}
        }
    }
    // Not aborted: it gives the presence lock back when it sees `shutdown`.
    let _ = listener.await;
    info!(instance = %instance, "Import worker stopped");
}

/// Hold [`PRESENCE_LOCK`] and wake the worker for every job announced on
/// [`NOTIFY_CHANNEL`], both on one connection, so a server that runs import
/// jobs opens one connection for them. A lost connection is replaced and the
/// lock taken again; the worker's recheck covers what is missed meanwhile.
async fn listen(pool: PgPool, wake: Arc<Notify>, shutdown: CancellationToken) {
    loop {
        let connected = async {
            let mut listener = sqlx::postgres::PgListener::connect_with(&pool).await?;
            listener.listen(NOTIFY_CHANNEL).await?;
            sqlx::query("SELECT pg_advisory_lock_shared($1)")
                .bind(PRESENCE_LOCK)
                .execute(&mut listener)
                .await?;
            Ok::<_, sqlx::Error>(listener)
        };
        let mut listener = tokio::select! {
            () = shutdown.cancelled() => return,
            result = connected => match result {
                Ok(listener) => listener,
                Err(e) => {
                    warn!(error = %e, "import worker could not listen for jobs; retrying");
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = tokio::time::sleep(Duration::from_secs(5)) => continue,
                    }
                }
            },
        };
        wake.notify_one();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    // Given back before the connection is: dropping the
                    // listener returns its connection to the pool, which
                    // would keep a session lock, and this server present,
                    // for as long as the pool kept the connection.
                    let _ = sqlx::query("SELECT pg_advisory_unlock_shared($1)")
                        .bind(PRESENCE_LOCK)
                        .execute(&mut listener)
                        .await;
                    return;
                }
                // `try_recv`, not `recv`: a lost connection is reported
                // (`None`) rather than replaced silently, which would drop
                // the presence lock without taking it again.
                received = listener.try_recv() => match received {
                    Ok(Some(_)) => wake.notify_one(),
                    Ok(None) => {
                        warn!("import worker lost its listening connection; reconnecting");
                        break;
                    }
                    Err(e) => {
                        warn!(error = %e, "import worker lost its listening connection; reconnecting");
                        break;
                    }
                },
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn an_upload_has_a_name_the_file_routes_refuse() {
        let id = Uuid::now_v7();
        let uri = upload_uri(id);
        let path = crate::file::address::key_of(&uri).unwrap();
        assert!(is_upload_name(path));
        assert!(is_upload_name(&path.to_ascii_uppercase()));
        assert!(!crate::routes::file::is_original_upload_path(path));
        assert!(!is_upload_name("2026/12/report.ndjson"));
    }

    #[test]
    fn a_report_survives_the_row() {
        let mut report = ImportReport {
            dry_run: true,
            records: 7,
            ..ImportReport::default()
        };
        report.counts.insert(
            "item",
            super::super::Counts {
                created: 3,
                updated: 1,
                unchanged: 2,
                deleted: 1,
            },
        );
        report.cache_note = Some("note".to_string());
        let back = report_from_json(report_to_json(&report), true).unwrap();
        assert_eq!(back.records, 7);
        assert_eq!(back.of("item"), report.of("item"));
        assert_eq!(back.lines(), report.lines());
        assert_eq!(back.cache_note.as_deref(), Some("note"));
    }
}
