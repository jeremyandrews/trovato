//! Wire compatibility of the AI types built through their constructors, and
//! of the access verdict enums.
//!
//! Every AI type a plugin builds is `#[non_exhaustive]`, so a plugin can only
//! build it through the constructors and setters. These tests build each type
//! that way and assert the JSON is byte for byte what the struct literal of the
//! same values produces, and what the pinned string says. The struct literals
//! stand for the previous SDK: a plugin compiled against it, and the kernel
//! reading what that plugin sends, see the same bytes.

use crate::types::{
    AiMessage, AiOperationType, AiRequest, AiRequestContext, AiRequestDecision, AiRequestOptions,
    AiUsage,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

/// Serialize `built` and `literal`, assert both match `pinned` byte for byte,
/// and that `built` survives a round trip through `serde_json` unchanged.
fn assert_wire<T: Serialize + DeserializeOwned>(built: &T, literal: &T, pinned: &str) {
    let built_json = serde_json::to_string(built).expect("serialize the built value");
    let literal_json = serde_json::to_string(literal).expect("serialize the literal");
    assert_eq!(built_json, literal_json, "constructor and literal differ");
    assert_eq!(built_json, pinned, "wire format moved");
    let back: T = serde_json::from_str(&built_json).expect("deserialize the built value");
    let again = serde_json::to_string(&back).expect("serialize the round trip");
    assert_eq!(again, built_json, "round trip changed the JSON");
}

fn context_user() -> Uuid {
    Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").expect("fixed uuid parses")
}

fn context_item() -> Uuid {
    Uuid::parse_str("fedcba98-7654-3210-fedc-ba9876543210").expect("fixed uuid parses")
}

#[test]
fn ai_operation_type_wire_format() {
    for (op, pinned) in [
        (AiOperationType::Chat, "\"chat\""),
        (AiOperationType::Embedding, "\"embedding\""),
        (AiOperationType::ImageGeneration, "\"image_generation\""),
        (AiOperationType::SpeechToText, "\"speech_to_text\""),
        (AiOperationType::TextToSpeech, "\"text_to_speech\""),
        (AiOperationType::Moderation, "\"moderation\""),
    ] {
        assert_wire(&op, &op, pinned);
    }
}

#[test]
fn ai_message_wire_format() {
    let literal = |role: &str, content: &str| AiMessage {
        role: role.to_string(),
        content: content.to_string(),
    };
    assert_wire(
        &AiMessage::new("user", "hi"),
        &literal("user", "hi"),
        r#"{"role":"user","content":"hi"}"#,
    );
    assert_wire(
        &AiMessage::system("be brief"),
        &literal("system", "be brief"),
        r#"{"role":"system","content":"be brief"}"#,
    );
    assert_wire(
        &AiMessage::user("hello"),
        &literal("user", "hello"),
        r#"{"role":"user","content":"hello"}"#,
    );
    assert_wire(
        &AiMessage::assistant("done"),
        &literal("assistant", "done"),
        r#"{"role":"assistant","content":"done"}"#,
    );
}

#[test]
fn ai_request_options_wire_format() {
    assert_wire(&AiRequestOptions::new(), &AiRequestOptions::default(), "{}");
    assert_wire(
        &AiRequestOptions::new()
            .with_max_tokens(64)
            .with_temperature(0.5)
            .with_top_p(0.25)
            .with_stop(vec!["END".to_string()]),
        &AiRequestOptions {
            max_tokens: Some(64),
            temperature: Some(0.5),
            top_p: Some(0.25),
            stop: Some(vec!["END".to_string()]),
        },
        r#"{"max_tokens":64,"temperature":0.5,"top_p":0.25,"stop":["END"]}"#,
    );
    assert_wire(
        &AiRequestOptions::new().with_max_tokens(500),
        &AiRequestOptions {
            max_tokens: Some(500),
            ..AiRequestOptions::default()
        },
        r#"{"max_tokens":500}"#,
    );
}

#[test]
fn ai_request_wire_format() {
    // The trovato_ai field rule request.
    assert_wire(
        &AiRequest::chat(vec![AiMessage::system("sys"), AiMessage::user("prompt")])
            .with_options(AiRequestOptions::new().with_max_tokens(500)),
        &AiRequest {
            operation: AiOperationType::Chat,
            provider_id: None,
            model: None,
            messages: vec![AiMessage::system("sys"), AiMessage::user("prompt")],
            input: None,
            options: AiRequestOptions {
                max_tokens: Some(500),
                ..AiRequestOptions::default()
            },
        },
        r#"{"operation":"chat","messages":[{"role":"system","content":"sys"},{"role":"user","content":"prompt"}],"options":{"max_tokens":500}}"#,
    );

    assert_wire(
        &AiRequest::embedding("some text"),
        &AiRequest {
            operation: AiOperationType::Embedding,
            provider_id: None,
            model: None,
            messages: Vec::new(),
            input: Some("some text".to_string()),
            options: AiRequestOptions::default(),
        },
        r#"{"operation":"embedding","messages":[],"input":"some text","options":{}}"#,
    );

    assert_wire(
        &AiRequest::new(AiOperationType::Moderation)
            .with_provider("p1")
            .with_model("m1")
            .with_messages(vec![AiMessage::user("check")])
            .with_input("text")
            .with_options(AiRequestOptions::new().with_temperature(0.5)),
        &AiRequest {
            operation: AiOperationType::Moderation,
            provider_id: Some("p1".to_string()),
            model: Some("m1".to_string()),
            messages: vec![AiMessage::user("check")],
            input: Some("text".to_string()),
            options: AiRequestOptions {
                temperature: Some(0.5),
                ..AiRequestOptions::default()
            },
        },
        r#"{"operation":"moderation","provider_id":"p1","model":"m1","messages":[{"role":"user","content":"check"}],"input":"text","options":{"temperature":0.5}}"#,
    );

    assert_wire(
        &AiRequest::new(AiOperationType::Chat),
        &AiRequest {
            operation: AiOperationType::Chat,
            provider_id: None,
            model: None,
            messages: Vec::new(),
            input: None,
            options: AiRequestOptions::default(),
        },
        r#"{"operation":"chat","messages":[],"options":{}}"#,
    );
}

#[test]
fn ai_usage_wire_format() {
    assert_wire(
        &AiUsage::new(10, 5),
        &AiUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
        },
        r#"{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}"#,
    );
    // A provider that reports its own total keeps it.
    assert_wire(
        &AiUsage::new(10, 5).with_total_tokens(16),
        &AiUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 16,
        },
        r#"{"prompt_tokens":10,"completion_tokens":5,"total_tokens":16}"#,
    );
}

