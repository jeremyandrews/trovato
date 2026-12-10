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
    extract::{Path, Query, RawPathParams, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use tower_sessions::Session;

use super::api::{ApiRoutes, QueryKind, ToolBinding, doc};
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
    let principal = authorize(&state, &session, token, &headers, true).await?;
    let input = body_object(&body)?;
    let mode = match query.get("describe").map(String::as_str) {
        Some("1" | "true") => Mode::Describe,
        _ => Mode::Execute,
    };
    respond(&state, &principal, &name, Value::Object(input), mode).await
}
/// The request body as a JSON object (an empty body is `{}`).
fn body_object(body: &Bytes) -> Result<serde_json::Map<String, Value>, AppError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_slice(body) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(AppError::bad_request("the body must be a JSON object")),
        Err(e) => Err(AppError::bad_request(format!("the body is not JSON: {e}"))),
    }
}

/// Who is calling, and (for a write) whether the CSRF token matches. Runs
/// before a request body is read, so an anonymous caller is turned away
/// without its bytes being parsed.
async fn authorize(
    state: &AppState,
    session: &Session,
    token: Option<Extension<ApiTokenAuth>>,
    headers: &HeaderMap,
    csrf: bool,
) -> Result<Principal, AppError> {
    let principal = principal(state, session, token).await?;
    if csrf {
        require_csrf_header(session, headers).await?;
    }
    Ok(principal)
}

/// Call `tool` through the invoker and map the result onto a response: the
/// output, a proposal (202) or the typed error. The one place a route turns a
/// tool's answer into HTTP.
async fn respond(
    state: &AppState,
    principal: &Principal,
    tool: &str,
    input: Value,
    mode: Mode,
) -> Result<Response, AppError> {
    match crate::tools::invoke(state, principal, Channel::Api, tool, input, mode).await {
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

/// The handler of a route that is an adapter over one tool: it maps the path
/// parameters, the query and the body onto the tool's input
/// ([`ToolBinding`]) and hands the call to [`respond`]. It decides nothing.
pub(super) fn adapter(
    filter: axum::routing::MethodFilter,
    binding: ToolBinding,
) -> axum::routing::MethodRouter<AppState> {
    axum::routing::on(
        filter,
        move |State(state): State<AppState>,
              session: Session,
              token: Option<Extension<ApiTokenAuth>>,
              headers: HeaderMap,
              params: RawPathParams,
              RawQuery(query): RawQuery,
              body: Bytes| async move {
            let principal = authorize(
                &state,
                &session,
                token,
                &headers,
                filter != axum::routing::MethodFilter::GET,
            )
            .await?;
            let mut input = body_object(&body)?;
            for (name, value) in &params {
                if let Some((_, field)) = binding.path.iter().find(|(p, _)| *p == name) {
                    input.insert((*field).to_string(), Value::String(value.to_string()));
                }
            }
            // Decoded only when a binding reads the query.
            let pairs: Vec<(String, String)> = query
                .as_deref()
                .filter(|_| !binding.query.is_empty())
                .map(|q| {
                    url::form_urlencoded::parse(q.as_bytes())
                        .into_owned()
                        .collect()
                })
                .unwrap_or_default();
            for (param, field, kind) in binding.query {
                let mut values = pairs.iter().filter(|(k, _)| k == param).map(|(_, v)| v);
                let value = match kind {
                    QueryKind::Text => values.next().map(|v| Value::String(v.clone())),
                    // Any occurrence that is on turns the flag on.
                    QueryKind::Flag => {
                        let (mut seen, mut on) = (false, false);
                        for v in values {
                            seen = true;
                            on |= v == "true" || v == "1";
                        }
                        seen.then_some(Value::Bool(on))
                    }
                    QueryKind::List => {
                        let all: Vec<Value> = values.map(|v| Value::String(v.clone())).collect();
                        (!all.is_empty()).then_some(Value::Array(all))
                    }
                };
                if let Some(value) = value {
                    input.entry((*field).to_string()).or_insert(value);
                }
            }
            let mode = match binding.preview.and_then(|field| input.remove(field)) {
                None | Some(Value::Bool(false)) => Mode::Execute,
                Some(Value::Bool(true)) => Mode::Describe,
                Some(_) => return Err(AppError::bad_request("`preview` must be true or false")),
            };
            respond(&state, &principal, binding.tool, Value::Object(input), mode).await
        },
    )
}
