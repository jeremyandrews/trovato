//! B382b fixture: a plugin whose export answer is not JSON at all.

/// Answers with text that does not parse as JSON, written without the tap
/// macro because the macro always serializes a valid document.
#[doc(hidden)]
#[unsafe(no_mangle)]
pub extern "C" fn tap_user_export(_ptr: i32, _len: i32) -> i64 {
    trovato_sdk::abi::leak_output(b"[{\"data_type\": \"broken\", ")
}
