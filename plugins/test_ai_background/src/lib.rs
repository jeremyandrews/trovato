//! P11c end-to-end test fixture: the **background-AI principal** (D-40 / D-41).
//!
//! Built with the real `trovato-plugin-sdk` and the real `wasm32-wasip1`
//! toolchain — the same path a plugin author uses — so the P11c integration suite
//! exercises the background-principal authorization through genuine SDK-compiled
//! WASM rather than an in-test decision stub.
//!
//! Its single tap, `tap_cron`, calls the `ai-request` host function and returns
//! the outcome as JSON: `{"ai_code": <i32>}` on the host's error path, or
//! `{"ok": <content>}` if a provider actually answered. The integration test
//! dispatches this plugin under a **background** `RequestState` and asserts the
//! code: with the `ai_background` capability the call clears authorization and
//! reaches the provider lookup (settings the test makes unreadable ⇒
//! `ERR_AI_REQUEST_FAILED`); under a web/anonymous `RequestState` the same call is
//! denied at the permission gate (`ERR_AI_PERMISSION_DENIED`), proving the
//! web-denial is intact even for a capability-holding plugin.

use serde_json::json;
use trovato_sdk::plugin_tap;
use trovato_sdk::types::{AiMessage, AiRequest};

/// Background-AI driver, dispatched by the P11c suite via `TapDispatcher`.
///
/// Issues a minimal Chat `ai-request` and reports the host result verbatim so the
/// test can assert the exact authorization outcome.
#[plugin_tap]
fn tap_cron(input: serde_json::Value) -> serde_json::Value {
    if let Some(url) = input.get("http_url").and_then(|value| value.as_str()) {
        let request = trovato_sdk::types::HttpRequest::get(url);
        return match trovato_sdk::host::http_request(&request) {
            Ok(response) => json!({ "http_status": response.status }),
            Err(code) => json!({ "http_code": code }),
        };
    }
    let request = AiRequest::chat(vec![AiMessage::user("ping")]);

    match trovato_sdk::host::ai_request(&request) {
        Ok(response) => json!({ "ok": response.content }),
        Err(code) => json!({ "ai_code": code }),
    }
}
