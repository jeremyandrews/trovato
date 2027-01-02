//! A `form.human_check` provider for tests only.
//!
//! It reads and writes the wire JSON itself rather than the SDK's typed
//! structs, so the fixture proves the contract as a plugin in any language
//! would see it.
//!
//! `describe` answers a fixed description of a challenge on
//! `https://challenge.human-check.test`. The site variable `describe` makes it
//! answer a description the kernel must refuse instead: `http_script`,
//! `bad_tag`, `bad_attr`, `bad_field` or `bad_csp`; `password_field` names the
//! form's own `password` input as its token field, which the kernel must
//! never read for it.
//!
//! `verify` posts the token, the client address and the form id to the site
//! variable `verify_url` (a mock on `127.0.0.1` in the tests) with a one second
//! timeout, and answers `pass` when the mock says `{"success": true}` and
//! `fail` when it says `{"success": false}`. A body that is not JSON is passed
//! back as the answer, which the kernel cannot read. A failed request (a
//! timeout, nothing listening) is `error`. The token `trap` makes the plugin
//! trap before it calls anything.

use serde_json::{Value, json};
use trovato_sdk::host;
use trovato_sdk::plugin_tap;
use trovato_sdk::types::HttpRequest;

/// The origin the fixture's challenge is served from.
const CHALLENGE: &str = "https://challenge.human-check.test";

/// The posted field the fixture's widget fills.
const TOKEN_FIELD: &str = "test-human-check-token";

/// The slot tap: `describe` or `verify`.
#[plugin_tap]
pub fn tap_slot_form_human_check(request: Value) -> Value {
    match request["op"].as_str() {
        Some("describe") => describe(),
        Some("verify") => verify(&request),
        _ => json!({"result": "error", "message": "unknown op"}),
    }
}

/// The description, or a broken one when the site variable asks for it.
fn describe() -> Value {
    let mut d = json!({
        "script": format!("{CHALLENGE}/api.js"),
        "element": {
            "tag": "div",
            "attributes": {"class": "test-human-check", "data-sitekey": "fixture-site-key"}
        },
        "token_field": TOKEN_FIELD,
        "csp": {
            "script_src": [CHALLENGE],
            "frame_src": [CHALLENGE],
            "connect_src": ["https://verify.human-check.test"]
        }
    });
    match host::variables_get("describe", "")
        .unwrap_or_default()
        .as_str()
    {
        "http_script" => d["script"] = json!("http://challenge.human-check.test/api.js"),
        "bad_tag" => d["element"]["tag"] = json!("iframe"),
        "bad_attr" => d["element"]["attributes"]["onload"] = json!("steal()"),
        "bad_field" => d["token_field"] = json!("token field!"),
        "bad_csp" => d["csp"]["frame_src"] = json!(["https://*.human-check.test"]),
        // A valid description whose token field is a form input of its own.
        "password_field" => d["token_field"] = json!("password"),
        _ => {}
    }
    d
}

/// Ask the verifier about the token.
fn verify(request: &Value) -> Value {
    let token = request["token"].as_str().unwrap_or_default();
    if token == "trap" {
        panic!("the fixture was asked to trap");
    }
    let url = host::variables_get("verify_url", "").unwrap_or_default();
    let body = json!({
        "token": token,
        "client_address": request["client_address"],
        "form_id": request["form_id"],
    });
    let mut http = HttpRequest::post(url, body.to_string());
    http.timeout_ms = Some(1000);
    http.headers
        .insert("content-type".to_string(), "application/json".to_string());
    let answer = match host::http_request(&http) {
        Ok(answer) => answer,
        Err(code) => {
            return json!({"result": "error", "message": format!("verifier unreachable ({code})")});
        }
    };
    match serde_json::from_str::<Value>(&answer.body) {
        Ok(v) if v["success"] == json!(true) => json!({"result": "pass"}),
        Ok(v) if v["success"] == json!(false) => {
            json!({"result": "fail", "message": "The fixture says this token is wrong."})
        }
        // Not an answer: hand it back as it came, so the kernel sees output it
        // cannot read.
        _ => Value::String(answer.body),
    }
}
