//! B318 test fixture: queue one text message through the `message` host
//! interface and report what came back.
//!
//! `tap_queue_worker` takes `{"to": ..., "body": ...}` and answers
//! `{"id": "<message id>"}` on success or `{"code": <error code>}` on a refusal.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::plugin_tap;

#[plugin_tap]
fn tap_queue_worker(input: Value) -> Value {
    let to = input.get("to").and_then(Value::as_str).unwrap_or_default();
    let body = input
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match host::message_send(to, body) {
        Ok(id) => json!({ "id": id }),
        Err(code) => json!({ "code": code }),
    }
}