#[test]
fn ai_request_context_wire_format() {
    assert_wire(
        &AiRequestContext::new(context_user(), "trovato_ai", AiOperationType::Chat),
        &AiRequestContext {
            user_id: context_user(),
            plugin_name: "trovato_ai".to_string(),
            operation_type: AiOperationType::Chat,
            item_id: None,
            field_name: None,
        },
        r#"{"user_id":"01234567-89ab-cdef-0123-456789abcdef","plugin_name":"trovato_ai","operation_type":"chat"}"#,
    );
    assert_wire(
        &AiRequestContext::new(context_user(), "trovato_ai", AiOperationType::Embedding)
            .with_item(context_item())
            .with_field("summary"),
        &AiRequestContext {
            user_id: context_user(),
            plugin_name: "trovato_ai".to_string(),
            operation_type: AiOperationType::Embedding,
            item_id: Some(context_item()),
            field_name: Some("summary".to_string()),
        },
        r#"{"user_id":"01234567-89ab-cdef-0123-456789abcdef","plugin_name":"trovato_ai","operation_type":"embedding","item_id":"fedcba98-7654-3210-fedc-ba9876543210","field_name":"summary"}"#,
    );
}

#[test]
fn ai_request_decision_wire_format() {
    for (decision, pinned) in [
        (AiRequestDecision::Allow, "\"Allow\""),
        (AiRequestDecision::AllowModified, "\"AllowModified\""),
        (
            AiRequestDecision::Deny("over budget".to_string()),
            r#"{"Deny":"over budget"}"#,
        ),
    ] {
        assert_wire(&decision, &decision, pinned);
    }
}

#[test]
fn access_result_wire_format() {
    use crate::types::AccessResult;
    for (result, pinned) in [
        (AccessResult::Grant, "\"Grant\""),
        (AccessResult::Deny, "\"Deny\""),
        (AccessResult::Neutral, "\"Neutral\""),
        (AccessResult::GrantUnpublished, "\"GrantUnpublished\""),
    ] {
        assert_wire(&result, &result, pinned);
    }
}

#[test]
fn field_access_result_wire_format() {
    use crate::types::FieldAccessResult;
    for (result, pinned) in [
        (FieldAccessResult::Allow, "\"Allow\""),
        (FieldAccessResult::Deny, "\"Deny\""),
        (FieldAccessResult::NoOpinion, "\"NoOpinion\""),
    ] {
        assert_wire(&result, &result, pinned);
    }
}
