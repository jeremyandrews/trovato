//! The `doc-convert` host interface: a plugin converts a stored file to Markdown.
//!
//! `convert-file(file-id, options-json)` runs
//! [`DocConvertService::convert_file`](crate::services::doc_convert::DocConvertService::convert_file)
//! and returns `{markdown, images, report}` as JSON. A refusal is a negative
//! code ([`host_errors::ERR_DOC_NOT_FOUND`] and its neighbours), one for each of
//! the short names the WIT contract gives (`not-found`, `too-large`,
//! `needs-ocr`, `malformed`, `unsupported`, `timed-out`, `denied`).
//!
//! # Access
//!
//! In a request the acting user must be able to view the file: the rule the
//! file route serves it by (a file they uploaded that no item references, a file an item they
//! may view references, every file for a user who administers files). From
//! cron or the queue worker the plugin must declare `item_background`; the call
//! is then decided by the same rule for the `system` account, from what its role
//! grants (`access files`). Without it the call is
//! [`host_errors::ERR_DOC_DENIED`]. A file the
//! viewer may not see is `denied`, the same answer for a file that does not
//! exist for them, so the call does not confirm an id.

use anyhow::Result;
use trovato_sdk::host_errors;
use uuid::Uuid;
use wasmtime::Linker;

use super::trace::TracedLinker;
use super::{read_string_from_memory, write_string_to_memory};
use crate::plugin::{PluginState, WasmtimeExt};
use crate::services::doc_convert::{ConvertOptions, DocConvertError};

/// Longest `options-json` accepted.
const MAX_OPTIONS_BYTES: i32 = 4096;

/// The code a plugin gets for a failed conversion.
pub fn code_for(error: &DocConvertError) -> i32 {
    match error {
        DocConvertError::NotFound => host_errors::ERR_DOC_NOT_FOUND,
        DocConvertError::TooLarge => host_errors::ERR_DOC_TOO_LARGE,
        DocConvertError::NeedsOcr => host_errors::ERR_DOC_NEEDS_OCR,
        DocConvertError::Malformed(_) => host_errors::ERR_DOC_MALFORMED,
        DocConvertError::Unsupported => host_errors::ERR_DOC_UNSUPPORTED,
        DocConvertError::TimedOut => host_errors::ERR_DOC_TIMED_OUT,
    }
}

/// Run one call: check access, convert, serialize.
async fn convert_file(
    state: &PluginState,
    file_id: &str,
    options_json: &str,
    out_max_len: i32,
) -> Result<String, i32> {
    let options: ConvertOptions = if options_json.trim().is_empty() {
        ConvertOptions::default()
    } else {
        serde_json::from_str(options_json).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)?
    };
    let file_id = Uuid::parse_str(file_id.trim()).map_err(|_| host_errors::ERR_DOC_NOT_FOUND)?;

    let user = &state.request.user;
    if user.is_background() && !state.item_background {
        return Err(host_errors::ERR_DOC_DENIED);
    }
    let Some(services) = state.request.services() else {
        return Err(host_errors::ERR_NO_SERVICES);
    };
    let Some(convert) = services.doc_convert_service() else {
        return Err(host_errors::ERR_NO_SERVICES);
    };
    // Every caller, the background `system` account included, reads only a
    // file it may be served: its role's `access files`, a referencing item it
    // may view, or its own unreferenced upload.
    let Some(items) = services.item_service() else {
        return Err(host_errors::ERR_NO_SERVICES);
    };
    let viewable = items
        .servable_files_by_id(&[file_id], |uri| uri.to_string(), user, None)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "doc-convert: access check failed");
            host_errors::ERR_DOC_DENIED
        })?;
    if !viewable.contains_key(&file_id) {
        return Err(host_errors::ERR_DOC_DENIED);
    }

    let conversion = convert
        .convert_file(file_id, &options)
        .await
        .map_err(|e| code_for(&e))?;
    // Refuse rather than truncate (a cut is invalid JSON), and take back the
    // images a caller that gets no result would never learn of.
    match serde_json::to_string(&conversion) {
        Ok(json) if usize::try_from(out_max_len).is_ok_and(|max| json.len() <= max) => Ok(json),
        other => {
            convert.discard_images(&conversion.images).await;
            Err(if other.is_ok() {
                host_errors::ERR_DOC_TOO_LARGE
            } else {
                host_errors::ERR_SERIALIZE_FAILED
            })
        }
    }
}

/// Register the `doc-convert` host interface.
///
/// # Errors
///
/// Returns an error if the linker rejects a definition (a duplicate name).
pub fn register_doc_convert_functions(linker: &mut Linker<PluginState>) -> Result<()> {
    // convert-file(file_id, options_json, out) -> i32 (bytes written or error)
    linker
        .func_wrap_async_traced(
            "trovato:kernel/doc-convert",
            "convert-file",
            |mut caller: wasmtime::Caller<'_, PluginState>,
             (id_ptr, id_len, opt_ptr, opt_len, out_ptr, out_max_len): (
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
                    if !(0..=256).contains(&id_len) || !(0..=MAX_OPTIONS_BYTES).contains(&opt_len) {
                        return host_errors::ERR_PARAM_DESERIALIZE;
                    }
                    let Ok(id) = read_string_from_memory(&memory, &caller, id_ptr, id_len) else {
                        return host_errors::ERR_PARAM1_READ;
                    };
                    let Ok(options) = read_string_from_memory(&memory, &caller, opt_ptr, opt_len)
                    else {
                        return host_errors::ERR_PARAM2_OR_OUTPUT;
                    };
                    match convert_file(caller.data(), &id, &options, out_max_len).await {
                        Ok(json) => write_string_to_memory(
                            &memory,
                            &mut caller,
                            out_ptr,
                            out_max_len,
                            &json,
                        )
                        .unwrap_or(host_errors::ERR_PARAM3_READ),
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
    fn register_doc_convert_succeeds() {
        let engine = wasmtime::Engine::new(&wasmtime::Config::new()).unwrap();
        let mut linker: Linker<PluginState> = Linker::new(&engine);
        assert!(register_doc_convert_functions(&mut linker).is_ok());
    }

    #[test]
    fn every_error_has_its_own_code() {
        let all = [
            DocConvertError::NotFound,
            DocConvertError::TooLarge,
            DocConvertError::NeedsOcr,
            DocConvertError::Malformed(String::new()),
            DocConvertError::Unsupported,
            DocConvertError::TimedOut,
        ];
        let mut codes: Vec<i32> = all.iter().map(code_for).collect();
        codes.push(host_errors::ERR_DOC_DENIED);
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 7);
    }
}
