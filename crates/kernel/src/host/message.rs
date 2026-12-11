//! The `message` host interface (B318): queue one text message.
//!
//! `message-send(to, body)` hands the message to [`MessageService::queue`], the
//! one path that writes `message_outbox`, so a plugin meets the same checks as
//! the CLI: a provider must be configured, the recipient must normalise to
//! E.164, the body must be plain text of at most 1600 characters, and the site's
//! daily cap and the recipient's hourly cap hold. Success is the message id:
//! queued, not delivered. The interface is gated like every other: a plugin
//! that does not declare `message` has no function linked and fails to load if
//! it imports one. A plugin that is itself a `message.send` provider must not
//! declare it, so a provider cannot loop.
//!
//! [`MessageService::queue`]: crate::services::message::MessageService::queue

use anyhow::Result;
use tracing::warn;
use wasmtime::Linker;

use super::trace::TracedLinker;
use super::{read_string_from_memory, write_string_to_memory};
use crate::models::DEFAULT_TENANT_ID;
use crate::plugin::{PluginState, WasmtimeExt};
use trovato_sdk::host_errors;

/// The longest recipient string read from a guest: far above any E.164 number.
const MAX_TO_BYTES: i32 = 256;
/// The longest body read from a guest: 1600 characters at four bytes each.
const MAX_BODY_BYTES: i32 = 6400;
/// The smallest id buffer: `msg-` and the 19 digits of an `i64`.
const MIN_ID_BUF: i32 = 24;

/// Register the message host function.
///
/// # Errors
///
/// Returns an error if the linker rejects a definition (a duplicate name).
pub fn register_message_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // message-send(to, body) -> result<string, string>, as bytes written (the
    // message id) or a negative error code.
    linker
        .func_wrap_async_traced(
            "trovato:kernel/message",
            "message-send",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (to_ptr, to_len, body_ptr, body_len, out_ptr, out_max_len): (
                i32,
                i32,
                i32,
                i32,
                i32,
                i32,
            )| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    // Bound the guest slices before copying them, and check the id's
                    // destination before queueing: once the row is written a failure
                    // here would invite a retry that queues a second billable message.
                    if !(0..=MAX_TO_BYTES).contains(&to_len) {
                        return host_errors::ERR_MESSAGE_INVALID_RECIPIENT;
                    }
                    if !(0..=MAX_BODY_BYTES).contains(&body_len) {
                        return host_errors::ERR_MESSAGE_INVALID_BODY;
                    }
                    let out_fits = out_ptr >= 0
                        && out_max_len >= MIN_ID_BUF
                        && (out_ptr as usize)
                            .checked_add(out_max_len as usize)
                            .is_some_and(|end| end <= memory.data_size(&caller));
                    if !out_fits {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    }
                    let Ok(to) = read_string_from_memory(&memory, &caller, to_ptr, to_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(body) = read_string_from_memory(&memory, &caller, body_ptr, body_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    let plugin = caller.data().plugin_name.clone();
                    let Some(message) = caller
                        .data()
                        .request
                        .services()
                        .and_then(|s| s.message.clone())
                    else {
                        return host_errors::ERR_NO_SERVICES;
                    };
                    let origin = format!("plugin:{plugin}");
                    let id = match message.queue(DEFAULT_TENANT_ID, &to, &body, &origin).await {
                        Ok(id) => message.message_id(id),
                        Err(e) => {
                            // The plugin gets the code; the operator gets the
                            // reason, naming the plugin and the limit.
                            warn!(plugin = %plugin, reason = %e, "plugin message refused");
                            return e.code();
                        }
                    };
                    write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &id)
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                })
            },
        )
        .into_anyhow()?;

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn register_message_succeeds() {
        let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
        let mut linker: Linker<PluginState> = Linker::new(&engine);
        assert!(register_message_functions(&mut linker).is_ok());
    }
}
