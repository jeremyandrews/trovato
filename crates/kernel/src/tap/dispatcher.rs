//! Tap dispatcher - invokes plugin taps in weight order.
//!
//! The dispatcher calls all plugins implementing a tap, collecting their results.
//! Errors are logged and skipped, allowing other plugins to continue.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tracing::{Instrument, debug, error, warn};
use wasmtime::{Instance, Store, TypedFunc, UpdateDeadline};

use super::{RequestState, TapHandler, TapRegistry};
use crate::host::guest_range;
use crate::plugin::{CompiledPlugin, PluginRuntime, PluginState, WasmtimeExt};

/// Background tap names that may make many network or DB calls.
///
/// These receive a 150-second epoch deadline instead of the 10-second default
/// used for request-scoped taps.  **Add new long-running background taps here.**
const BACKGROUND_TAPS: &[&str] = &[
    "tap_install",
    "tap_cron",
    "tap_queue_worker",
    "tap_queue_info",
    // A precise timer firing (B278): background work, like a queue job.
    "tap_timer",
    // The account export runs in a queued job (B382b).
    "tap_user_export",
    // Lifecycle setup and teardown, like `tap_install` (B611a).
    "tap_enable",
    "tap_disable",
    "tap_uninstall",
];

/// The lifecycle taps whose guest error text the caller reads: an `Err` from
/// `tap_enable` is the reason shown when an enable is refused, and from
/// `tap_disable` and `tap_uninstall` the reason logged and shown (B611a).
const LIFECYCLE_TAPS: &[&str] = &["tap_enable", "tap_disable", "tap_uninstall"];

/// One handler's outcome from [`TapDispatcher::dispatch_each`].
#[derive(Debug, Clone)]
pub struct HandlerOutcome {
    /// The plugin that handled the tap.
    pub plugin_name: String,
    /// Its output, or `None` when the call failed (the failure is logged).
    pub output: Option<String>,
}

impl HandlerOutcome {
    /// The successful result, if the call succeeded.
    pub fn ok(self) -> Option<TapResult> {
        self.output.map(|output| TapResult {
            plugin_name: self.plugin_name,
            output,
        })
    }
}

/// Result from a single tap invocation.
#[derive(Debug)]
pub struct TapResult {
    /// Plugin that produced this result.
    pub plugin_name: String,
    /// JSON output from the tap.
    pub output: String,
}

/// Dispatcher for invoking taps across plugins.
pub struct TapDispatcher {
    runtime: Arc<PluginRuntime>,
    registry: Arc<TapRegistry>,
}

impl TapDispatcher {
    /// Create a new tap dispatcher.
    pub fn new(runtime: Arc<PluginRuntime>, registry: Arc<TapRegistry>) -> Self {
        Self { runtime, registry }
    }

    /// Get the tap registry for handler introspection.
    pub fn registry(&self) -> &TapRegistry {
        &self.registry
    }

    /// Get the plugin runtime backing this dispatcher.
    ///
    /// Used by background/cron contexts to obtain the runtime handle needed to
    /// populate [`RequestServices`](super::RequestServices) with plugin-to-plugin
    /// invocation capability (FR-4a).
    pub fn runtime(&self) -> &Arc<PluginRuntime> {
        &self.runtime
    }

    /// Dispatch a tap to all implementing plugins.
    ///
    /// Calls each plugin's tap function in weight order, collecting results.
    /// If a plugin errors, it is logged and skipped.
    ///
    /// # Arguments
    /// * `tap_name` - The tap to invoke (e.g., "tap_item_view")
    /// * `input_json` - JSON input to pass to the tap
    /// * `state` - Per-request state for the WASM Store
    ///
    /// # Returns
    /// Vector of results from each plugin, in weight order.
    pub async fn dispatch(
        &self,
        tap_name: &str,
        input_json: &str,
        state: RequestState,
    ) -> Vec<TapResult> {
        self.dispatch_each(
            tap_name,
            |_| Some(std::borrow::Cow::Borrowed(input_json)),
            state,
        )
        .await
        .into_iter()
        .filter_map(HandlerOutcome::ok)
        .collect()
    }

    /// Dispatch a tap to all implementing plugins, each with its own input:
    /// `input_for` is called with each handler's plugin, in weight order,
    /// and its answer is what that plugin receives; a plugin it answers `None`
    /// for is not called and has no outcome. Every other handler's outcome
    /// is returned, a failed one (already logged) included, so a caller can
    /// decide what a failure means for its tap. For a tap whose input
    /// carries what each plugin declared it reads (`tap_item_access` and its
    /// `[access]` fields, B411), or whose plugins hear of different items
    /// ([`crate::content::item_taps`]).
    pub async fn dispatch_each<'a>(
        &self,
        tap_name: &str,
        mut input_for: impl FnMut(&crate::plugin::PluginInfo) -> Option<std::borrow::Cow<'a, str>>,
        state: RequestState,
    ) -> Vec<HandlerOutcome> {
        let handlers = self.registry.get_handlers(tap_name);
        if handlers.is_empty() {
            debug!(tap = %tap_name, "no handlers registered for tap");
            return Vec::new();
        }

        let mut outcomes = Vec::with_capacity(handlers.len());
        for handler in handlers.iter() {
            let Some(input) = input_for(&handler.plugin.info) else {
                continue;
            };
            let output = match self
                .invoke_handler(tap_name, &input, handler, state.clone())
                .await
            {
                Ok(output) => Some(output),
                Err(e) => {
                    log_tap_failure(&handler.plugin.info.name, tap_name, &e);
                    None
                }
            };
            outcomes.push(HandlerOutcome {
                plugin_name: handler.plugin.info.name.clone(),
                output,
            });
        }

        debug!(
            tap = %tap_name,
            handlers = handlers.len(),
            results = outcomes.iter().filter(|o| o.output.is_some()).count(),
            "dispatch complete"
        );

        outcomes
    }

    /// The names of the plugins that implement a tap, in dispatch order.
    pub fn handler_plugins(&self, tap_name: &str) -> Vec<String> {
        self.registry
            .get_handlers(tap_name)
            .iter()
            .map(|h| h.plugin.info.name.clone())
            .collect()
    }

    /// Dispatch a tap and expect exactly one result.
    ///
    /// Useful for taps where only one plugin should respond.
    pub async fn dispatch_one(
        &self,
        tap_name: &str,
        input_json: &str,
        state: RequestState,
    ) -> Option<TapResult> {
        let mut results = self.dispatch(tap_name, input_json, state).await;
        if results.len() > 1 {
            warn!(
                tap = %tap_name,
                count = results.len(),
                "expected single result, got multiple"
            );
        }
        results.pop()
    }

    /// Dispatch a tap to a specific named plugin.
    ///
    /// Useful for queue worker dispatch where the kernel knows which plugin
    /// owns each queue item.  Returns `None` if the plugin does not implement
    /// the tap or is not loaded.
    pub async fn dispatch_to_plugin(
        &self,
        tap_name: &str,
        input_json: &str,
        plugin_name: &str,
        state: RequestState,
    ) -> Option<TapResult> {
        self.dispatch_to_plugin_outcome(tap_name, input_json, plugin_name, state)
            .await
            .ok()
    }

    /// As [`Self::dispatch_to_plugin`], but says *why* a dispatch failed.
    ///
    /// The queue drain needs the distinction: a worker cut off at the epoch
    /// deadline has burned a whole budget of guest CPU and will burn another on
    /// retry, while an ordinary trap is a failed attempt like any other. The
    /// drain used to tell them apart by how long the call took, which charged a
    /// slow provider as though it were a runaway loop.
    pub async fn dispatch_to_plugin_outcome(
        &self,
        tap_name: &str,
        input_json: &str,
        plugin_name: &str,
        state: RequestState,
    ) -> DispatchOutcome {
        let handlers = self.registry.get_handlers(tap_name);
        let Some(handler) = handlers.iter().find(|h| h.plugin.info.name == plugin_name) else {
            return DispatchOutcome::NoHandler;
        };

        match self
            .invoke_handler(tap_name, input_json, handler, state)
            .await
        {
            Ok(output) => DispatchOutcome::Ok(TapResult {
                plugin_name: plugin_name.to_string(),
                output,
            }),
            Err(ExportCallError::CpuExhausted) => {
                error!(
                    plugin = %plugin_name,
                    tap = %tap_name,
                    "tap invocation cut off: guest used its whole CPU budget"
                );
                DispatchOutcome::CpuExhausted
            }
            // The same loop would burn the same fuel again: to a queue it is the
            // CPU budget, whichever of the two ran out first.
            Err(ExportCallError::Failed(cause)) if cause.is::<FuelExhausted>() => {
                error!(
                    plugin = %plugin_name,
                    tap = %tap_name,
                    error = %cause,
                    "tap invocation cut off: guest used its whole fuel budget; make it do less \
                     in one call, or raise {}",
                    fuel_setting(tap_name)
                );
                DispatchOutcome::CpuExhausted
            }
            Err(ExportCallError::WallClockExceeded) => {
                error!(
                    plugin = %plugin_name,
                    tap = %tap_name,
                    "tap invocation cut off: call ran past its wall clock ceiling"
                );
                DispatchOutcome::WallClockExceeded
            }
            Err(e) => {
                log_tap_failure(plugin_name, tap_name, &e);
                DispatchOutcome::Failed(e.to_string())
            }
        }
    }

    /// Invoke a single handler.
    async fn invoke_handler(
        &self,
        tap_name: &str,
        input_json: &str,
        handler: &TapHandler,
        state: RequestState,
    ) -> std::result::Result<String, ExportCallError> {
        crate::shallow::shallow(self.invoke_handler_boxed(tap_name, input_json, handler, state))
            .await
    }

    /// `invoke_handler`'s body, boxed by it (`crate::shallow`).
    async fn invoke_handler_boxed(
        &self,
        tap_name: &str,
        input_json: &str,
        handler: &TapHandler,
        state: RequestState,
    ) -> std::result::Result<String, ExportCallError> {
        // Background taps may make many network/DB calls and need a longer epoch
        // deadline than request-scoped taps.  Add new long-running background taps
        // to BACKGROUND_TAPS so they receive the extended limit automatically.
        // The background budget is carried on the runtime's `ResourceLimits` so a
        // deployment can lower it; the request-scoped one is still a constant.
        // Both defaults are unchanged.
        let limits = self.runtime.limits();
        let background = BACKGROUND_TAPS.contains(&tap_name);
        let epoch_deadline = if background {
            limits.background_tap_epoch_deadline_secs
        } else {
            crate::plugin::limits::TAP_EPOCH_DEADLINE_SECS
        };
        // The wall clock ceiling follows the same request/background split as
        // the epoch budget, and sits far above it on both sides: it is there to
        // end a call that never ends, not to tighten the CPU bound.
        let wallclock_ceiling = Duration::from_secs(if background {
            limits.background_wallclock_ceiling_secs
        } else {
            limits.request_wallclock_ceiling_secs
        });

        match instantiate_and_call_export(
            &self.runtime,
            handler.plugin.as_ref(),
            tap_name,
            input_json,
            state,
            epoch_deadline,
            wallclock_ceiling,
        )
        .await
        {
            Ok(output) => Ok(output),
            other => other,
        }
    }
}

