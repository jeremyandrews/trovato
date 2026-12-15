//! The one executor of bulk actions.
//!
//! The content list form and `POST /api/v1/batch` both create a batch record and
//! hand it here. A batch of [`INLINE_MAX`] items or fewer runs in the request
//! that submitted it; a larger one is queued as a kernel job
//! ([`KERNEL_BATCH_PLUGIN`]) that the queue drain runs. Either way the work is
//! [`BatchExecutor::step`]: one chunk of [`CHUNK`] items.
//!
//! Before every chunk the batch is read again (a cancelled batch stops) and
//! the submitting user is loaded and their permissions are read from the
//! database, not the cache. A user who no longer holds what the action needs
//! stops the run and the batch is failed. The items are always changed as that
//! user, never as the background principal, so a selection of items they may
//! not edit counts those items as failed and touches nothing.
//!
//! A plugin action (`<plugin>.<name>`) is one chunk, one tap: the chunk's items
//! are read with one set query, each is checked for `edit` as the submitting
//! user through `check_access`, and the ids that pass go to the declaring
//! plugin's `tap_bulk_action` in one call that runs as that user. Items that
//! were not found or not editable are counted failed and never reach the tap.
//! A statement for a run is then per chunk one user load, the permission
//! reads and one set query, plus whatever the plugin's own `item-api` calls
//! cost per item; the executor itself reads nothing per item.
//!
//! Queries for a run of `N` items in `c = ceil(N / 100)` chunks: per chunk one
//! user load and the permission reads (a constant), and per item exactly the
//! statements one `ItemService::update` or `delete` runs. Nothing is read per
//! item beyond that.

use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use super::actions::{BulkAction, BulkActionRegistry};
use super::service::BatchService;
use super::types::{BatchOperation, BatchStatus, CreateBatch};
use crate::content::ItemService;
use crate::models::User;
use crate::permissions::PermissionService;
use crate::tap::{RequestServices, RequestState, TapDispatcher, UserContext};

/// How many items one chunk works on.
pub const CHUNK: usize = 100;

/// The largest selection that runs in the request that submitted it.
pub const INLINE_MAX: usize = CHUNK;

/// Reserved `plugin_queue.plugin_name` for the kernel's batch jobs. Plugin
/// machine names begin with a lowercase letter, so no plugin can have it; the
/// drain routes these rows to [`BatchExecutor`] and not to a plugin's
/// `tap_queue_worker`.
pub const KERNEL_BATCH_PLUGIN: &str = "__kernel_batch";

/// The one queue of [`KERNEL_BATCH_PLUGIN`].
pub const BATCH_QUEUE_NAME: &str = "batch";

/// Why a batch was not created.
#[derive(Debug)]
pub enum SubmitError {
    /// No bulk action has this name.
    Unknown(String),
    /// The user may not run the action.
    Forbidden,
    /// The parameters do not name a selection the action can run.
    Invalid(String),
    /// The batch could not be stored or queued.
    Internal(anyhow::Error),
}

/// A batch that was created, and whether it has already run.
#[derive(Debug)]
pub struct Submitted {
    /// The batch as it stood when `submit` returned: finished when it ran in
    /// the request, pending when it was queued.
    pub operation: BatchOperation,
    /// Whether a drain of the batch queue is waiting to be started.
    pub queued: bool,
}

/// Whether [`BatchExecutor::step`] has more to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A chunk ran and more are left.
    More,
    /// The batch is finished, failed or cancelled: there is nothing to run.
    Done,
}

/// Runs bulk action batches.
#[derive(Clone)]
pub struct BatchExecutor {
    batch: Arc<BatchService>,
    items: Arc<ItemService>,
    permissions: PermissionService,
    pool: PgPool,
    registry: Arc<BulkActionRegistry>,
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
}

impl BatchExecutor {
    /// An executor over the site's services.
    pub fn new(
        batch: Arc<BatchService>,
        items: Arc<ItemService>,
        permissions: PermissionService,
        pool: PgPool,
        registry: Arc<BulkActionRegistry>,
        dispatcher: Arc<TapDispatcher>,
        services: RequestServices,
    ) -> Self {
        Self {
            batch,
            items,
            permissions,
            pool,
            registry,
            dispatcher,
            services,
        }
    }

    /// The bulk actions this executor runs.
    pub fn registry(&self) -> &BulkActionRegistry {
        &self.registry
    }

