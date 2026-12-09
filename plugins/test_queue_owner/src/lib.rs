//! Owns the queues the shared queue tests push into.
use serde_json::{Value, json};
use trovato_sdk::{plugin_tap, plugin_tap_result};

/// `shared` lists the sender fixture, `other` lists a plugin that is not
/// loaded, `private` and `own` list nobody.
#[plugin_tap]
fn tap_queue_info() -> Value {
    json!([
        { "name": "shared", "concurrency": 1, "shared_with": ["test_queue_sender"] },
        { "name": "other", "concurrency": 1, "shared_with": ["someone_else"] },
        { "name": "private", "concurrency": 1 },
        { "name": "own", "concurrency": 1 }
    ])
}

/// Fail every job with the input it was handed, so the test reads exactly what
/// the worker saw from the row's `last_error`.
#[plugin_tap_result]
fn tap_queue_worker(input: Value) -> Result<Value, String> {
    Err(input.to_string())
}

/// Push to the owner's own queue with the ordinary `push`.
#[plugin_tap]
fn tap_cron(_input: Value) -> Value {
    let pushed = trovato_sdk::host::queue_push("own", &json!({ "n": 1 }));
    json!({ "code": pushed.err().unwrap_or(0) })
}
