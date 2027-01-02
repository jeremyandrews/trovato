//! Request context host functions for WASM plugins.
//!
//! Provides per-request key-value storage for plugin communication, and the
//! language the request is rendered in.

use anyhow::Result;
use trovato_sdk::host_errors;
use wasmtime::Linker;

use super::trace::HostCallGuard;

use super::{read_string_from_memory, write_string_to_memory};
use crate::plugin::{PluginState, WasmtimeExt};

/// What `language` answers, as JSON (`trovato_sdk::types::RequestLanguage`).
///
/// The request's language is the one the kernel negotiated and renders the page
/// in (`crate::i18n`), never one read again from the address or a header.
/// Outside a request there is none, and the answer is the site's default.
fn language_json(state: &PluginState) -> Result<String, i32> {
    let languages = state
        .request
        .services()
        .and_then(|services| services.plugin_runtime())
        .and_then(|runtime| runtime.languages())
        .ok_or(host_errors::ERR_NO_SERVICES)?;
    let default = languages.default_language();
    Ok(serde_json::json!({
        "language": crate::i18n::request_language().as_deref().unwrap_or(default),
        "prefix": crate::i18n::request_language_prefix(),
        "default": default,
        "languages": languages.known(),
    })
    .to_string())
}

/// Register request context host functions.
pub fn register_request_context_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // get(key) -> option<string>
    // Returns -1 if not found, or length if found
    linker
        .func_wrap(
            "trovato:kernel/request-context",
            "get",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             key_ptr: i32,
             key_len: i32,
             out_ptr: i32,
             out_max_len: i32|
             -> i32 {
                let _trace = HostCallGuard::new(&caller, "trovato:kernel/request-context", "get");
                let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                    return -1;
                };

                let Ok(key) = read_string_from_memory(&memory, &caller, key_ptr, key_len) else {
                    return -1;
                };

                // Namespace key by plugin name for isolation between plugins.
                let namespaced_key = format!("{}:{key}", caller.data().plugin_name);
                let value = caller
                    .data()
                    .request
                    .get_context(&namespaced_key)
                    .map(|s| s.to_string());

                match value {
                    Some(v) => {
                        write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &v)
                            .unwrap_or(-1)
                    }
                    None => -1,
                }
            },
        )
        .into_anyhow()?;

    // set(key, value)
    linker
        .func_wrap(
            "trovato:kernel/request-context",
            "set",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             key_ptr: i32,
             key_len: i32,
             value_ptr: i32,
             value_len: i32| {
                let _trace = HostCallGuard::new(&caller, "trovato:kernel/request-context", "set");
                let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                    return;
                };

                let Ok(key) = read_string_from_memory(&memory, &caller, key_ptr, key_len) else {
                    return;
                };

                let Ok(value) = read_string_from_memory(&memory, &caller, value_ptr, value_len)
                else {
                    return;
                };

                // Namespace key by plugin name for isolation between plugins.
                let namespaced_key = format!("{}:{key}", caller.data().plugin_name);
                caller.data_mut().request.set_context(namespaced_key, value);
            },
        )
        .into_anyhow()?;

    // language() -> string (JSON)
    linker
        .func_wrap(
            "trovato:kernel/request-context",
            "language",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             out_ptr: i32,
             out_max_len: i32|
             -> i32 {
                let _trace =
                    HostCallGuard::new(&caller, "trovato:kernel/request-context", "language");
                let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                    return host_errors::ERR_MEMORY_MISSING;
                };
                match language_json(caller.data()) {
                    Ok(json) => {
                        write_string_to_memory(&memory, &mut caller, out_ptr, out_max_len, &json)
                            .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT)
                    }
                    Err(code) => code,
                }
            },
        )
        .into_anyhow()?;

    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use wasmtime::Engine;

    #[test]
    fn register_request_context_succeeds() {
        let config = wasmtime::Config::new();
        let engine = Engine::new(&config).unwrap();
        let mut linker: Linker<PluginState> = Linker::new(&engine);

        let result = register_request_context_functions(&mut linker);
        assert!(result.is_ok());
    }
}
