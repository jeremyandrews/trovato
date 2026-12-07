//! The `geo` host interface: a plugin turns an address into coordinates.
//!
//! `geocode(request-json)` hands the request to the kernel's one
//! [`GeoService`](crate::services::geo::GeoService), which answers from its
//! cache or asks the providers the operator chose for the `geo.geocode` slot
//! (`docs/design/slots.md`). The answer is the slot contract's JSON, plus
//! `unavailable` when no provider could answer. **A failure to geocode is an
//! answer, never an error code**: a plugin that fills a point on save
//! (`tap-field-validate`) leaves it empty and the save goes on.
//!
//! The interface is deny unless declared (`host_interfaces = ["geo"]`), like
//! every other. The address leaves the site for the operator's vendor.

use anyhow::Result;
use trovato_sdk::host_errors;
use trovato_sdk::types::{GeocodeRequest, GeocodeResponse};
use wasmtime::Linker;

use super::trace::TracedLinker;
use super::{read_string_from_memory, write_string_to_memory};
use crate::plugin::{PluginState, WasmtimeExt};

/// Most bytes of request JSON accepted: 512 characters of any width and room
/// for the other fields.
pub const MAX_REQUEST_BYTES: usize = 4096;

/// Answer one request as the JSON a plugin gets, or the error code of a
/// request that is not JSON of this shape.
///
/// # Errors
///
/// [`host_errors::ERR_PARAM_DESERIALIZE`] for unreadable JSON,
/// [`host_errors::ERR_NO_SERVICES`] when no geocoding service is bound.
pub async fn geocode(state: &PluginState, request_json: &str) -> Result<String, i32> {
    if request_json.len() > MAX_REQUEST_BYTES {
        return Err(host_errors::ERR_PARAM_DESERIALIZE);
    }
    let request: GeocodeRequest =
        serde_json::from_str(request_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?;
    let geo = state
        .request
        .services()
        .and_then(|s| s.geo_service())
        .ok_or(host_errors::ERR_NO_SERVICES)?;
    let answer: GeocodeResponse = geo.lookup(&request).await;
    serde_json::to_string(&answer).map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
}

/// Register the geo host function.
///
/// # Errors
///
/// Returns an error if the linker rejects a definition (a duplicate name).
pub fn register_geo_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // geocode(req_ptr, req_len, out_ptr, out_max_len) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/geo",
            "geocode",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (req_ptr, req_len, out_ptr, out_max_len): (i32, i32, i32, i32)| {
                Box::new(async move {
                    let Some(wasmtime::Extern::Memory(memory)) = caller.get_export("memory") else {
                        return host_errors::ERR_MEMORY_MISSING;
                    };
                    // Refuse before copying: the length is the guest's to choose.
                    if req_len < 0 || req_len as usize > MAX_REQUEST_BYTES {
                        return host_errors::ERR_PARAM_DESERIALIZE;
                    }
                    let Ok(request_json) =
                        read_string_from_memory(&memory, &caller, req_ptr, req_len)
                    else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    match geocode(caller.data(), &request_json).await {
                        Ok(json) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &json,
                        )
                        .unwrap_or(host_errors::ERR_PARAM2_OR_OUTPUT),
                        Err(code) => code,
                    }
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
    fn register_geo_succeeds() {
        let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
        let mut linker: Linker<PluginState> = Linker::new(&engine);
        assert!(register_geo_functions(&mut linker).is_ok());
    }
}