/// What became of a lifecycle tap (`tap_enable`, `tap_disable`,
/// `tap_uninstall`) called on one plugin ([`TapDispatcher::call_lifecycle`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleCall {
    /// The tap returned `Ok`.
    Done,
    /// The plugin does not implement the tap.
    NotImplemented,
    /// The tap returned `Err(reason)`, or the call failed (a trap, the CPU or
    /// wall clock budget): the reason, as the operator is shown it.
    Failed(String),
}

impl LifecycleCall {
    /// The failure's reason, `None` for a tap that returned `Ok` or is not
    /// implemented.
    pub fn failure(&self) -> Option<&str> {
        match self {
            Self::Failed(reason) => Some(reason),
            _ => None,
        }
    }
}

impl TapDispatcher {
    /// Call the lifecycle tap `tap_name` on `plugin`, a plugin compiled with
    /// this dispatcher's engine, whether or not it is one of the plugins this
    /// dispatcher was built with: enabling a plugin calls `tap_enable` before
    /// any server has loaded it. The tap runs whatever site the current scope
    /// is; the per site plugin filter of [`TapRegistry::get_handlers`] does
    /// not apply, since the caller has already decided where it runs.
    pub async fn call_lifecycle(
        &self,
        plugin: &Arc<CompiledPlugin>,
        tap_name: &str,
        state: RequestState,
    ) -> LifecycleCall {
        if !plugin.info.taps.implements.iter().any(|t| t == tap_name) {
            return LifecycleCall::NotImplemented;
        }
        let handler = TapHandler {
            plugin: Arc::clone(plugin),
            weight: plugin.info.taps.weight,
        };
        match self.invoke_handler(tap_name, "{}", &handler, state).await {
            Ok(_) => LifecycleCall::Done,
            Err(ExportCallError::ExportMissing) => {
                warn!(
                    plugin = %plugin.info.name,
                    tap = %tap_name,
                    "plugin declares a lifecycle tap it does not export"
                );
                LifecycleCall::NotImplemented
            }
            Err(ExportCallError::Failed(cause)) => {
                match cause.downcast_ref::<QueueGuestFailure>() {
                    Some(guest) => {
                        warn!(
                            plugin = %plugin.info.name,
                            tap = %tap_name,
                            reason = ?guest.0,
                            "lifecycle tap returned an error"
                        );
                        LifecycleCall::Failed(guest.0.clone())
                    }
                    None => {
                        error!(plugin = %plugin.info.name, tap = %tap_name, error = ?format!("{cause:#}"), "lifecycle tap failed");
                        LifecycleCall::Failed(format!("{cause:#}"))
                    }
                }
            }
            Err(e) => {
                error!(plugin = %plugin.info.name, tap = %tap_name, error = ?e.to_string(), "lifecycle tap failed");
                LifecycleCall::Failed(e.to_string())
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct QueueGuestFailure(String);

/// The setting that gives a call of `export` more fuel.
fn fuel_setting(export: &str) -> &'static str {
    if BACKGROUND_TAPS.contains(&export) {
        "PLUGIN_BACKGROUND_FUEL_LIMIT"
    } else {
        "PLUGIN_FUEL_LIMIT"
    }
}

/// A call that ran out of fuel, with wasmtime's own words for it.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct FuelExhausted(String);

fn log_tap_failure(plugin: &str, tap: &str, error: &ExportCallError) {
    if matches!(error, ExportCallError::Failed(cause) if cause.is::<QueueGuestFailure>()) {
        debug!(plugin, tap, "queue worker failed");
    } else {
        error!(plugin, tap, error = ?error.to_string(), "tap invocation failed");
    }
}

/// What became of one plugin dispatch, for a caller that must act on the
/// difference rather than only on success.
#[derive(Debug)]
pub enum DispatchOutcome {
    /// The tap returned.
    Ok(TapResult),
    /// No such handler for this plugin and tap.
    NoHandler,
    /// The guest was cut off having used its whole CPU budget.
    CpuExhausted,
    /// The call was cut off at its total wall clock ceiling, having spent most
    /// of that time waiting in host calls rather than computing.
    WallClockExceeded,
    /// Anything else: a trap, a memory-protocol violation, a missing export.
    Failed(String),
}

impl DispatchOutcome {
    /// The successful result, discarding why a failure happened.
    pub fn ok(self) -> Option<TapResult> {
        match self {
            Self::Ok(result) => Some(result),
            _ => None,
        }
    }
}

/// Outcome of resolving and calling a named WASM export through the memory
/// protocol, distinguishing a missing export from an execution failure.
///
/// Tap dispatch collapses both into a logged-and-skipped error, but FR-4a
/// `invoke` maps them to different frozen error prefixes (`function-not-exported`
/// vs `target-errored`), so the shared primitive must keep them apart.
#[derive(Debug)]
pub(crate) enum ExportCallError {
    /// The requested export is absent (or has the wrong signature) on the
    /// instantiated module.
    ExportMissing,
    /// The guest used its whole CPU budget and was cut off at the epoch
    /// deadline.
    ///
    /// Distinct from [`Self::Failed`] because the two call for opposite
    /// bookkeeping: a trap is an ordinary failed attempt that should be retried,
    /// while a worker that burns its budget will burn it again next time. The
    /// caller used to tell them apart by how long the call ran, which charged a
    /// slow provider as though it were a runaway loop.
    CpuExhausted,
    /// The call ran past its total wall clock ceiling and was cut off.
    ///
    /// Distinct from [`Self::CpuExhausted`] because the two describe opposite
    /// shapes of runaway. A CPU-exhausted guest was computing; this one was
    /// mostly waiting, in host calls that each extended the epoch budget by
    /// however long they took. The extension exists so a slow provider is not
    /// charged as a runaway loop, and it had no ceiling, so a guest looping
    /// over slow host calls was never interrupted at all.
    WallClockExceeded,
    /// Instantiation or execution failed (trap, memory-protocol violation, etc.).
    Failed(anyhow::Error),
}

impl std::fmt::Display for ExportCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExportMissing => write!(f, "tap not exported"),
            Self::CpuExhausted => write!(f, "guest used its whole CPU budget"),
            Self::WallClockExceeded => write!(f, "call ran past its wall clock ceiling"),
            Self::Failed(e) => write!(f, "{e:#}"),
        }
    }
}

