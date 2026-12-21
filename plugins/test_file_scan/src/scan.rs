// The provider shared by `test_file_scan` and `test_file_scan_hash`: `include!`d
// by each crate's `lib.rs`, which carries the module documentation.

use base64::Engine as _;
use serde_json::{Value, json};
use trovato_sdk::host::{variables_get, variables_set};
use trovato_sdk::plugin_tap;
use trovato_sdk::types::FileScanRequest;

/// The EICAR antivirus test string.
const EICAR: &[u8] =
    b"X5O!P%@AP[4\\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*";

/// Answer as the `verdict` variable says.
#[plugin_tap]
pub fn tap_slot_file_scan(request: FileScanRequest) -> Value {
    let calls: u64 = variables_get("calls", "0")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let record = json!({
        "had_bytes": request.bytes.is_some(),
        "size": request.size,
        "sha256": request.sha256,
        "calls": calls + 1,
    });
    let _ = variables_set("calls", &(calls + 1).to_string());
    let _ = variables_set("last", &record.to_string());
    let verdict = variables_get("verdict", "clean").unwrap_or_default();
    match verdict.as_str() {
        "infected" => json!({"result": "infected", "signature": "Test.Scripted"}),
        "error" => json!({"result": "error", "message": "scripted scanner outage"}),
        "eicar" => {
            let found = request
                .bytes
                .as_deref()
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                .is_some_and(|raw| raw.windows(EICAR.len()).any(|w| w == EICAR));
            if found {
                json!({"result": "infected", "signature": "Eicar-Test-Signature"})
            } else {
                json!({"result": "clean"})
            }
        }
        "trap" => panic!("the fixture was asked to trap"),
        "junk" => Value::String("not an answer".into()),
        _ => json!({"result": "clean"}),
    }
}