    /// Create a batch of the action `name` for `submitter`, after checking the
    /// name, the submitter's permissions and the parameters.
    ///
    /// A selection of [`INLINE_MAX`] or fewer is run before this returns. A
    /// larger one is queued as a kernel job and `queued` is set: the caller
    /// starts a drain of the batch queue so nobody waits for cron.
    pub async fn submit(
        &self,
        submitter: &UserContext,
        name: &str,
        params: serde_json::Value,
    ) -> Result<Submitted, SubmitError> {
        let action = self
            .registry
            .get(name)
            .ok_or_else(|| SubmitError::Unknown(name.chars().take(64).collect()))?;
        if !action.permits(submitter) {
            return Err(SubmitError::Forbidden);
        }
        let selection = action.parse_params(&params).map_err(SubmitError::Invalid)?;
        // Stored as read: each id once, a move's stage trimmed.
        // The site the request was scoped to travels with the batch, so a
        // queued run sees the same rows the same request would have seen
        // inline (a job row alone cannot say "the network host").
        let scope = crate::tenant_scope::current();
        let params = serde_json::json!({
            "item_ids": selection.item_ids,
            "stage": selection.stage,
            "tenant": scope.map(|s| s.tenant),
            "network_host": scope.map(|s| s.network_host),
        });
        let operation = self
            .batch
            .create(
                CreateBatch {
                    operation_type: name.to_string(),
                    params,
                },
                submitter.id,
            )
            .await
            .map_err(SubmitError::Internal)?;

        if selection.item_ids.len() <= INLINE_MAX {
            self.run(operation.id)
                .await
                .map_err(SubmitError::Internal)?;
            let operation = self
                .batch
                .get(operation.id)
                .await
                .map_err(SubmitError::Internal)?
                .unwrap_or(operation);
            return Ok(Submitted {
                operation,
                queued: false,
            });
        }

        crate::host::enqueue_kernel_job(
            &self.pool,
            KERNEL_BATCH_PLUGIN,
            BATCH_QUEUE_NAME,
            &serde_json::json!({ "batch_id": operation.id }),
            0,
            0,
        )
        .await
        .map_err(|e| SubmitError::Internal(e.into()))?;
        Ok(Submitted {
            operation,
            queued: true,
        })
    }

    /// Run a batch to its end, chunk by chunk.
    pub async fn run(&self, id: Uuid) -> Result<()> {
        while self.step(id).await? == Step::More {}
        Ok(())
    }

    /// Run the next chunk of a batch.
    ///
    /// The next chunk is the one after the `processed` items the batch record
    /// says were done, so a batch picked up again after a crash goes on where
    /// it was. A finished, failed or cancelled batch is [`Step::Done`] without
    /// a change. An `Err` is a store or database failure the queue retries.
    pub async fn step(&self, id: Uuid) -> Result<Step> {
        let Some(operation) = self.batch.get(id).await.context("read batch")? else {
            return Ok(Step::Done);
        };
        if !matches!(
            operation.status,
            BatchStatus::Pending | BatchStatus::Running
        ) {
            return Ok(Step::Done);
        }
        // Run in the scope the batch was submitted in.
        match stored_scope(&operation.params) {
            Some(scope) => crate::tenant_scope::scope(scope, self.step_in(id, operation)).await,
            None => self.step_in(id, operation).await,
        }
    }

    /// [`Self::step`] for a batch that is read and runnable.
    async fn step_in(&self, id: Uuid, operation: BatchOperation) -> Result<Step> {
        let Some(action) = self.registry.get(&operation.operation_type) else {
            return self.stop(id, "No bulk action has this name.").await;
        };
        let params = match action.parse_params(&operation.params) {
            Ok(params) => params,
            Err(reason) => return self.stop(id, &reason).await,
        };

        // Who the work is done as: the submitter, as the database has them now.
        let user = User::find_by_id(&self.pool, operation.owner_id)
            .await
            .context("load the submitting user")?
            .filter(User::is_active);
        let Some(user) = user else {
            return self
                .stop(id, "The user who started this is no longer active.")
                .await;
        };
        let submitter = self
            .permissions
            .user_context_fresh(&user)
            .await
            .context("read the submitting user's permissions")?;
        if !action.permits(&submitter) {
            return self
                .stop(
                    id,
                    "The user who started this no longer holds the permission for it.",
                )
                .await;
        }

        let total = params.item_ids.len();
        let done = usize::try_from(operation.progress.processed)
            .unwrap_or(total)
            .min(total);
        let chunk = &params.item_ids[done..(done + CHUNK).min(total)];
        let mut tally = Tally::of(operation.result.as_ref());
        match action.plugin_tap() {
            Some((plugin, name)) => {
                let (ok, bad) = self
                    .run_plugin_chunk(plugin, name, chunk, &submitter)
                    .await?;
                tally.succeeded += ok;
                tally.failed += bad;
            }
            None => {
                for item_id in chunk {
                    if self.apply(action, *item_id, params.stage, &submitter).await {
                        tally.succeeded += 1;
                    } else {
                        tally.failed += 1;
                    }
                }
            }
        }
        tally.chunks += 1;
        let processed = done + chunk.len();

        if processed < total {
            self.batch
                .record_progress(
                    id,
                    processed as u64,
                    total as u64,
                    Some(action.label.clone()),
                    Some(tally.json(None)),
                )
                .await
                .context("record progress")?;
            return Ok(Step::More);
        }
        let message = action.message(tally.succeeded, tally.failed);
        self.batch
            .complete(id, total as u64, Some(tally.json(Some(&message))))
            .await
            .context("complete batch")?;
        Ok(Step::Done)
    }