/// Instantiate `plugin` in a fresh `Store`, resolve the named `export`, and call
/// it through the JSON memory protocol.
///
/// This is the single-`Store`-per-call primitive shared by tap dispatch
/// ([`TapDispatcher::invoke_handler`], which resolves a tap name) and
/// plugin-to-plugin invocation (`host::plugin_api::invoke`, which resolves an
/// arbitrary published function name — see FR-4a / Story 2.2). It performs no
/// permission or payload-size checks; callers enforce their own policy before and
/// after calling. `epoch_deadline` is the per-call epoch budget (seconds of CPU);
/// `wallclock_ceiling` bounds the call's total elapsed time, which the epoch
/// budget does not, because every second spent inside a host call extends it.
pub(crate) async fn instantiate_and_call_export(
    runtime: &PluginRuntime,
    plugin: &CompiledPlugin,
    export: &str,
    input_json: &str,
    state: RequestState,
    epoch_deadline: u64,
    wallclock_ceiling: Duration,
) -> std::result::Result<String, ExportCallError> {
    // The telemetry plugin choke point: every tap and every plugin-to-plugin call
    // is one span and one count here, and feeds `tap_duration_seconds`.
    // A page built by calling into the plugin carries its tag (B644), which a
    // write to the plugin's tables or variables purges.
    crate::edge_cache::tags::record_plugin(&plugin.info.name);
    let span = tracing::trace_span!(
        target: crate::telemetry::TARGET,
        "plugin.tap",
        trovato.plugin = %plugin.info.name,
        trovato.tap = export,
    );
    let started = Instant::now();
    let result = call_export_in_store(
        runtime,
        plugin,
        export,
        input_json,
        state,
        epoch_deadline,
        wallclock_ceiling,
    )
    .instrument(span)
    .await;
    let elapsed = started.elapsed();
    crate::telemetry::profile::count_plugin_call(&plugin.info.name, export, elapsed);
    result
}

/// The body of [`instantiate_and_call_export`], inside its span.
async fn call_export_in_store(
    runtime: &PluginRuntime,
    plugin: &CompiledPlugin,
    export: &str,
    input_json: &str,
    state: RequestState,
    epoch_deadline: u64,
    wallclock_ceiling: Duration,
) -> std::result::Result<String, ExportCallError> {
    let engine = runtime.engine();

    // Create combined plugin state with WASI and request state, then a fresh
    // Store (Law 3: one Store per plugin per call).
    let limits = runtime.limits();
    let plugin_state = PluginState::with_db_policy(
        state,
        plugin.info.name.clone(),
        plugin.db_policy().clone(),
        limits,
    )
    .with_ai_background(plugin.ai_background())
    .with_item_background(plugin.item_background())
    .with_user_directory(plugin.user_directory())
    .with_mail_users(plugin.mail_users())
    .with_mail_addresses(plugin.mail_addresses())
    .with_http_max_transfer(plugin.http_max_transfer());
    let mut store = Store::new(engine, plugin_state);

    // Attach the per-`Store` resource limiter (WASM-4): it bounds this single
    // call's linear-memory and table growth and fails the call cleanly on breach
    // (a logged, attributed trap — never the kernel). Because the limiter lives
    // in this call's fresh `PluginState`, the bound is per-`Store`: one plugin
    // exhausting its cap cannot touch a concurrent call's budget.
    store.limiter(|state| &mut state.limiter);

    // Fuel metering (WASM-4). Every call has a fresh `Store`, so every call has
    // the whole budget. Only pour fuel when the engine was built with
    // `consume_fuel` enabled; `set_fuel` errors otherwise.
    let fuel_limit = if BACKGROUND_TAPS.contains(&export) {
        limits.background_fuel_limit
    } else {
        limits.fuel_limit
    };
    if limits.enable_fuel {
        store
            .set_fuel(fuel_limit)
            .into_anyhow()
            .with_context(|| format!("failed to set fuel for plugin '{}'", plugin.info.name))
            .map_err(ExportCallError::Failed)?;
    }

    // Set epoch deadline to prevent infinite loops. The engine's epoch is
    // incremented by a background thread every second.
    store.set_epoch_deadline(epoch_deadline);

    // F-WALLCLOCK: charge the budget for guest execution, not for waiting.
    //
    // The epoch is wall clock, so without this a guest that spent its time
    // parked in a host call — an AI request, a feed fetch — was billed for the
    // wait exactly as though it had been computing, and a slow provider looked
    // identical to a runaway loop. The callback extends the deadline by however
    // long this call has spent inside host functions since it was last asked,
    // so only guest execution counts down. When nothing new has been spent
    // waiting, the guest really is burning CPU, and the deadline stands.
    //
    // The extension is bounded in turn. Crediting host-call time without a
    // ceiling means a guest that loops over slow host calls — `query-raw` with
    // a slow statement, say, each one bounded only by the statement timeout — buys
    // itself another second of deadline for every second it waits, and is
    // never interrupted. Request-scoped dispatch has no other clock, so one
    // plugin could hold a request open for as long as it liked. Past the
    // ceiling the call is cut off whatever it was doing, and the reason is
    // recorded separately from CPU exhaustion so the log says which bound
    // fired.
    let host_call_nanos = store.data().host_call_nanos.clone();
    let cpu_exhausted = Arc::new(AtomicBool::new(false));
    let exhausted_flag = cpu_exhausted.clone();
    let wallclock_exceeded = Arc::new(AtomicBool::new(false));
    let wallclock_flag = wallclock_exceeded.clone();
    let call_started = Instant::now();
    let mut credited_secs: u64 = 0;
    store.epoch_deadline_callback(move |_ctx| {
        if call_started.elapsed() >= wallclock_ceiling {
            wallclock_flag.store(true, Ordering::Relaxed);
            return Ok(UpdateDeadline::Interrupt);
        }
        let waited_secs = host_call_nanos.load(Ordering::Relaxed) / 1_000_000_000;
        if waited_secs > credited_secs {
            let extra = waited_secs - credited_secs;
            credited_secs = waited_secs;
            Ok(UpdateDeadline::Continue(extra))
        } else {
            // Nothing new spent waiting: this is guest compute, and it has had
            // its whole budget. Recorded so the caller is told *why* the call
            // failed rather than having to infer it from how long it ran.
            exhausted_flag.store(true, Ordering::Relaxed);
            Ok(UpdateDeadline::Interrupt)
        }
    });

    // Instantiate the module against the plugin's own linker (WASM-1): it exposes
    // only the host interfaces the plugin declares (deny-unless-declared).
    let instance = plugin
        .linker()
        .instantiate_async(&mut store, &plugin.module)
        .await
        .into_anyhow()
        .with_context(|| format!("failed to instantiate plugin '{}'", plugin.info.name))
        .map_err(ExportCallError::Failed)?;

    // Resolve the named export. A missing/mis-typed export is reported distinctly
    // so callers can map it to their own vocabulary.
    let Ok(func) = instance.get_typed_func::<(i32, i32), i64>(&mut store, export) else {
        return Err(ExportCallError::ExportMissing);
    };

    // Allocate input in WASM memory and call the function.
    let called = call_export_function(
        &instance,
        &mut store,
        func,
        input_json,
        export == "tap_queue_worker",
        LIFECYCLE_TAPS.contains(&export),
    )
    .await;
    let fuel_left = store.get_fuel().ok().filter(|_| limits.enable_fuel);
    if let Some(left) = fuel_left {
        debug!(
            plugin = %plugin.info.name,
            export,
            fuel_used = fuel_limit.saturating_sub(left),
            fuel_limit,
            "plugin call fuel"
        );
    }
    called.map_err(|e| {
        // The epoch callback records CPU exhaustion as it interrupts, so
        // the reason is known here rather than guessed from the clock.
        if wallclock_exceeded.load(Ordering::Relaxed) {
            ExportCallError::WallClockExceeded
        } else if cpu_exhausted.load(Ordering::Relaxed) {
            ExportCallError::CpuExhausted
        } else if fuel_left == Some(0) {
            let setting = fuel_setting(export);
            ExportCallError::Failed(
                FuelExhausted(format!("{e:#} ({setting} is what one call may use)")).into(),
            )
        } else {
            ExportCallError::Failed(e)
        }
    })
}

