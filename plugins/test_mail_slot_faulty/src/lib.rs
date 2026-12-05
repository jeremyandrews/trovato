//! A `mail.transport` provider that misbehaves, for tests only.
//!
//! The subject picks the behaviour: `trap` panics, `loop` never returns,
//! `garbage` answers something that is not a response, `unknown` answers an unknown
//! `result`, `temporary` and `permanent` answer as the contract says, anything
//! else is accepted.

use trovato_sdk::prelude::*;

/// The slot tap.
#[plugin_tap]
pub fn tap_slot_mail_transport(request: MailTransportRequest) -> serde_json::Value {
    use serde_json::json;
    let response = |r: MailTransportResponse| serde_json::to_value(r).unwrap_or_default();
    match request.subject.as_str() {
        "trap" => panic!("faulty provider trapped"),
        "loop" => {
            let mut n: u64 = 0;
            loop {
                n = std::hint::black_box(n.wrapping_add(1));
            }
        }
        "garbage" => json!("this is not a valid answer"),
        "unknown" => json!({"result": "maybe"}),
        "temporary" => response(MailTransportResponse::Temporary {
            message: "faulty says try later".to_string(),
        }),
        "permanent" => response(MailTransportResponse::Permanent {
            message: "faulty says never".to_string(),
        }),
        _ => response(MailTransportResponse::Accepted),
    }
}
