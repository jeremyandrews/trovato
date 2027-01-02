//! The HTML forms as a surface over the tools (B419h).
//!
//! A form handler parses the form, calls [`run`] (which is `tools::invoke` with
//! channel `form`, in `execute` mode, as the signed in person) and renders the
//! result or the typed error. It holds no write of its own. Errors come back as
//! the form's own [`ValidationError`]s ([`form_errors`]) or as the page a
//! refusal has always been ([`refusal`]).

use axum::response::Response;
use serde_json::Value;
use uuid::Uuid;

use crate::form::ValidationError;
use crate::state::AppState;
use crate::tools::{self, Channel, Invoked, Mode, Principal, ToolError};

/// Call tool `name` with `input` as the signed in user `user_id`, from a form.
///
/// # Errors
///
/// The tool's [`ToolError`]. A write that would not run directly (it cannot
/// happen for a browser session) is an internal error.
pub async fn run(
    state: &AppState,
    user_id: Uuid,
    name: &str,
    input: Value,
) -> Result<Value, ToolError> {
    run_as(
        state,
        &Principal::session(user_id),
        Channel::Form,
        name,
        input,
    )
    .await
}

/// The caller of a JSON route: the API token when the request came with one (so
/// its scope, tool restrictions, write policy and audit credential hold), else
/// the browser session.
pub fn caller(
    user_id: Uuid,
    token: Option<&crate::middleware::api_token::ApiTokenAuth>,
) -> (Principal, Channel) {
    match token {
        Some(token) => (token.principal(user_id), Channel::Api),
        None => (Principal::session(user_id), Channel::Form),
    }
}

/// [`run`] for an explicit caller and channel.
///
/// # Errors
///
/// The tool's [`ToolError`]; a stored proposal is [`ToolError::ProposalRequired`].
pub async fn run_as(
    state: &AppState,
    principal: &Principal,
    channel: Channel,
    name: &str,
    input: Value,
) -> Result<Value, ToolError> {
    match tools::invoke(state, principal, channel, name, input, Mode::Execute).await? {
        Invoked::Output(value) => Ok(value),
        Invoked::Proposal(_) => Err(ToolError::ProposalRequired),
        other => Err(ToolError::internal(format!(
            "a call of {name} did not run: {other:?}"
        ))),
    }
}

/// [`run_as`] as the caller [`caller`] names.
///
/// # Errors
///
/// As [`run_as`].
pub async fn run_for(
    state: &AppState,
    user_id: Uuid,
    token: Option<&crate::middleware::api_token::ApiTokenAuth>,
    name: &str,
    input: Value,
) -> Result<Value, ToolError> {
    let (principal, channel) = caller(user_id, token);
    run_as(state, &principal, channel, name, input).await
}

/// The page a failed form write is: 429 when the caller is rate limited, else
/// a server error carrying `message`.
pub fn failure(error: &ToolError, message: &str) -> Response {
    use axum::response::IntoResponse;
    if matches!(error, ToolError::RateLimited { .. }) {
        return crate::error::AppError::with_status(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "Too many requests.",
        )
        .into_response();
    }
    super::helpers::render_server_error(message)
}

/// The item a tool answered with.
///
/// # Errors
///
/// An internal error when the output is not an item.
pub fn item_of(output: Value) -> Result<crate::models::Item, ToolError> {
    serde_json::from_value(output).map_err(ToolError::internal)
}

/// The form errors a refused write is shown as, beside the field it names, or
/// `None` for an error that is not the form's to show (a missing item, an
/// internal failure).
///
/// An `InvalidInput` from the field check carries one `pointer (code): message`
/// segment per refused field, joined by `; `.
pub fn form_errors(error: &ToolError) -> Option<Vec<ValidationError>> {
    match error {
        ToolError::Forbidden { permission } => {
            Some(vec![ValidationError::form(permission.clone())])
        }
        // What stands in the way is said by the message alone: an item that
        // is Live only saved in a stage, a write another one came before.
        ToolError::Conflict { message, .. } => Some(vec![ValidationError::form(message.clone())]),
        ToolError::InvalidInput { pointer, message } => {
            let segments = segments(message);
            if segments.is_empty() {
                return Some(vec![at_pointer(pointer, message.clone())]);
            }
            Some(
                segments
                    .into_iter()
                    .map(|(pointer, code, message)| {
                        if crate::content::constraints::is_form_level(&code) {
                            ValidationError::form(message)
                        } else {
                            at_pointer(&pointer, message)
                        }
                    })
                    .collect(),
            )
        }
        _ => None,
    }
}

/// [`form_errors`] for a form whose fields have the names of the tool's own
/// inputs: a refusal of `/path` is shown at the field `path`.
pub fn named_errors(error: &ToolError) -> Option<Vec<ValidationError>> {
    let at = |pointer: &str, message: String| {
        let name = pointer.trim_start_matches('/');
        let name = name.strip_prefix("fields/").unwrap_or(name);
        match name.split('/').next().unwrap_or_default() {
            "" => ValidationError::form(message),
            name => ValidationError::field(name, message),
        }
    };
    let ToolError::InvalidInput { pointer, message } = error else {
        return form_errors(error);
    };
    let segments = segments(message);
    if segments.is_empty() {
        return Some(vec![at(pointer, message.clone())]);
    }
    Some(
        segments
            .into_iter()
            .map(|(pointer, _, message)| at(&pointer, message))
            .collect(),
    )
}

