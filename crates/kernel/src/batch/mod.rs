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
pub use executor::{
    BATCH_QUEUE_NAME, BatchExecutor, CHUNK, INLINE_MAX, KERNEL_BATCH_PLUGIN, Step, SubmitError,
    Submitted,
};
pub use gather_export::{
    Download, DownloadStart, EXPORT_RETENTION_HOURS, EXPORT_ROWS_PER_JOB, ExportError,
    GATHER_EXPORT_OPERATION, GATHER_EXPORT_QUEUE_NAME, GatherExportExecutor, JsonLines,
    KERNEL_GATHER_EXPORT_PLUGIN, PartEncoder, Requested, job_of,
};
pub use service::BatchService;
pub use types::{BatchOperation, BatchProgress, BatchStatus, CreateBatch};
