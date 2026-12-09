//! B297c test fixture: a plugin that converts a stored file to Markdown.
//!
//! One driver, `tap_queue_worker`, takes `{"file_id": "...", "options": "...",
//! "nonce": "..."}` and answers `{"ok": {markdown, images, report}}` or
//! `{"error": "<short code>", "code": <negative code>}`, so a suite can drive
//! the `doc-convert` host interface as the user a request carries, or from the
//! queue as the background principal. The answer is also stored in the
//! `queue_result` variable, tagged with the job's nonce, for the suite that
//! drains the real queue and waits for it.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::plugin_tap;

#[plugin_tap]
fn tap_queue_worker(input: Value) -> Value {
    let file_id = input.get("file_id").and_then(Value::as_str).unwrap_or("");
    let options = input.get("options").and_then(Value::as_str).unwrap_or("");
    let mut answer = match host::convert_file(file_id, options) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(ok) => json!({ "ok": ok }),
            Err(_) => json!({ "error": "unreadable", "code": 0 }),
        },
        Err(code) => json!({
            "error": host::doc_convert_error_name(code).unwrap_or("other"),
            "code": code,
        }),
    };
    if let Some(nonce) = input.get("nonce") {
        answer["nonce"] = nonce.clone();
        let _ = host::variables_set("queue_result", &answer.to_string());
    }
    answer
}
