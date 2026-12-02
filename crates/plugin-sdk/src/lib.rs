//! Trovato Plugin SDK
//!
//! Types, traits, and host function bindings for Trovato WASM plugins.
//! Plugins depend on this crate and use its proc macros and builder APIs
//! to interact with the Kernel across the WASM boundary.

pub mod abi;
pub mod host;
pub mod host_errors;
pub mod render;
pub mod types;

pub use render::escape_html;

/// Failure strings for a queue worker exported with [`plugin_tap_result`].
pub struct QueueError;

impl QueueError {
    /// Record the reason and retry with the configured backoff.
    pub fn retry(reason: impl Into<String>) -> String {
        reason.into()
    }

    /// Send the job directly to the dead letter list with this reason.
    pub fn permanent(reason: impl Into<String>) -> String {
        serde_json::json!({"permanent": true, "reason": reason.into()}).to_string()
    }
}

// Re-export proc macros
pub use trovato_sdk_macros::{plugin_tap, plugin_tap_result};

// Re-export serde_json for use in macro-generated code
#[doc(hidden)]
pub use serde_json;

pub mod prelude {
    pub use crate::render;
    pub use crate::types::*;
    pub use crate::{plugin_tap, plugin_tap_result};
    pub use uuid::Uuid;
}