/// Largest input a plugin built before B181 can receive.
///
/// The frozen pre-B181 protocol wrote input at a hardcoded offset 0, which was
/// only safe because a fresh module's first page happened to be free scratch
/// space — true at 64 KiB, not provably true at any larger size. A plugin
/// that exports [`trovato_sdk::abi::ALLOC_EXPORT_NAME`] (every plugin rebuilt
/// against the current SDK) is not subject to this ceiling: the host asks it
/// for scratch space instead of guessing an offset. See `crates/plugin-sdk/
/// src/abi.rs` for the full before/after.
const LEGACY_TAP_INPUT_MAX_BYTES: usize = 65536;

/// Call a resolved export with JSON input, handling the memory protocol.
///
/// A plugin that exports `__trovato_alloc` (every plugin built against the
/// current SDK) gets the new protocol: the host asks the plugin to allocate
/// its own input scratch space, writes into that, calls the tap export, and
/// reads the output from wherever the plugin says it leaked it, bounded by
/// [`trovato_sdk::abi::PLUGIN_IO_MAX_BYTES`] in both directions. A plugin
/// built before B181 has no such export; it is run through the frozen
/// pre-B181 protocol unchanged — input written at offset 0, capped at
/// [`LEGACY_TAP_INPUT_MAX_BYTES`] — so an already-compiled `.wasm` keeps
/// working exactly as it did before this change.
async fn call_export_function(
    instance: &Instance,
    store: &mut Store<PluginState>,
    func: TypedFunc<(i32, i32), i64>,
    input_json: &str,
    queue_worker: bool,
    lifecycle: bool,
) -> Result<String> {
    let memory = instance
        .get_memory(&mut *store, "memory")
        .context("plugin missing memory export")?;

    let input_bytes = input_json.as_bytes();

    let alloc = instance
        .get_typed_func::<i32, i32>(&mut *store, trovato_sdk::abi::ALLOC_EXPORT_NAME)
        .ok();

    let input_offset = match &alloc {
        Some(alloc) => {
            if input_bytes.len() > trovato_sdk::abi::PLUGIN_IO_MAX_BYTES {
                anyhow::bail!(
                    "input too large: {} bytes (limit {})",
                    input_bytes.len(),
                    trovato_sdk::abi::PLUGIN_IO_MAX_BYTES
                );
            }
            let ptr = alloc
                .call_async(&mut *store, input_bytes.len() as i32)
                .await
                .into_anyhow()
                .context("plugin allocator call failed")?;
            if ptr == 0 && !input_bytes.is_empty() {
                anyhow::bail!(
                    "plugin allocator returned null for {} bytes",
                    input_bytes.len()
                );
            }
            ptr
        }
        None => {
            if input_bytes.len() > LEGACY_TAP_INPUT_MAX_BYTES {
                anyhow::bail!(
                    "input too large for a plugin built before B181: {} bytes (limit {}; \
                     rebuild the plugin against the current SDK for the larger ceiling)",
                    input_bytes.len(),
                    LEGACY_TAP_INPUT_MAX_BYTES
                );
            }
            0i32
        }
    };

    // Write input to memory, into whichever region was reserved for it above.
    {
        let data = memory.data_mut(&mut *store);
        let range = guest_range(input_offset, input_bytes.len() as i32, data.len())
            .context("plugin memory too small for input")?;
        data[range].copy_from_slice(input_bytes);
    }

    // Call the function
    let result = func
        .call_async(&mut *store, (input_offset, input_bytes.len() as i32))
        .await
        .map_err(|e| {
            if queue_worker {
                let text = match e.downcast_ref::<wasmtime::Trap>() {
                    Some(trap) => format!("wasm trap: {trap}"),
                    None => format!("{e:#}"),
                };
                return anyhow::Error::new(QueueGuestFailure(text));
            }
            anyhow::anyhow!("{e:#}")
        })
        .context("tap function call failed")?;

    // Decode result: high 32 bits = ptr, low 32 bits = len
    let output_ptr = (result >> 32) as i32;
    let output_len = (result & 0xFFFFFFFF) as i32;

    let failed = output_len < 0;
    // Two callers consume guest error text: the queue worker and the
    // lifecycle taps (`tap_enable`, `tap_disable`, `tap_uninstall`), whose
    // reason the operator is shown. Both carry it as a `QueueGuestFailure`.
    // Other exports keep their existing numeric diagnostic, including plugin
    // to plugin calls.
    if failed && !queue_worker && !lifecycle {
        anyhow::bail!("tap returned error code: {output_len}");
    }
    let output_len = output_len.unsigned_abs() as usize;
    if output_len > trovato_sdk::abi::PLUGIN_IO_MAX_BYTES {
        anyhow::bail!(
            "tap output too large: {output_len} bytes (limit {})",
            trovato_sdk::abi::PLUGIN_IO_MAX_BYTES
        );
    }

    // Read output from memory
    let output = {
        let data = memory.data(&*store);
        let range = guest_range(output_ptr, output_len as i32, data.len()).context("tap output")?;
        String::from_utf8(data[range].to_vec()).context("invalid UTF-8 in tap output")?
    };

    if failed {
        // The result macro frames the Display string verbatim, including quotes
        // and newlines. Remove only its fixed framing to support compiled guests.
        let reason = output
            .strip_prefix(r#"{"error": ""#)
            .and_then(|text| text.strip_suffix(r#""}"#))
            .unwrap_or(&output);
        return Err(QueueGuestFailure(reason.to_owned()).into());
    }
    Ok(output)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::plugin::PluginConfig;
    use crate::plugin::limits::ResourceLimits;
    use std::path::Path;

    #[test]
    fn queue_worker_logs_kernel_diagnostics_at_error_level() {
        let ((), logs) = crate::test_log::capture_logs(tracing::Level::ERROR, || {
            let guest =
                anyhow::Error::new(QueueGuestFailure("private".into())).context("call failed");
            for error in [
                ExportCallError::Failed(guest),
                ExportCallError::ExportMissing,
                ExportCallError::Failed(anyhow::anyhow!("output out of bounds")),
            ] {
                log_tap_failure("fixture", "tap_queue_worker", &error);
            }
        });
        assert!(logs.contains("tap not exported"));
        assert!(logs.contains("output out of bounds"));
        assert!(!logs.contains("private"));
    }

    #[allow(dead_code)]
    fn test_plugins_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("plugins")
    }

    // --- WASM-4 per-Store resource-limit fixtures -----------------------------

    /// A capability-free plugin that grows its linear memory in an unbounded loop.
    /// With a limiter cap below the pool slab it is stopped at the cap with a
    /// clean trap; without a cap it would run until the allocator failed opaquely.
    const GREEDY_MEMORY_WAT: &str = r#"
        (module
          (memory (export "memory") 1)
          (func (export "run") (param i32 i32) (result i64)
            (loop $l
              (drop (memory.grow (i32.const 1)))
              (br $l))
            (i64.const 0)))
    "#;

    /// A capability-free plugin that grows a funcref table in an unbounded loop.
    const GREEDY_TABLE_WAT: &str = r#"
        (module
          (memory (export "memory") 1)
          (table $t (export "t") 0 funcref)
          (func (export "run") (param i32 i32) (result i64)
            (loop $l
              (drop (table.grow $t (ref.null func) (i32.const 1)))
              (br $l))
            (i64.const 0)))
    "#;

    /// A capability-free plugin that spins forever (epoch-deadline regression pin).
    const SPIN_LOOP_WAT: &str = r#"
        (module
          (memory (export "memory") 1)
          (func (export "run") (param i32 i32) (result i64)
            (loop $l (br $l))
            (i64.const 0)))
    "#;

    /// A well-behaved plugin that returns the constant JSON `{"ok":true}` (11
    /// bytes at offset 1024) via the memory protocol, allocating nothing extra.
    const BENIGN_WAT: &str = r#"
        (module
          (memory (export "memory") 1)
          (data (i32.const 1024) "{\"ok\":true}")
          (func (export "run") (param i32 i32) (result i64)
            (i64.or
              (i64.shl (i64.const 1024) (i64.const 32))
              (i64.const 11))))
    "#;

    /// A plugin that increments a mutable WASM global by one on every call and
    /// writes the new value out as a single ASCII digit. If the Kernel reused
    /// one `Store`/`Instance` across calls to the same plugin, the second call
    /// would observe the first call's increment and return "2"; a fresh
    /// instance per call always starts the global back at 0 and returns "1".
    const GLOBAL_COUNTER_WAT: &str = r#"
        (module
          (global $counter (mut i32) (i32.const 0))
          (memory (export "memory") 1)
          (func (export "run") (param i32 i32) (result i64)
            (global.set $counter (i32.add (global.get $counter) (i32.const 1)))
            (i32.store8 (i32.const 1024) (i32.add (i32.const 48) (global.get $counter)))
            (i64.or
              (i64.shl (i64.const 1024) (i64.const 32))
              (i64.const 1))))
    "#;

    /// Build a `PluginConfig` with `default` pool sizing (64 MiB slab) but the
    /// given per-`Store` limiter overrides, so a low cap provably exercises the
    /// limiter's error path rather than the allocator's opaque failure.
    fn config_with_limits(limits: ResourceLimits) -> PluginConfig {
        PluginConfig {
            limits,
            ..PluginConfig::default()
        }
    }

    /// Write a capability-free WAT fixture into a temp plugin dir and load it into
    /// `runtime`, returning the compiled handle. The fixture imports no host
    /// interfaces, so it loads under deny-all (`capabilities: None`).
    fn load_wat_plugin(runtime: &mut PluginRuntime, name: &str, wat: &str) -> Arc<CompiledPlugin> {
        load_wat_plugin_with(runtime, name, wat, "")
    }

    /// [`load_wat_plugin`] with `capabilities` appended to the manifest.
    fn load_wat_plugin_with(
        runtime: &mut PluginRuntime,
        name: &str,
        wat: &str,
        capabilities: &str,
    ) -> Arc<CompiledPlugin> {
        let scratch = tempfile::Builder::new()
            .prefix(&format!("trovato_wasm4_{name}_"))
            .tempdir()
            .expect("a scratch directory");
        let dir = scratch.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{name}.info.toml")),
            format!(
                "name = \"{name}\"\ndescription = \"wasm4 fixture\"\nversion = \"1.0.0\"\n\
                 {capabilities}"
            ),
        )
        .unwrap();
        std::fs::write(dir.join(format!("{name}.wasm")), wat).unwrap();
        runtime.load_plugin(&dir).expect("load wasm4 fixture");
        std::fs::remove_dir_all(&dir).ok();
        runtime.get_plugin(name).expect("fixture loaded")
    }

    #[tokio::test]
    async fn greedy_memory_plugin_stopped_at_limiter_cap_kernel_stays_healthy() {
        // Limiter cap 2 MiB, well below the 64 MiB pool slab, so the limiter (not
        // the allocator) must be what stops the growth.
        let limits = ResourceLimits {
            max_memory_bytes: 2 * 1024 * 1024,
            ..ResourceLimits::default()
        };
        let mut runtime = PluginRuntime::new(&config_with_limits(limits)).unwrap();
        let greedy = load_wat_plugin(&mut runtime, "greedy_mem", GREEDY_MEMORY_WAT);
        let benign = load_wat_plugin(&mut runtime, "benign_after_mem", BENIGN_WAT);

        let err = match instantiate_and_call_export(
            &runtime,
            &greedy,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
        {
            Err(ExportCallError::Failed(e)) => format!("{e:#}"),
            other => panic!("expected a clean limiter failure, got {other:?}"),
        };
        assert!(
            err.contains("memory-limit-exceeded"),
            "limiter error must be attributed and specific, got: {err}"
        );

        // Kernel is healthy: the very next call on the same runtime succeeds.
        let ok = instantiate_and_call_export(
            &runtime,
            &benign,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
        .expect("kernel must serve the next call after a limiter trap");
        assert_eq!(ok, "{\"ok\":true}");
    }

    #[tokio::test]
    async fn greedy_table_plugin_bounded_at_element_cap() {
        let limits = ResourceLimits {
            max_table_elements: 5,
            ..ResourceLimits::default()
        };
        let mut runtime = PluginRuntime::new(&config_with_limits(limits)).unwrap();
        let plugin = load_wat_plugin(&mut runtime, "greedy_table", GREEDY_TABLE_WAT);

        let err = match instantiate_and_call_export(
            &runtime,
            &plugin,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
        {
            Err(ExportCallError::Failed(e)) => format!("{e:#}"),
            other => panic!("expected a clean table-limit failure, got {other:?}"),
        };
        assert!(
            err.contains("table-limit-exceeded"),
            "table limiter error must be attributed, got: {err}"
        );
    }

    #[tokio::test]
    async fn spin_loop_plugin_dies_at_epoch_deadline() {
        // Regression pin: the epoch mechanism still kills a pure spin loop. Bump
        // the engine epoch quickly so the 1-tick deadline trips in milliseconds
        // rather than waiting on the 1-Hz background ticker.
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        let plugin = load_wat_plugin(&mut runtime, "spinner", SPIN_LOOP_WAT);
        let engine = runtime.engine().clone();

        let call = instantiate_and_call_export(
            &runtime,
            &plugin,
            "run",
            "{}",
            RequestState::default(),
            1,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        );
        let bump = async {
            for _ in 0..20 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                engine.increment_epoch();
            }
        };
        let (res, ()) = tokio::join!(call, bump);
        assert!(
            matches!(res, Err(ExportCallError::CpuExhausted)),
            "spin loop must be interrupted by the epoch deadline, and reported as \
             CPU exhaustion rather than as an ordinary failure: the caller has to be \
             able to tell a guest that burned its budget from one that merely waited"
        );
    }

    #[tokio::test]
    async fn limits_are_per_store_concurrent_calls_independent() {
        // A greedy call hitting its cap must not affect a concurrent benign call's
        // budget: each call gets its own Store + limiter.
        let limits = ResourceLimits {
            max_memory_bytes: 2 * 1024 * 1024,
            ..ResourceLimits::default()
        };
        let mut runtime = PluginRuntime::new(&config_with_limits(limits)).unwrap();
        let greedy = load_wat_plugin(&mut runtime, "greedy_iso", GREEDY_MEMORY_WAT);
        let benign = load_wat_plugin(&mut runtime, "benign_iso", BENIGN_WAT);

        let g = instantiate_and_call_export(
            &runtime,
            &greedy,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        );
        let b = instantiate_and_call_export(
            &runtime,
            &benign,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        );
        let (gr, br) = tokio::join!(g, b);
        assert!(
            matches!(gr, Err(ExportCallError::Failed(_))),
            "greedy call must trap at its cap"
        );
        assert_eq!(
            br.expect("benign concurrent call must succeed unaffected"),
            "{\"ok\":true}"
        );
    }

    #[tokio::test]
    async fn wasm_globals_do_not_persist_across_calls_to_the_same_plugin() {
        // Regression pin for the design docs' "fresh Store per call" claim:
        // two calls to the same plugin, even back to back with no other call
        // in between, must each see the plugin's globals at their initial
        // value rather than carrying state from the previous call.
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        let plugin = load_wat_plugin(&mut runtime, "global_counter", GLOBAL_COUNTER_WAT);

        let first = instantiate_and_call_export(
            &runtime,
            &plugin,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
        .expect("first call must succeed");
        let second = instantiate_and_call_export(
            &runtime,
            &plugin,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
        .expect("second call must succeed");

        assert_eq!(
            first, "1",
            "first call must see the global at its initial value"
        );
        assert_eq!(
            second, "1",
            "second call must not observe the first call's increment to the global"
        );
    }

    #[test]
    fn default_config_has_fuel_on() {
        assert!(
            PluginConfig::default().limits.enable_fuel,
            "fuel is on by default"
        );
    }

    /// Out of fuel is out of CPU to whoever asked for an outcome: a queue job
    /// that burned it all is not tried again.
    #[tokio::test]
    async fn a_tap_out_of_fuel_is_out_of_cpu() {
        let limits = ResourceLimits {
            enable_fuel: true,
            background_fuel_limit: 10_000,
            ..ResourceLimits::default()
        };
        let mut runtime = PluginRuntime::new(&config_with_limits(limits)).unwrap();
        let wat = r#"(module (memory (export "memory") 1)
            (func (export "tap_queue_worker") (param i32 i32) (result i64)
                (loop $l (br $l)) (i64.const 0)))"#;
        load_wat_plugin_with(
            &mut runtime,
            "fuel_outcome",
            wat,
            "[taps]\nimplements = [\"tap_queue_worker\"]\n",
        );
        let runtime = Arc::new(runtime);
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let outcome = TapDispatcher::new(runtime, registry)
            .dispatch_to_plugin_outcome(
                "tap_queue_worker",
                "{}",
                "fuel_outcome",
                RequestState::default(),
            )
            .await;
        assert!(
            matches!(outcome, DispatchOutcome::CpuExhausted),
            "{outcome:?}"
        );
    }

    /// A background tap has a budget of its own, a request's stays the smaller,
    /// and each call has the whole of it again.
    #[tokio::test]
    async fn a_background_tap_has_its_own_fuel() {
        let limits = ResourceLimits {
            enable_fuel: true,
            fuel_limit: 10_000,
            background_fuel_limit: 1_000_000,
            ..ResourceLimits::default()
        };
        let mut runtime = PluginRuntime::new(&config_with_limits(limits)).unwrap();
        // About 100,000 instructions, then "1".
        let body = r#"(param i32 i32) (result i64) (local i32)
            (loop $l
                (local.set 2 (i32.add (local.get 2) (i32.const 1)))
                (br_if $l (i32.lt_u (local.get 2) (i32.const 20000))))
            (i32.store8 (i32.const 100) (i32.const 49))
            (i64.or (i64.shl (i64.const 100) (i64.const 32)) (i64.const 1))"#;
        let wat = format!(
            r#"(module (memory (export "memory") 1)
                (func (export "tap_cron") {body}) (func (export "run") {body}))"#
        );
        let plugin = load_wat_plugin(&mut runtime, "fuel_background", &wat);
        for (export, enough) in [("tap_cron", true), ("run", false), ("tap_cron", true)] {
            let done = instantiate_and_call_export(
                &runtime,
                &plugin,
                export,
                "{}",
                RequestState::default(),
                10,
                std::time::Duration::from_secs(60),
            )
            .await;
            match done {
                Ok(out) if enough => assert_eq!(out, "1"),
                Err(ExportCallError::Failed(e)) if !enough => {
                    assert!(e.is::<FuelExhausted>(), "{export}: {e:#}");
                }
                other => panic!("{export}: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn fuel_exhaustion_traps_when_enabled() {
        // Tiny fuel budget: a spin loop exhausts it and traps well before the
        // generous epoch deadline, proving fuel works when opted in.
        //
        // The assertion names wasmtime's out-of-fuel trap rather than accepting
        // any `Failed`, because `Failed` is also what a memory-limit breach, a
        // failed instantiation and every ordinary guest trap produce. Accepting
        // all of them cannot distinguish "the fuel bound fired" from "the call
        // broke for some other reason", which is the single thing this test
        // exists to establish. Two of the advisories that moved the runtime to
        // wasmtime 49 were fuel accounting being dropped on some paths
        // (RUSTSEC-2026-0315, RUSTSEC-2026-0316), and this is the test that has
        // to notice if that ever regresses: a spin loop whose fuel stopped
        // being charged would run on to the wall clock ceiling instead, which
        // is a different error entirely.
        let limits = ResourceLimits {
            enable_fuel: true,
            fuel_limit: 10_000,
            ..ResourceLimits::default()
        };
        let mut runtime = PluginRuntime::new(&config_with_limits(limits)).unwrap();
        let plugin = load_wat_plugin(&mut runtime, "fuel_spin", SPIN_LOOP_WAT);

        let err = match instantiate_and_call_export(
            &runtime,
            &plugin,
            "run",
            "{}",
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
        {
            Err(ExportCallError::Failed(e)) => format!("{e:#}"),
            other => panic!("fuel exhaustion must trap the call, got {other:?}"),
        };
        assert!(
            err.contains("all fuel consumed by WebAssembly"),
            "the trap must be wasmtime's out-of-fuel trap and not some other \
             failure dressed as one, got: {err}"
        );
    }

    #[test]
    fn dispatcher_creation() {
        let runtime = Arc::new(
            PluginRuntime::new(&PluginConfig::default()).expect("failed to create runtime"),
        );
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = TapDispatcher::new(runtime, registry);

        // Dispatcher created successfully
        assert!(dispatcher.registry.tap_count() == 0);
    }

    #[tokio::test]
    async fn dispatch_empty_tap() {
        let runtime = Arc::new(
            PluginRuntime::new(&PluginConfig::default()).expect("failed to create runtime"),
        );
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = TapDispatcher::new(runtime, registry);

        let results = dispatcher
            .dispatch("tap_nonexistent", "{}", RequestState::default())
            .await;

        assert!(results.is_empty());
    }

    #[test]
    fn registry_accessor_returns_same_registry() {
        let runtime = Arc::new(PluginRuntime::new(&PluginConfig::default()).unwrap());
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = TapDispatcher::new(runtime, registry.clone());

        assert_eq!(dispatcher.registry().tap_count(), registry.tap_count());
        assert_eq!(
            dispatcher.registry().handler_count("tap_cron"),
            registry.handler_count("tap_cron")
        );
    }

    // --- B181: plugin tap/route output past the frozen 64 KiB ceiling --------

    /// A "new ABI" (B181) plugin: it exports `__trovato_alloc`, always handing
    /// back the same fixed scratch offset — sound here because every test
    /// below makes exactly one call per fresh `Store`/instance (`instantiate_
    /// and_call_export` instantiates once per call) — and a tap that echoes
    /// its input back out unchanged via the returned ptr/len. Round-tripping
    /// input through to output in one step proves both halves of the channel
    /// at once: the host placed N bytes wherever the plugin's own allocator
    /// said to, and read back exactly those N bytes from wherever the plugin
    /// said they ended up.
    const ECHO_WAT: &str = r#"
        (module
          (memory (export "memory") 200)
          (func (export "__trovato_alloc") (param $len i32) (result i32)
            (i32.const 65536))
          (func (export "run") (param $ptr i32) (param $len i32) (result i64)
            (i64.or
              (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
              (i64.extend_i32_u (local.get $len)))))
    "#;

    /// A new-ABI plugin that claims an output one byte over the documented
    /// 8 MiB ceiling regardless of what it actually wrote — the case the
    /// host-side length check exists to catch, since nothing stops a buggy or
    /// hostile guest from returning whatever `(ptr, len)` it likes.
    const LIAR_WAT: &str = r#"
        (module
          (memory (export "memory") 2)
          (func (export "__trovato_alloc") (param $len i32) (result i32)
            (i32.const 1024))
          (func (export "run") (param i32 i32) (result i64)
            (i64.or
              (i64.shl (i64.const 1024) (i64.const 32))
              (i64.const 8388609))))
    "#;

    /// A runtime for one echo plugin. Each instance slot in the pooling
    /// allocator reserves address space up front, and the default's 1000 slots
    /// reserve terabytes: several of those alive at once in one test process
    /// ran the address space out (`failed to create memory pool mapping`) for
    /// unrelated tests. One plugin instance at a time needs two slots at most.
    fn echo_runtime() -> PluginRuntime {
        PluginRuntime::new(&PluginConfig {
            max_instances: 2,
            ..PluginConfig::default()
        })
        .unwrap()
    }

    /// One call's full wallclock/epoch budget, factored out so every B181 test
    /// below asks for the same (generous, request-scoped) allowance instead of
    /// repeating the pair of numbers four times.
    async fn call_echo(
        runtime: &PluginRuntime,
        plugin: &Arc<CompiledPlugin>,
        input: &str,
    ) -> std::result::Result<String, ExportCallError> {
        instantiate_and_call_export(
            runtime,
            plugin,
            "run",
            input,
            RequestState::default(),
            10,
            std::time::Duration::from_secs(crate::plugin::limits::REQUEST_WALLCLOCK_CEILING_SECS),
        )
        .await
    }

    #[tokio::test]
    async fn new_abi_plugin_tap_output_200kb_arrives_intact() {
        let mut runtime = echo_runtime();
        let plugin = load_wat_plugin(&mut runtime, "echo_200kb", ECHO_WAT);
        let payload = "a".repeat(200 * 1024);

        let result = call_echo(&runtime, &plugin, &payload)
            .await
            .expect("a 200 KB tap output must arrive intact");
        assert_eq!(result, payload, "output bytes must round-trip exactly");
    }

    #[tokio::test]
    async fn new_abi_plugin_tap_output_2mb_arrives_intact() {
        let mut runtime = echo_runtime();
        let plugin = load_wat_plugin(&mut runtime, "echo_2mb", ECHO_WAT);
        let payload = "b".repeat(2 * 1024 * 1024);

        let result = call_echo(&runtime, &plugin, &payload)
            .await
            .expect("a 2 MB tap output must arrive intact");
        assert_eq!(result, payload, "output bytes must round-trip exactly");
    }

    #[tokio::test]
    async fn new_abi_plugin_tap_input_over_the_old_64kb_cap_arrives_intact() {
        // The pre-B181 protocol wrote input at a hardcoded offset capped at
        // 65536 bytes; a large form body (the ApiRequest JSON a plugin route
        // receives) routinely exceeds that. 100 KB is comfortably past it.
        let mut runtime = echo_runtime();
        let plugin = load_wat_plugin(&mut runtime, "echo_100kb_input", ECHO_WAT);
        let payload = "c".repeat(100 * 1024);

        let result = call_echo(&runtime, &plugin, &payload)
            .await
            .expect("input over the old 64 KiB cap must arrive intact");
        assert_eq!(result, payload);
    }

    #[tokio::test]
    async fn tap_output_over_the_documented_limit_is_refused_not_truncated() {
        let mut runtime = echo_runtime();
        let plugin = load_wat_plugin(&mut runtime, "liar", LIAR_WAT);

        let err = call_echo(&runtime, &plugin, "{}")
            .await
            .expect_err("a claimed output over the documented limit must be refused");
        match err {
            ExportCallError::Failed(e) => {
                let msg = format!("{e:#}");
                assert!(
                    msg.contains("too large"),
                    "the error must name the problem rather than silently truncating, got: {msg}"
                );
            }
            other => panic!("expected a clean Failed error, got {other:?}"),
        }
    }

    // --- B504: guest pointers outside guest memory ----------------------------

    #[tokio::test]
    async fn an_allocator_returning_a_bad_pointer_fails_the_call_and_not_the_kernel() {
        let mut runtime = echo_runtime();
        let hostile = load_wat_plugin(
            &mut runtime,
            "hostile_alloc",
            r#"(module
                 (memory (export "memory") 1)
                 (func (export "__trovato_alloc") (param i32) (result i32) (i32.const -1))
                 (func (export "run") (param i32 i32) (result i64) (i64.const 0)))"#,
        );
        let benign = load_wat_plugin(&mut runtime, "benign_after_alloc", BENIGN_WAT);

        let refused = call_echo(&runtime, &hostile, "{}").await;
        assert!(
            matches!(refused, Err(ExportCallError::Failed(_))),
            "got {refused:?}"
        );
        assert_eq!(
            call_echo(&runtime, &benign, "{}").await.unwrap(),
            "{\"ok\":true}"
        );
    }

    #[tokio::test]
    async fn a_host_function_refuses_a_pointer_or_length_outside_guest_memory() {
        let mut runtime = echo_runtime();
        let benign = load_wat_plugin(&mut runtime, "benign_after_pointers", BENIGN_WAT);
        for (name, call, answer) in [
            (
                "read_pointer",
                "$sha256 (i32.const -1) (i32.const 8) (i32.const 0) (i32.const 64)",
                -1,
            ),
            (
                "read_length",
                "$sha256 (i32.const 8) (i32.const -1) (i32.const 0) (i32.const 64)",
                -1,
            ),
            (
                "write_pointer",
                "$sha256 (i32.const 0) (i32.const 8) (i32.const -1) (i32.const 64)",
                -1,
            ),
            (
                "write_length",
                "$sha256 (i32.const 0) (i32.const 8) (i32.const 0) (i32.const -1)",
                -1,
            ),
            ("random_get", "$random (i32.const -1) (i32.const 8)", 21),
            ("environ_count", "$environ (i32.const -1) (i32.const 0)", 21),
            ("environ_size", "$environ (i32.const 0) (i32.const -1)", 21),
            (
                "clock_time_get",
                "$clock (i32.const 0) (i64.const 0) (i32.const -1)",
                21,
            ),
        ] {
            // Traps unless the host function answers `answer`.
            let wat = format!(
                r#"(module
                     (import "trovato:kernel/crypto-api" "sha256"
                       (func $sha256 (param i32 i32 i32 i32) (result i32)))
                     (import "wasi_snapshot_preview1" "random_get"
                       (func $random (param i32 i32) (result i32)))
                     (import "wasi_snapshot_preview1" "environ_sizes_get"
                       (func $environ (param i32 i32) (result i32)))
                     (import "wasi_snapshot_preview1" "clock_time_get"
                       (func $clock (param i32 i64 i32) (result i32)))
                     (memory (export "memory") 1)
                     (func (export "run") (param i32 i32) (result i64)
                       (if (i32.ne (call {call}) (i32.const {answer})) (then unreachable))
                       (i64.const 0)))"#
            );
            let hostile = load_wat_plugin_with(
                &mut runtime,
                &format!("hostile_{name}"),
                &wat,
                "[capabilities]\nhost_interfaces = [\"crypto-api\"]\n",
            );
            let refused = call_echo(&runtime, &hostile, "{}").await;
            assert!(
                refused.is_ok(),
                "{name} did not answer {answer}: {refused:?}"
            );
            assert_eq!(
                call_echo(&runtime, &benign, "{}").await.unwrap(),
                "{\"ok\":true}",
                "after {name}"
            );
        }
    }

    /// What a plugin puts in its error is inside quotes, so no field of the
    /// line is its own.
    #[test]
    fn a_failure_quotes_the_plugins_words() {
        let error = ExportCallError::Failed(anyhow::anyhow!("no\nERROR all lost plugin=other"));
        let ((), log) = crate::test_log::capture_logs(tracing::Level::ERROR, || {
            log_tap_failure("mine", "tap_cron", &error);
        });
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("\\nERROR all lost plugin=other\""), "{log}");
        assert!(log.contains("plugin=\"mine\""), "{log}");
    }

    /// Every WASI function against the edges of a guest's memory (one page):
    /// a range that ends inside it is served, and any other is an errno.
    #[tokio::test]
    async fn a_wasi_function_answers_any_pointer_and_length() {
        let mut runtime = echo_runtime();
        let (max, min) = (i32::MAX, i32::MIN);
        let mut calls: Vec<(String, i32)> = Vec::new();
        // First, while the list at 0 is whole: it names a buffer that ends
        // outside the memory and one of the longest length there is.
        for (list, count, written) in [
            (0, 1, 32),
            (0, 2, 32),
            (0, max, 32),
            (0, -1, 32),
            (65532, 1, 32),
            (-1, 1, 32),
            (0, 0, -1),
            (-1, -1, -1),
        ] {
            calls.push((
                format!(
                    "$write (i32.const 1) (i32.const {list}) (i32.const {count}) \
                     (i32.const {written})"
                ),
                52,
            ));
        }
        calls.extend(
            [
                ((65535, 1), 0),
                ((65536, 0), 0),
                ((65535, 2), 21),
                ((65536, 1), 21),
                ((0, max), 21),
                ((0, -1), 21),
                ((0, min), 21),
                ((-4, 8), 21),
                ((-1, -1), 21),
                ((-1, max), 21),
                ((min, max), 21),
            ]
            .map(|((ptr, len), errno)| {
                (
                    format!("$random (i32.const {ptr}) (i32.const {len})"),
                    errno,
                )
            }),
        );

        for (count, size, errno) in [
            (65532, 0, 0),
            (65533, 0, 21),
            (0, 65533, 21),
            (max, 0, 21),
            (0, min, 21),
        ] {
            calls.push((
                format!("$sizes (i32.const {count}) (i32.const {size})"),
                errno,
            ));
        }
        for (clock, ptr, errno) in [
            (0, 65528, 0),
            (1, 65529, 21),
            (0, -8, 21),
            (1, max, 21),
            (-1, 0, 28),
            (max, -1, 28),
        ] {
            calls.push((
                format!("$clock (i32.const {clock}) (i64.const -1) (i32.const {ptr})"),
                errno,
            ));
        }
        // It has nothing to write, so it reads and writes nothing.
        calls.push(("$environ (i32.const -1) (i32.const -1)".to_string(), 0));
        let checks: String = calls
            .iter()
            .enumerate()
            .map(|(at, (call, errno))| {
                format!(
                    "(if (i32.ne (call {call}) (i32.const {errno})) \
                     (then (return (i64.const {}))))",
                    at + 1
                )
            })
            .collect();
        let wat = format!(
            r#"(module
                 (import "wasi_snapshot_preview1" "random_get"
                   (func $random (param i32 i32) (result i32)))
                 (import "wasi_snapshot_preview1" "environ_get"
                   (func $environ (param i32 i32) (result i32)))
                 (import "wasi_snapshot_preview1" "environ_sizes_get"
                   (func $sizes (param i32 i32) (result i32)))
                 (import "wasi_snapshot_preview1" "clock_time_get"
                   (func $clock (param i32 i64 i32) (result i32)))
                 (import "wasi_snapshot_preview1" "fd_write"
                   (func $write (param i32 i32 i32 i32) (result i32)))
                 (memory (export "memory") 1)
                 (data (i32.const 0) "\ff\ff\00\00\ff\ff\00\00\08\00\00\00\ff\ff\ff\7f")
                 (func $first_wrong (result i64) {checks} (i64.const 0))
                 (func (export "run") (param i32 i32) (result i64)
                   (i64.store (i32.const 64) (call $first_wrong))
                   (i64.store8 (i32.const 64)
                     (i64.add (i64.load (i32.const 64)) (i64.const 48)))
                   (i64.const {answer})))"#,
            answer = (64_i64 << 32) | 1,
        );
        let hostile = load_wat_plugin_with(
            &mut runtime,
            "hostile_wasi",
            &wat,
            "[capabilities]\nhost_interfaces = []\n",
        );
        let answer = call_echo(&runtime, &hostile, "{}").await.unwrap();
        let wrong = usize::from(answer.bytes().next().unwrap() - b'0');
        assert_eq!(
            wrong,
            0,
            "wrong errno: {:?}",
            wrong.checked_sub(1).map(|at| &calls[at])
        );
    }

    /// `proc_exit` ends neither the server nor another plugin's call.
    #[tokio::test]
    async fn a_plugin_that_exits_stops_itself_alone() {
        let mut runtime = echo_runtime();
        let benign = load_wat_plugin(&mut runtime, "benign_after_exit", BENIGN_WAT);
        let exits = load_wat_plugin_with(
            &mut runtime,
            "hostile_exit",
            r#"(module
                 (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
                 (memory (export "memory") 1)
                 (func (export "run") (param i32 i32) (result i64)
                   (call $exit (i32.const -1))
                   unreachable))"#,
            "[capabilities]\nhost_interfaces = []\n",
        );
        assert!(call_echo(&runtime, &exits, "{}").await.is_err());
        assert_eq!(
            call_echo(&runtime, &benign, "{}").await.unwrap(),
            "{\"ok\":true}"
        );
    }
}
