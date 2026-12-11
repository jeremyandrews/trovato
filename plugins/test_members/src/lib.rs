//! B73 e2e fixture: a plugin that works with the site's **members** by id.
//!
//! One tool per host function it exercises, each answering the host
//! function's result, or its error code, so a kernel test can drive the real
//! wasm through the invoker and read back exactly what the plugin saw. The
//! tools are open to anyone who may `access content` on purpose: the gate
//! under test is the plugin's manifest capability, not a permission.

use trovato_sdk::host;
use trovato_sdk::prelude::*;

const LOAD_USERS: &str = "test_members_load_users";
const FIND_BY_NAME: &str = "test_members_find_by_name";
const FIND_BY_NAME_PREFIX: &str = "test_members_find_by_name_prefix";
const MAIL_USER: &str = "test_members_mail_user";
const MAIL_ADDRESS: &str = "test_members_mail_address";

fn object(properties: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": properties})
}

/// Declare the tools.
#[plugin_tap]
pub fn tap_tools() -> Vec<ToolDeclaration> {
    let any = serde_json::json!({});
    vec![
        // Public facts about users by id.
        ToolDeclaration::read(
            LOAD_USERS,
            "Load users",
            "Load public facts about users by id.",
            "access content",
        )
        .input_schema(object(serde_json::json!({"ids": {"type": "string"}})))
        .output_schema(object(serde_json::json!({"users": any, "code": any}))),
        // The one account named `name`, or null.
        ToolDeclaration::read(
            FIND_BY_NAME,
            "Find a user by name",
            "Find the one account with a name.",
            "access content",
        )
        .input_schema(object(serde_json::json!({"name": {"type": "string"}})))
        .output_schema(object(serde_json::json!({"user": any, "code": any}))),
        // Up to 10 accounts whose name starts with `prefix`.
        ToolDeclaration::read(
            FIND_BY_NAME_PREFIX,
            "Find users by name prefix",
            "Find up to ten accounts whose name starts with a prefix.",
            "access content",
        )
        .input_schema(object(serde_json::json!({"prefix": {"type": "string"}})))
        .output_schema(object(serde_json::json!({"users": any, "code": any}))),
        // Mail one member: `body_len` is a body of that many bytes, for a body
        // too long to put in a request by hand.
        ToolDeclaration::write(
            MAIL_USER,
            "Mail a member",
            "Send a message to one member.",
            "access content",
        )
        .input_schema(object(serde_json::json!({
            "user_id": {"type": "string"},
            "subject": {"type": "string"},
            "body": {"type": "string"},
            "body_len": {"type": "integer", "minimum": 0, "maximum": 1048576}
        })))
        .output_schema(object(
            serde_json::json!({"sent": {"type": "boolean"}, "code": any}),
        )),
        // Mail one address (B483).
        ToolDeclaration::write(
            MAIL_ADDRESS,
            "Mail an address",
            "Send a message to one address.",
            "access content",
        )
        .input_schema(object(serde_json::json!({
            "address": {"type": "string"},
            "subject": {"type": "string"},
            "body": {"type": "string"}
        })))
        .output_schema(object(
            serde_json::json!({"sent": {"type": "boolean"}, "code": any}),
        )),
    ]
}

/// Answer one tool call.
#[plugin_tap]
pub fn tap_tool(request: ToolRequest) -> ToolResponse {
    let field = |name: &str| request.input[name].as_str().unwrap_or_default().to_string();
    match request.tool.as_str() {
        LOAD_USERS => {
            let ids = field("ids");
            let ids: Vec<&str> = ids.split(',').filter(|id| !id.is_empty()).collect();
            ToolResponse::output(match host::load_users(&ids) {
                Ok(users) => serde_json::json!({ "users": users }),
                Err(code) => serde_json::json!({ "code": code }),
            })
        }
        FIND_BY_NAME => ToolResponse::output(match host::find_user_by_name(&field("name")) {
            Ok(user) => serde_json::json!({ "user": user }),
            Err(code) => serde_json::json!({ "code": code }),
        }),
        FIND_BY_NAME_PREFIX => {
            ToolResponse::output(match host::find_users_by_name_prefix(&field("prefix")) {
                Ok(users) => serde_json::json!({ "users": users }),
                Err(code) => serde_json::json!({ "code": code }),
            })
        }
        MAIL_USER => {
            if request.mode == ToolMode::Describe {
                return ToolResponse::described(format!(
                    "Would mail the member {}.",
                    field("user_id")
                ));
            }
            let body = match request.input["body_len"].as_u64() {
                Some(len) if len <= 1_048_576 => "b".repeat(len as usize),
                Some(_) => return ToolResponse::invalid("body_len is at most 1048576"),
                None => field("body"),
            };
            ToolResponse::output(
                match host::mail_send_to_user(&field("user_id"), &field("subject"), &body) {
                    Ok(()) => serde_json::json!({ "sent": true }),
                    Err(code) => serde_json::json!({ "sent": false, "code": code }),
                },
            )
        }
        MAIL_ADDRESS => {
            if request.mode == ToolMode::Describe {
                return ToolResponse::described(format!("Would mail {}.", field("address")));
            }
            ToolResponse::output(
                match host::mail_send_to_address(
                    &field("address"),
                    &field("subject"),
                    &field("body"),
                ) {
                    Ok(()) => serde_json::json!({ "sent": true }),
                    Err(code) => serde_json::json!({ "sent": false, "code": code }),
                },
            )
        }
        other => ToolResponse::not_found(format!("no such tool: {other}")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_tool_has_an_answer_the_dispatcher_knows() {
        for declaration in __inner_tap_tools() {
            assert!(declaration.name.starts_with("test_members_"));
            let answer = __inner_tap_tool(ToolRequest::new(
                declaration.name.clone(),
                serde_json::json!({}),
                ToolMode::Describe,
                "00000000-0000-0000-0000-000000000001",
            ));
            let not_found = answer.error.is_some_and(|e| e.kind == "not_found");
            assert!(!not_found, "{}", declaration.name);
        }
    }

    #[test]
    fn an_unknown_tool_is_not_found_not_a_trap() {
        let answer = __inner_tap_tool(ToolRequest::new(
            "test_members_nope",
            serde_json::json!({}),
            ToolMode::Execute,
            "u",
        ));
        assert_eq!(answer.error.unwrap().kind, "not_found");
    }

    #[test]
    fn the_write_tools_describe_without_changing_anything() {
        assert_tools_describe_without_changing_anything(
            &__inner_tap_tools(),
            __inner_tap_tool,
            |_| serde_json::json!({"user_id": "u", "address": "a@example.com"}),
            String::new,
        );
    }
}
