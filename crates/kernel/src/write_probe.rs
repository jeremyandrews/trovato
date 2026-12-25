//! The write probe: proof, once a minute, that this server can still write.
//!
//! Request counts and `/health/ready` do not see a broken write path while no
//! one writes: a bucket permission lost at night, a full disk, a database that
//! turned read only. With `WRITE_PROBE=true` each server therefore writes,
//! reads back and deletes a row in Postgres and a file in the file store every
//! minute, and exports the result as `trovato_write_probe_ok{store="..."}` (1
//! or 0) on `/metrics` (`docs/design/production-hosting.md`, decision 11).
//!
//! It runs in every server, not once per install as cron does: a server whose
//! own credentials or mount broke must say so itself. Off by default: an
//! install nobody scrapes gains nothing from it.

use std::time::Duration;

use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::file::FileStorage;
use crate::metrics::{Metrics, WriteProbeLabels};

/// How often a server probes.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// How long one store may take: slower than this, a visitor's write would have
/// failed too. Both stores fit within one [`INTERVAL`].
pub const LIMIT: Duration = Duration::from_secs(20);

/// A row left by a server that died between its insert and its delete is
/// removed by any server's probe once it is this old, in seconds.
const LEFTOVER_SECS: f64 = 3600.0;

/// Write, read back and delete a row in Postgres.
///
/// Three statements, each committed by itself: a write that only a rollback
/// would have followed proves less than one that reached the disk.
///
/// # Errors
///
/// What Postgres answered, or that the row did not come back.
pub async fn check_database(pool: &PgPool) -> anyhow::Result<()> {
    let id = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO write_probe (id) VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await?;
    let found: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM write_probe WHERE id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await?;
    let deleted = sqlx::query(
        "DELETE FROM write_probe WHERE id = $1 OR written_at < now() - make_interval(secs => $2)",
    )
    .bind(id)
    .bind(LEFTOVER_SECS)
    .execute(pool)
    .await?
    .rows_affected();
    anyhow::ensure!(found, "the row written was not read back");
    anyhow::ensure!(deleted > 0, "the row written was not deleted");
    Ok(())
}

/// Run one check within [`LIMIT`].
async fn bounded(check: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    match tokio::time::timeout(LIMIT, check).await {
        Ok(result) => result,
        Err(_) => anyhow::bail!("no answer within {} seconds", LIMIT.as_secs()),
    }
}

/// Probe both stores once, record each result in `metrics` and return them,
/// the database's first. `was_ok` is the probe before's answer: a change is
/// logged once, not once a minute for as long as an outage lasts.
pub async fn run_once(
    pool: &PgPool,
    files: &dyn FileStorage,
    metrics: &Metrics,
    was_ok: [bool; 2],
) -> [bool; 2] {
    let (database, files) =
        tokio::join!(bounded(check_database(pool)), bounded(files.check_usable()));
    let now_ok = [database.is_ok(), files.is_ok()];
    for ((store, result), was_ok) in [("database", database), ("files", files)]
        .into_iter()
        .zip(was_ok)
    {
        match &result {
            Err(e) if was_ok => warn!(store, error = %format!("{e:#}"), "write probe failed"),
            Ok(()) if !was_ok => info!(store, "write probe passes again"),
            _ => {}
        }
        metrics
            .write_probe_ok
            .get_or_create(&WriteProbeLabels { store })
            .set(i64::from(result.is_ok()));
    }
    now_ok
}

/// Probe every [`INTERVAL`] until `shutdown`.
pub async fn run(
    pool: PgPool,
    files: std::sync::Arc<dyn FileStorage>,
    metrics: std::sync::Arc<Metrics>,
    shutdown: CancellationToken,
) {
    let mut tick = tokio::time::interval(INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // A failure at the first probe is news; a pass is not.
    let mut ok = [true; 2];
    loop {
        tokio::select! {
            _ = tick.tick() => ok = run_once(&pool, files.as_ref(), &metrics, ok).await,
            () = shutdown.cancelled() => return,
        }
    }
}
