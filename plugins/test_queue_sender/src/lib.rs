//! Pushes into another plugin's queue with `queue_push_to`.
use serde_json::{Value, json};
use trovato_sdk::plugin_tap;

/// Input: `{ "owner", "queue", "payload" }`. Returns the host code, 0 on success.
#[plugin_tap]
fn tap_cron(input: Value) -> Value {
    let owner = input["owner"].as_str().unwrap_or_default();
    let queue = input["queue"].as_str().unwrap_or_default();
    let code = trovato_sdk::host::queue_push_to(owner, queue, &input["payload"])
        .err()
        .unwrap_or(0);
    json!({ "code": code })
}
