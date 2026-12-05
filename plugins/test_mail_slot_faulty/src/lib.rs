//! A `mail.transport` provider that misbehaves, for tests only.
//!
//! The subject picks the behaviour: `trap` panics, `loop` never returns,
//! `garbage` answers something that is not JSON, `unknown` answers an unknown
//! `result`, `temporary` and `permanent` answer as the contract says, anything
//! else is accepted.

use trovato_sdk::prelude::*;

/// The slot tap.
#[plugin_tap]
pub fn tap_slot_mail_transport(input_json: String) -> String {
    let request: MailTransportRequest = match serde_json::from_str(&input_json) {
        Ok(r) => r,
        Err(_) => return "unreadable".to_string(),
    };
    match request.subject.as_str() {
        "trap" => panic!("faulty provider trapped"),
        "loop" => {
            let mut n: u64 = 0;
            loop {
                n = std::hint::black_box(n.wrapping_add(1));
            }
        }
        "garbage" => "this is not json".to_string(),
        "unknown" => r#"{"result":"maybe"}"#.to_string(),
        "temporary" => serde_json::to_string(&MailTransportResponse::Temporary {
            message: "faulty says try later".to_string(),
        })
        .unwrap_or_default(),
        "permanent" => serde_json::to_string(&MailTransportResponse::Permanent {
            message: "faulty says never".to_string(),
        })
        .unwrap_or_default(),
        _ => serde_json::to_string(&MailTransportResponse::Accepted).unwrap_or_default(),
    }
}
