//! Exercises the result tap ABI with a caller supplied reason.
use serde_json::Value;
use trovato_sdk::plugin_tap_result;

#[plugin_tap_result]
fn tap_queue_worker(input: Value) -> Result<Value, String> {
    Err(input["reason"].as_str().unwrap_or_default().to_owned())
}
