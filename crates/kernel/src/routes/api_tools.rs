//! The generic tools endpoints (B419a): the registry, served as JSON.
//!
//! - `GET /api/v1/tools` lists what the caller may call, with schemas and
//!   effect (the same list the MCP server's `tools/list` serves);
//! - `GET /api/v1/tools/{name}` describes one;
//! - `POST /api/v1/tools/{name}` calls one: the body is the tool's input, and
//!   `?describe=1` asks what the call would do instead of doing it.
//!
//! Every call goes through [`crate::tools::invoke()`], which checks the input
//! against the tool's schema, the caller's permission and the rest, and writes
//! the audit row.

use std::collections::HashMap;

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use tower_sessions::Session;

use super::api::{ApiRoutes, doc};
use super::helpers::{require_csrf_header, require_login_json};
use crate::error::AppError;
use crate::middleware::api_token::ApiTokenAuth;
use crate::pagination::Page;
use crate::state::AppState;
use crate::tools::{Channel, Mode, Principal, ToolError};

/// The routes, declared with their OpenAPI description.
pub fn api() -> ApiRoutes {
    ApiRoutes::new("tools")
        .get(
            "/tools",
            list_tools,
            doc("List the tools the caller may call, with their schemas and effect"),
        )
        .get(
            "/tools/{name}",
            get_tool,
            doc("Describe one tool: its schemas, effect and permission"),
        )
        .post(
            "/tools/{name}",
            call_tool,
            doc("Call a tool: the body is its input (`X-CSRF-Token` for a session)").query(
                "describe",
                "`1` to say what the call would do, without doing it",
            ),
        )
}

/// Who is calling: the signed-in user, by token or by session.
async fn principal(
    state: &AppState,
    session: &Session,
    token: Option<Extension<ApiTokenAuth>>,
) -> Result<Principal, AppError> {
    let user = require_login_json(state, session).await?;
    Ok(match token {
        Some(Extension(token)) => Principal::api_token(user.id, token.token_id),
        None => Principal::session(user.id),
    })
}

async fn list_tools(
    State(state): State<AppState>,
    session: Session,
    token: Option<Extension<ApiTokenAuth>>,
) -> Result<Response, AppError> {
    let principal = principal(&state, &session, token).await?;
    let tools = crate::tools::catalog(&state, &principal)
        .await
        .map_err(|e| e.to_app_error())?;
    Ok(Json(Page::all(tools)).into_response())
}

async fn get_tool(
    State(state): State<AppState>,
    session: Session,
    token: Option<Extension<ApiTokenAuth>>,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    let principal = principal(&state, &session, token).await?;
    let tool = crate::tools::describe_tool(&state, &principal, &name)
        .await
        .map_err(|e| e.to_app_error())?;
    Ok(Json(tool).into_response())
}

async fn call_tool(
    State(state): State<AppState>,
    session: Session,
    token: Option<Extension<ApiTokenAuth>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, AppError> {
    let principal = principal(&state, &session, token).await?;
    require_csrf_header(&session, &headers).await?;
    let input: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| AppError::bad_request(format!("the body is not JSON: {e}")))?
    };
    let mode = match query.get("describe").map(String::as_str) {
        Some("1" | "true") => Mode::Describe,
        _ => Mode::Execute,
    };
    match crate::tools::invoke(&state, &principal, Channel::Api, &name, input, mode).await {
        // A write this caller may not run itself: stored, to be applied by a
        // person at the receipt's `review_url`.
        Ok(invoked @ crate::tools::Invoked::Proposal(_)) => {
            Ok((StatusCode::ACCEPTED, Json(invoked.into_value())).into_response())
        }
        Ok(invoked) => Ok(Json(invoked.into_value()).into_response()),
        // A conflict that says how to try again answers with it (a stale
        // stage review carries the fresh review).
        Err(ToolError::Conflict {
            message,
            detail: Some(detail),
        }) => Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "conflict",
                "message": message,
                "detail": detail,
            })),
        )
            .into_response()),
        Err(e) => Err(e.to_app_error()),
    }
}
