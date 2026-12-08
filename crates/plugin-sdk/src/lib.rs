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

// Tests are allowed to use unwrap/expect freely.
#[cfg(test)]
#[allow(clippy::expect_used)]
mod ai_wire_tests;

pub use render::escape_html;

/// Currency amounts, locale formatting and named rounding for plugins.
///
/// ```
/// use trovato_sdk::money::{Currency, Money, Rate, Rounding};
/// let fee = Money { amount_minor: 125, currency: Currency::from_code("EUR")? };
/// let share = fee.apply_rate(Rate(2000), Rounding::HalfEven)?;
/// assert_eq!(trovato_sdk::serde_json::to_string(&share)?, r#"{"amount_minor":25,"currency":"EUR"}"#);
/// for (rule, name) in [(Rounding::HalfEven, "HalfEven"), (Rounding::HalfUp, "HalfUp"),
///                      (Rounding::Down, "Down"), (Rounding::Up, "Up")] {
///     let stored = trovato_sdk::serde_json::to_value(rule)?;
///     assert_eq!(stored, name);
///     assert_eq!(trovato_sdk::serde_json::from_value::<Rounding>(stored)?, rule);
/// }
/// assert!(trovato_sdk::serde_json::from_str::<Currency>(r#""ZZZ""#).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub use trovato_money as money;

/// Failure strings for a queue worker exported with [`plugin_tap_result`].
pub struct QueueError;

impl QueueError {
    /// Record the reason and retry with the configured backoff.
    pub fn retry(reason: impl Into<String>) -> String {
        let reason = reason.into();
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&reason)
            && value.get("permanent").and_then(|flag| flag.as_bool()) == Some(true)
            && value.get("reason").is_some_and(|text| text.is_string())
        {
            return format!("retry: {reason}");
        }
        reason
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
