//! Batch operations API for long-running tasks.
//!
//! This module provides an API for starting, monitoring, and retrieving
//! results of long-running background operations. The bulk actions of the
//! content list and `/api/v1/batch` are the operations it runs: they are
//! registered in [`BulkActionRegistry`] and run by [`BatchExecutor`].

mod actions;
mod executor;
mod service;
mod types;

pub use actions::{BulkAction, BulkActionRegistry, BulkOp, BulkParams};
pub use executor::{
    BATCH_QUEUE_NAME, BatchExecutor, CHUNK, INLINE_MAX, KERNEL_BATCH_PLUGIN, Step, SubmitError,
    Submitted,
};
pub use service::BatchService;
pub use types::{BatchOperation, BatchProgress, BatchStatus, CreateBatch};