    /// Fail a batch whose job the queue gave up on. A store that cannot be
    /// reached leaves the batch as it was, for its day long record to expire.
    pub async fn abandon(&self, id: Uuid, reason: &str) {
        if let Err(e) = self.batch.fail(id, reason).await {
            tracing::warn!(batch_id = %id, error = %e, "could not fail an abandoned batch");
        }
    }

    /// Fail the batch with a reason and stop.
    async fn stop(&self, id: Uuid, reason: &str) -> Result<Step> {
        self.batch.fail(id, reason).await.context("fail batch")?;
        Ok(Step::Done)
    }

    /// Run one chunk of a plugin action: the items `user` may edit go to the
    /// plugin's `tap_bulk_action` in one call, the rest are failures. Returns
    /// `(succeeded, failed)`; what the tap does not report as done is failed.
    async fn run_plugin_chunk(
        &self,
        plugin: &str,
        action: &str,
        chunk: &[Uuid],
        user: &UserContext,
    ) -> Result<(u32, u32)> {
        let items = self
            .items
            .load_many(chunk)
            .await
            .context("load the chunk")?;
        let mut editable: Vec<Uuid> = Vec::with_capacity(items.len());
        for item in &items {
            if self
                .items
                .check_access(item, "edit", user)
                .await
                .unwrap_or(false)
            {
                editable.push(item.id);
            }
        }
        let mut succeeded = 0;
        if !editable.is_empty() {
            let input = serde_json::json!({ "action": action, "item_ids": editable });
            // The tap runs as the submitting user, so its item-api calls are
            // judged as them and as no one else.
            let state = RequestState::new(user.clone(), self.services.clone());
            let result = self
                .dispatcher
                .dispatch_to_plugin("tap_bulk_action", &input.to_string(), plugin, state)
                .await;
            match result {
                Some(result) => succeeded = succeeded_in(&result.output).min(editable.len()),
                None => tracing::warn!(plugin, action, "tap_bulk_action did not run"),
            }
        }
        let succeeded = u32::try_from(succeeded).unwrap_or(u32::MAX);
        let failed = u32::try_from(chunk.len()).unwrap_or(u32::MAX) - succeeded;
        Ok((succeeded, failed))
    }

    /// Change one item as `user`. Whether it worked: an item that does not
    /// exist, that the user may not change or whose save errs is a failure.
    async fn apply(
        &self,
        action: &BulkAction,
        item_id: Uuid,
        stage: Option<Uuid>,
        user: &UserContext,
    ) -> bool {
        let outcome = match action.update(stage) {
            Some(update) => self
                .items
                .update(item_id, update, user)
                .await
                .map(|item| item.is_some()),
            None => self.items.delete(item_id, user).await,
        };
        match outcome {
            Ok(done) => done,
            Err(e) => {
                tracing::warn!(item_id = %item_id, action = %action.name, error = %e, "bulk action failed");
                false
            }
        }
    }
}

/// The `succeeded` count in what a `tap_bulk_action` returned, 0 when it did
/// not answer `{ "succeeded": n, "failed": n }`.
fn succeeded_in(output: &str) -> usize {
    let value: serde_json::Value = serde_json::from_str(output).unwrap_or_default();
    // A tap that returns a string of JSON is read as the JSON.
    let value = match value {
        serde_json::Value::String(inner) => serde_json::from_str(&inner).unwrap_or_default(),
        other => other,
    };
    value
        .get("succeeded")
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
}

/// The scope a batch was submitted in, `None` for a submission outside any.
fn stored_scope(params: &serde_json::Value) -> Option<crate::tenant_scope::Scope> {
    Some(crate::tenant_scope::Scope {
        tenant: serde_json::from_value(params.get("tenant")?.clone()).ok()?,
        network_host: params.get("network_host")?.as_bool()?,
    })
}

/// What a batch has done so far, kept in its `result` between chunks.
#[derive(Debug, Default)]
struct Tally {
    succeeded: u32,
    failed: u32,
    chunks: u32,
}

impl Tally {
    fn of(result: Option<&serde_json::Value>) -> Self {
        let count = |key: &str| {
            result
                .and_then(|r| r.get(key))
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0)
        };
        Self {
            succeeded: count("succeeded"),
            failed: count("failed"),
            chunks: count("chunks"),
        }
    }

    /// The `result` JSON: the counts, and once finished the sentence for the
    /// person (`message`, in English, and `message_ui`, the translatable one).
    fn json(&self, message: Option<&crate::i18n::UiMessage>) -> serde_json::Value {
        let mut result = serde_json::json!({
            "succeeded": self.succeeded,
            "failed": self.failed,
            "chunks": self.chunks,
        });
        if let Some(message) = message {
            result["message"] = message.text(None, "en").into();
            result["message_ui"] = serde_json::to_value(message).unwrap_or_default();
        }
        result
    }
}