/// The JSON API's error for a refused tool call: the 422 names each refused value
/// at its path with its own code, as the item routes have always answered.
pub fn app_error(error: &ToolError) -> crate::error::AppError {
    use crate::error::AppError;
    let ToolError::InvalidInput { pointer, message } = error else {
        return error.to_app_error();
    };
    let found = segments(message);
    if found.is_empty() {
        return error.to_app_error();
    }
    let _ = pointer;
    AppError::validation(
        found
            .into_iter()
            .map(|(pointer, code, message)| {
                let path = pointer
                    .strip_prefix("/fields/")
                    .unwrap_or(pointer.trim_start_matches('/'))
                    .replace('/', ".");
                AppError::field_error(path, interned(&code), message)
            })
            .collect(),
    )
}

/// A refusal code as the `'static` string a field error holds. The codes are a
/// small fixed set, so the table stays small.
fn interned(code: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{LazyLock, Mutex};
    static CODES: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);
    // A code is a short identifier; anything else (a caller's text that
    // happened to carry the delimiters) is not kept.
    if code.is_empty()
        || code.len() > 40
        || !code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        return "invalid";
    }
    let mut codes = CODES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = codes.get(code) {
        return known;
    }
    let leaked: &'static str = Box::leak(code.to_string().into_boxed_str());
    codes.insert(leaked);
    leaked
}

/// The error for the value at a JSON pointer: its field's, or the form's.
fn at_pointer(pointer: &str, message: String) -> ValidationError {
    let mut parts = pointer.trim_start_matches('/').split('/');
    match (parts.next(), parts.next()) {
        (Some("fields"), Some(name)) => ValidationError::field(name, message),
        (Some(name @ ("title" | "retention_days")), _) => ValidationError::field(name, message),
        _ => ValidationError::form(message),
    }
}

/// `(pointer, code, message)` for each `pointer (code): message` segment of an
/// input error's message, or none when the message is not in that shape.
fn segments(message: &str) -> Vec<(String, String, String)> {
    if !message.starts_with('/') {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (i, part) in message.split("; /").enumerate() {
        let part = if i == 0 {
            part.to_string()
        } else {
            format!("/{part}")
        };
        let Some((head, rest)) = part.split_once("): ") else {
            return Vec::new();
        };
        let Some((pointer, code)) = head.rsplit_once(" (") else {
            return Vec::new();
        };
        found.push((pointer.to_string(), code.to_string(), rest.to_string()));
    }
    found
}

/// The page a refusal of a tool call is, the way a form has always refused:
/// by who is asking.
pub fn refusal(error: &ToolError, message: &str) -> Response {
    use axum::response::IntoResponse;
    match error {
        ToolError::NotFound { .. } => super::helpers::render_not_found(),
        ToolError::Forbidden { .. } | ToolError::OutOfScope => {
            super::helpers::render_forbidden(message)
        }
        ToolError::Unauthenticated => axum::response::Redirect::to("/user/login").into_response(),
        ToolError::Conflict { message, .. } => {
            crate::error::AppError::conflict(message.clone()).into_response()
        }
        ToolError::InvalidInput { message, .. } => {
            crate::error::AppError::bad_request(message.clone()).into_response()
        }
        ToolError::RateLimited { .. } => crate::error::AppError::with_status(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "Too many requests.",
        )
        .into_response(),
        ToolError::Unavailable { message } => {
            super::helpers::error_page(axum::http::StatusCode::SERVICE_UNAVAILABLE, message)
        }
        ToolError::ProposalRequired | ToolError::Internal => {
            super::helpers::render_server_error("The change could not be saved.")
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_field_refusal_is_read_back_per_field() {
        let error = ToolError::invalid(
            "/fields/field_a",
            "/fields/field_a (required): Needed; /fields/field_b/0 (max): Too long; \
             /title (at_least_one): Fill one",
        );
        let errors = form_errors(&error).unwrap();
        assert_eq!(errors.len(), 3);
        assert_eq!(errors[0].field.as_deref(), Some("field_a"));
        assert_eq!(errors[0].message, "Needed");
        assert_eq!(errors[1].field.as_deref(), Some("field_b"));
        assert_eq!(errors[2].message, "Fill one");
    }

    #[test]
    fn a_plain_message_lands_on_the_field_its_pointer_names() {
        let error = ToolError::invalid("/retention_days", "Only on the live site.");
        let errors = form_errors(&error).unwrap();
        assert_eq!(errors[0].field.as_deref(), Some("retention_days"));
        assert!(form_errors(&ToolError::Internal).is_none());
        let errors = form_errors(&ToolError::conflict("Live only.", None)).unwrap();
        assert_eq!(
            (errors[0].field.as_deref(), errors[0].message.as_str()),
            (None, "Live only.")
        );
    }
}
