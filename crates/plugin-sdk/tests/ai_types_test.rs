//! The AI types as a plugin sees them: from outside the SDK crate.
//!
//! The types are `#[non_exhaustive]`, so this file can build them only through
//! their constructors and setters, and must match them with `..` or a wildcard
//! arm. It pins the JSON each one produces, which is the JSON the struct
//! literals of the previous SDK produced (checked inside the crate by
//! `ai_wire_tests`), so the kernel reads a new plugin and an old one alike.

// Tests are allowed to use unwrap/expect freely.
#![allow(clippy::expect_used)]

use trovato_sdk::types::{
    AiMessage, AiOperationType, AiRequest, AiRequestContext, AiRequestDecision, AiRequestOptions,
    AiUsage,
};
use uuid::Uuid;

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serialize")
}

#[test]
fn a_plugin_builds_every_ai_type_through_constructors() {
    let request = AiRequest::chat(vec![
        AiMessage::system("sys"),
        AiMessage::new("user", "prompt"),
    ])
    .with_provider("p1")
    .with_model("m1")
    .with_input("text")
    .with_options(
        AiRequestOptions::new()
            .with_max_tokens(64)
            .with_temperature(0.5)
            .with_top_p(0.25)
            .with_stop(vec!["END".to_string()]),
    );
    assert_eq!(
        json(&request),
        r#"{"operation":"chat","provider_id":"p1","model":"m1","messages":[{"role":"system","content":"sys"},{"role":"user","content":"prompt"}],"input":"text","options":{"max_tokens":64,"temperature":0.5,"top_p":0.25,"stop":["END"]}}"#
    );
    let back: AiRequest = serde_json::from_str(&json(&request)).expect("round trip");
    assert_eq!(json(&back), json(&request));

    assert_eq!(
        json(&AiRequest::embedding("abc")),
        r#"{"operation":"embedding","messages":[],"input":"abc","options":{}}"#
    );
    assert_eq!(
        json(&AiRequest::new(AiOperationType::Moderation)),
        r#"{"operation":"moderation","messages":[],"options":{}}"#
    );

    assert_eq!(
        json(&AiUsage::new(10, 5)),
        r#"{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}"#
    );

    let user = Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").expect("uuid");
    let item = Uuid::parse_str("fedcba98-7654-3210-fedc-ba9876543210").expect("uuid");
    assert_eq!(
        json(
            &AiRequestContext::new(user, "trovato_ai", AiOperationType::Chat)
                .with_item(item)
                .with_field("summary")
        ),
        r#"{"user_id":"01234567-89ab-cdef-0123-456789abcdef","plugin_name":"trovato_ai","operation_type":"chat","item_id":"fedcba98-7654-3210-fedc-ba9876543210","field_name":"summary"}"#
    );
}

#[test]
fn a_plugin_matches_ai_enums_with_a_wildcard() {
    // Outside the SDK a match on these enums needs a wildcard arm, so a variant
    // a later minor release adds does not break the plugin.
    fn route(op: AiOperationType) -> &'static str {
        match op {
            AiOperationType::Chat => "chat",
            AiOperationType::Embedding => "embedding",
            _ => "unsupported",
        }
    }
    assert_eq!(route(AiOperationType::Chat), "chat");
    assert_eq!(route(AiOperationType::Moderation), "unsupported");

    fn allowed(decision: &AiRequestDecision) -> bool {
        match decision {
            AiRequestDecision::Deny(_) => false,
            AiRequestDecision::Allow | AiRequestDecision::AllowModified => true,
            _ => true,
        }
    }
    assert!(allowed(&AiRequestDecision::Allow));
    assert!(allowed(&AiRequestDecision::AllowModified));
    assert!(!allowed(&AiRequestDecision::Deny("no".to_string())));
}

#[test]
fn a_plugin_matches_access_verdicts_with_a_wildcard() {
    use trovato_sdk::types::{AccessResult, FieldAccessResult};
    // A plugin returns the variants as before, and a match on them outside the
    // SDK needs a wildcard arm.
    fn grants(result: &AccessResult) -> bool {
        match result {
            AccessResult::Grant | AccessResult::GrantUnpublished => true,
            AccessResult::Deny | AccessResult::Neutral => false,
            _ => false,
        }
    }
    assert!(grants(&AccessResult::Grant));
    assert!(!grants(&AccessResult::Neutral));
    assert_eq!(
        json(&AccessResult::GrantUnpublished),
        "\"GrantUnpublished\""
    );

    fn hides(result: &FieldAccessResult) -> bool {
        match result {
            FieldAccessResult::Deny => true,
            FieldAccessResult::Allow | FieldAccessResult::NoOpinion => false,
            _ => true,
        }
    }
    assert!(hides(&FieldAccessResult::Deny));
    assert!(!hides(&FieldAccessResult::NoOpinion));
    assert_eq!(json(&FieldAccessResult::NoOpinion), "\"NoOpinion\"");
}
