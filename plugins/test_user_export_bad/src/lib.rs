//! B382b fixture: a plugin whose export answer is not a list of data sets.

use trovato_sdk::prelude::*;

/// A string where a list of data sets belongs.
#[plugin_tap]
pub fn tap_user_export(_account: serde_json::Value) -> String {
    "this is not a list of data sets".to_string()
}
