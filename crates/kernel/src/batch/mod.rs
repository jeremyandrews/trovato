//! Batch operations API for long-running tasks.
//!
//! This module provides an API for starting, monitoring, and retrieving
//! results of long-running background operations. The bulk actions of the
//! content list and `/api/v1/batch` are the operations it runs: they are
//! registered in [`BulkActionRegistry`] and run by [`BatchExecutor`].

mod actions;
mod executor;
mod gather_export;
mod service;
mod types;

pub use actions::{BulkAction, BulkActionRegistry, BulkOp, BulkParams};
#[cfg(test)]
pub(crate) use executor::stored_scope;
pub use executor::{
    BATCH_QUEUE_NAME, BatchExecutor, CHUNK, INLINE_MAX, KERNEL_BATCH_PLUGIN, Step, SubmitError,
    Submitted,
};
#[cfg(test)]
pub(crate) use gather_export::uris_of;
pub use gather_export::{
    Download, DownloadStart, EXPORT_RETENTION_HOURS, EXPORT_ROWS_PER_JOB, ExportError,
    GATHER_EXPORT_OPERATION, GATHER_EXPORT_QUEUE_NAME, GatherExportExecutor, JsonLines,
    KERNEL_GATHER_EXPORT_PLUGIN, PartEncoder, Requested, job_of,
};
pub use service::BatchService;
pub use types::{BatchOperation, BatchProgress, BatchStatus, CreateBatch};

/// The format of the kernel's own job payloads, their `"v"` field (missing
/// in a payload written before it was numbered: 1). A worker gives a job in a
/// later format back for a server of the release that wrote it
/// (`docs/design/upgrades-and-probes.md`, "Shared state across releases").
pub const JOB_FORMAT: u64 = 1;

/// Whether a later release wrote the job `payload`.
pub fn is_later_job(payload: &serde_json::Value) -> bool {
    payload
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|v| v > JOB_FORMAT)
}

/// The `"v"` of a kernel job payload queued before it was numbered.
pub(crate) const fn first_job_format() -> u64 {
    1
}
